//! Waiting for a way to the desktop
//!
//! Single Responsibility: find, once there is one, what takes keys and
//! pointer movements, and tell the phones.

use std::sync::Arc;
use std::time::Duration;

use tracing::debug;

use crate::app::AppState;
use crate::plugins::desktop_input::{Characters, Portal};
use crate::plugins::Plugin;

/// How long to wait between tries.
pub const RETRY: Duration = Duration::from_secs(3);
/// And at most, for what most characters do without.
const RARELY: Duration = Duration::from_secs(600);

/// A user service can start before the user logs in, and the right to open
/// `/dev/uinput` usually comes with the login. Tries until there is a way to
/// the desktop, then for the desktop's permission prompt. A phone that connected in the meantime was
/// told there is no keyboard, so it is told again.
pub async fn wait_for_input_devices(state: Arc<AppState>, retry: Duration) {
    let input = &state.plugins.desktop_input;
    find_portal(&state).await;
    while input.is_missing() {
        tokio::select! {
            () = state.shutdown.cancelled() => return,
            () = tokio::time::sleep(retry) => {}
        }
        find_portal(&state).await;
        if input.open() {
            // A phone that is connecting right now may still be sent the
            // "no keyboard" that was true a moment ago. Let that go first.
            tokio::time::sleep(retry).await;
            announce_keyboard(&state).await;
        }
    }
    // What can type the characters no key has may come later, and not every
    // desktop has it.
    let mut wait = retry;
    while !find_portal(&state).await {
        tokio::select! {
            () = state.shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        wait = (wait * 2).min(RARELY);
    }
}

/// Where the desktop asks its user, it can take the input too. Whether there
/// is nothing more to look for.
async fn find_portal(state: &AppState) -> bool {
    // Never the desktop of whoever runs the tests.
    if cfg!(any(test, feature = "test-helpers")) || state.plugins.desktop_input.has_portal() {
        return true;
    }
    let Ok(bus) = super::desktop_login::portal_bus().await else {
        return false;
    };
    let token = state.settings.data_dir.join("input-permission");
    if let Some(portal) = Portal::find(bus, token, Characters::here()).await {
        state.plugins.desktop_input.set_portal(portal);
    }
    state.plugins.desktop_input.has_portal()
}

async fn announce_keyboard(state: &AppState) {
    let mousepad = &state.plugins.mousepad;
    let cm = &state.connection_manager;
    for device_id in cm.connected_device_ids_with(mousepad.name()).await {
        for packet in mousepad.on_connected(&device_id) {
            if let Err(e) = cm
                .send_packet_from(mousepad.name(), &device_id, &packet)
                .await
            {
                debug!(
                    device_id = %device_id,
                    error = %e,
                    event = "keyboardstate_send_failed",
                    "Could not tell the phone that the keyboard is available"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::config::settings::AppSettings;
    use crate::plugins::{mousepad::MousepadPlugin, DesktopInput};
    use crate::utils::test_support::live_link_pair;

    const US: &str = "input-self-aaaaaaaaaaaaaaaaaaaaaaaa";
    const PHONE: &str = "input-phone-aaaaaaaaaaaaaaaaaaaaaaa";

    async fn state_with(input: DesktopInput) -> (AppState, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings {
            data_dir: temp.path().to_path_buf(),
            cert_dir: temp.path().join("certs"),
            ..Default::default()
        };
        let mut state = AppState::new_without_input(settings).unwrap();
        state.plugins.desktop_input = Arc::new(input);
        let input = state.plugins.desktop_input.clone();
        state.plugins.mousepad = Arc::new(MousepadPlugin::new(input));
        (state, temp)
    }

    /// The service started before the login: the phone is told there is no
    /// keyboard, and told that there is one as soon as the device opens.
    #[tokio::test]
    async fn test_a_phone_hears_of_a_keyboard_that_becomes_available_later() {
        let (mut state, _temp) = state_with(DesktopInput::opening_on_try(3)).await;
        let (near, far, _certs) = live_link_pair(US, PHONE).await;
        state.connection_manager = near;
        let (mousepad, input) = (&state.plugins.mousepad, state.plugins.desktop_input.clone());
        // Captured while connecting, and sent only after the device opened.
        let stale = mousepad.on_connected(PHONE).remove(0);
        let cm = state.connection_manager.clone();
        let retry = Duration::from_millis(200);
        let waiting = tokio::spawn(wait_for_input_devices(Arc::new(state), retry));
        while input.is_missing() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cm.send_packet(&PHONE.to_string(), &stale).await.unwrap();
        waiting.await.unwrap();

        for available in [false, true] {
            let heard = far.recv_packet(&PHONE.to_string()).await.unwrap();
            assert_eq!(heard.packet_type, "kdeconnect.mousepad.keyboardstate");
            assert_eq!(heard.body["state"], available);
        }
    }

    /// It keeps trying for as long as the service runs, and no longer.
    #[tokio::test]
    async fn test_waiting_ends_with_the_service() {
        let (state, _temp) = state_with(DesktopInput::opening_on_try(usize::MAX)).await;
        let shutdown = state.shutdown.clone();
        let waiting = tokio::spawn(wait_for_input_devices(
            Arc::new(state),
            Duration::from_millis(1),
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        shutdown.cancel();
        waiting.await.unwrap();
    }

    /// A state built without input never reaches for the device.
    #[tokio::test]
    async fn test_a_state_without_input_waits_for_nothing() {
        let (state, _temp) = state_with(DesktopInput::default()).await;
        wait_for_input_devices(Arc::new(state), Duration::from_secs(3600)).await;
    }
}
