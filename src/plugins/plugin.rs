//! Plugin trait definition
//!
//! Single Responsibility: Define the interface all plugins must implement.

use super::tool::Tool;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

#[async_trait::async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;

    fn incoming_capabilities(&self) -> Vec<String>;

    fn outgoing_capabilities(&self) -> Vec<String>;

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>>;

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        let _ = device_id;
        vec![]
    }

    /// Runs on the connection task when a device's link drops. Async so a
    /// plugin with blocking cleanup (sftp's fusermount) can bound it with
    /// `spawn_blocking` + a timeout instead of stalling the disconnect.
    async fn on_disconnected(&self, device_id: &str) {
        let _ = device_id;
    }

    /// Runs when the device is unpaired or removed, or the plugin is turned
    /// off for it: what was kept of it for when it is away goes too.
    async fn forget(&self, device_id: &str) {
        let _ = device_id;
    }

    /// Whether the plugin's backend is operational. Plugins without a
    /// separable backend (most of them) report `true`; plugins that
    /// detect a session bus / portal / clipboard backend at runtime
    /// (clipboard, mpris, sendnotifications, pausemusic,
    /// screensaver_inhibit) override to report the live state.
    /// Default `true` keeps existing plugins honest-by-default; the
    /// listing surfaces `false` so /api/v1/tools never advertises a
    /// tool the backend can't actually service.
    fn is_backend_available(&self) -> bool {
        true
    }

    /// The agent-facing catalogue entries this plugin contributes; a tool
    /// names an existing REST route. Default empty so plugins that don't
    /// expose a REST route don't override anything; the API layer walks
    /// `Plugin::tools()` per registered plugin and projects the union
    /// through `is_backend_available` to produce `GET /api/v1/tools`.
    fn tools(&self) -> Vec<Tool> {
        vec![]
    }
}
