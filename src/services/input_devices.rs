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
    use crate::plugins::mousepad::MousepadPlugin;
    use crate::utils::test_support::live_link_pair;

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
        let told = mousepad.on_connected(PHONE);
        assert_eq!(told[0].body["state"], false);

        wait_for_input_devices(Arc::new(state), Duration::from_millis(1)).await;

        assert!(!mousepad.needs_device());
        let heard = far.recv_packet(&PHONE.to_string()).await;
        let heard = heard.unwrap();
        assert_eq!(heard.packet_type, "kdeconnect.mousepad.keyboardstate");
        assert_eq!(heard.body["state"], true);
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
