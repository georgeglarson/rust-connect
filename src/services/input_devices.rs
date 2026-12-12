//! Waiting for the desktop input device
//!
//! Single Responsibility: Open `/dev/uinput` for the plugins that inject
//! input once the user may use it.

use std::sync::Arc;
use std::time::Duration;

use tracing::debug;

use crate::app::AppState;
use crate::plugins::Plugin;

/// How long to wait between tries.
pub const RETRY: Duration = Duration::from_secs(3);

/// A user service can start before the user logs in, and the right to open
/// `/dev/uinput` usually comes with the login. Tries until every plugin
/// that wants a device has one, then returns. A phone that connected in
/// the meantime was told there is no keyboard, so it is told again.
pub async fn wait_for_input_devices(state: Arc<AppState>, retry: Duration) {
    let mousepad = &state.plugins.mousepad;
    let presenter = &state.plugins.presenter;
    while mousepad.needs_device() || presenter.needs_device() {
        tokio::select! {
            () = state.shutdown.cancelled() => return,
            () = tokio::time::sleep(retry) => {}
        }
        presenter.open_device();
        if mousepad.open_device() {
            // A phone that is connecting right now may still be sent the
            // "no keyboard" that was true a moment ago. Let that go first.
            tokio::time::sleep(retry).await;
            announce_keyboard(&state).await;
        }
    }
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
    use crate::plugins::{mousepad::MousepadPlugin, PresenterPlugin};
    use crate::utils::test_support::live_link_pair;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const US: &str = "input-self-aaaaaaaaaaaaaaaaaaaaaaaa";
    const PHONE: &str = "input-phone-aaaaaaaaaaaaaaaaaaaaaaa";

    async fn state_with(mousepad: MousepadPlugin) -> (AppState, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings {
            data_dir: temp.path().to_path_buf(),
            cert_dir: temp.path().join("certs"),
            ..Default::default()
        };
        let mut state = AppState::new_without_input(settings).unwrap();
        state.plugins.mousepad = Arc::new(mousepad);
        (state, temp)
    }

    /// The service started before the login: the phone is told there is no
    /// keyboard, and told that there is one as soon as the device opens.
    #[tokio::test]
    async fn test_a_phone_hears_of_a_keyboard_that_becomes_available_later() {
        let (mut state, _temp) = state_with(MousepadPlugin::opening_on_try(3)).await;
        let (near, far, _certs) = live_link_pair(US, PHONE).await;
        state.connection_manager = near;
        let mousepad = state.plugins.mousepad.clone();
        // Captured while connecting, and sent only after the device opened.
        let stale = mousepad.on_connected(PHONE).remove(0);
        let cm = state.connection_manager.clone();
        let retry = Duration::from_millis(200);
        let waiting = tokio::spawn(wait_for_input_devices(Arc::new(state), retry));
        while mousepad.needs_device() {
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

    /// The two devices open on their own: the presenter is still tried
    /// once the mousepad has its device.
    #[tokio::test]
    async fn test_the_presenter_is_tried_after_the_mousepad_is_ready() {
        static TRIES: AtomicUsize = AtomicUsize::new(0);
        let (mut state, _temp) = state_with(MousepadPlugin::opening_on_try(1)).await;
        state.plugins.presenter = Arc::new(PresenterPlugin::with_opener(|| {
            TRIES.fetch_add(1, Ordering::SeqCst);
            None
        }));
        assert!(!state.plugins.mousepad.needs_device());
        let waiting = tokio::spawn(wait_for_input_devices(
            Arc::new(state),
            Duration::from_millis(1),
        ));
        while TRIES.load(Ordering::SeqCst) < 4 {
            assert!(!waiting.is_finished());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        waiting.abort();
    }

    /// It keeps trying for as long as the service runs, and no longer.
    #[tokio::test]
    async fn test_waiting_ends_with_the_service() {
        let (state, _temp) = state_with(MousepadPlugin::opening_on_try(usize::MAX)).await;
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
        let (state, _temp) = state_with(MousepadPlugin::new_without_input()).await;
        wait_for_input_devices(Arc::new(state), Duration::from_secs(3600)).await;
    }
}
