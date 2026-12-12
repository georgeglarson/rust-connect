//! Desktop popups
//!
//! Single Responsibility: tell the user on the desktop that a phone did
//! something. Phone notifications have their own path (`notification`),
//! which also replaces, remembers and closes them.

use std::sync::{Arc, OnceLock};

use super::notification::escape_markup;
use crate::device::DeviceRegistry;

/// A popup shows the start of a text, not all of it.
const MAX_BODY_CHARS: usize = 300;

/// Shows nothing until [`Self::enable`].
#[derive(Default)]
pub(crate) struct DesktopPopups {
    devices: OnceLock<Arc<DeviceRegistry>>,
    /// What test builds show instead: summary and body.
    #[cfg(any(test, feature = "test-helpers"))]
    pub(crate) shown: std::sync::Mutex<Vec<(String, String)>>,
}

impl DesktopPopups {
    /// Called from the production entry point only, so that no test pops
    /// anything up on the desktop of whoever runs it.
    pub(crate) fn enable(&self, devices: Arc<DeviceRegistry>) {
        let _ = self.devices.set(devices);
    }

    /// Show `body` under what `summary` makes of the device's name.
    pub(crate) async fn show(
        &self,
        device_id: &str,
        summary: impl FnOnce(&str) -> String,
        body: &str,
    ) {
        let Some(devices) = self.devices.get() else {
            return;
        };
        let name = match devices.get(&device_id.to_string()).await {
            Ok(device) => device.name,
            Err(_) => "a device".to_string(),
        };
        let mut start: String = body.chars().take(MAX_BODY_CHARS).collect();
        if start.len() < body.len() {
            start.push('…');
        }
        self.post(device_id, &summary(&name), &escape_markup(&start))
            .await;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    async fn post(&self, _device_id: &str, summary: &str, body: &str) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        shown.push((summary.to_string(), body.to_string()));
    }

    #[cfg(not(any(test, feature = "test-helpers")))]
    async fn post(&self, device_id: &str, summary: &str, body: &str) {
        let shown = notify_rust::Notification::new()
            .appname("Rust Connect")
            .summary(summary)
            .body(body)
            // Keeps sendnotifications from sending it back to the phones.
            .hint(notify_rust::Hint::Custom(
                "x-kdeconnect-source-device".to_string(),
                device_id.to_string(),
            ))
            .timeout(notify_rust::Timeout::Milliseconds(5000))
            .show_async()
            .await;
        match shown {
            Ok(_) => {
                tracing::debug!(device_id = %device_id, event = "desktop_popup_shown", "Showed a desktop popup")
            }
            Err(e) => tracing::warn!(
                device_id = %device_id,
                error = %e,
                event = "desktop_popup_failed",
                "Failed to show a desktop popup"
            ),
        }
    }
}

#[cfg(test)]
pub(crate) async fn registry_with(device_id: &str, name: &str) -> Arc<DeviceRegistry> {
    let registry = Arc::new(DeviceRegistry::new());
    let device = crate::device::types::Device::new(
        device_id.to_string(),
        name.to_string(),
        crate::device::DeviceType::Phone,
        8,
    );
    #[allow(clippy::expect_used)]
    registry.add(device).await.expect("add");
    registry
}
