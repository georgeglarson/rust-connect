//! Ping plugin
//!
//! Single Responsibility: Show the pings a device sends.

use std::sync::Arc;

use tracing::info;

use crate::config::alerts::Occasion;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::desktop_popup::DesktopPopups;
use super::peer_value;
use super::plugin::Plugin;
use super::tool::{Tool, ToolParameter};

#[derive(Default)]
pub struct PingPlugin {
    popups: Arc<DesktopPopups>,
}

impl PingPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_popups(mut self, popups: Arc<DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }
}

#[async_trait::async_trait]
impl Plugin for PingPlugin {
    fn name(&self) -> &str {
        "ping"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.ping".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.ping".to_string()]
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        info!(
            packet_id = packet.id,
            event = "ping_received",
            "Received ping"
        );
        // As upstream (pingplugin.cpp:22-28).
        let read = serde_json::Value::as_str;
        let message = peer_value::display(device_id, &packet.body, "message", read);
        let message = message.unwrap_or(tr!("Ping!"));
        let summary = |name: &str| name.to_string();
        self.popups
            .show(device_id, Occasion::Ping, summary, message)
            .await;
        Ok(None)
    }

    fn tools(&self) -> Vec<Tool> {
        vec![Tool {
            name: "ping_device".to_string(),
            description: "Send a ping to a device to check connectivity".to_string(),
            capability: "kdeconnect.ping".to_string(),
            endpoint: "/api/v1/ping".to_string(),
            method: "POST".to_string(),
            parameters: vec![ToolParameter {
                name: "device_id".to_string(),
                param_type: "string".to_string(),
                required: true,
                description: "Target device ID".to_string(),
            }],
            available: true,
        }]
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[tokio::test]
    async fn test_ping_plugin() {
        let plugin = PingPlugin::new();
        assert_eq!(plugin.name(), "ping");
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.ping".to_string()));
    }

    #[tokio::test]
    async fn test_a_ping_pops_up_under_the_phones_name() {
        use crate::plugins::desktop_popup::registry_with;
        let plugin = PingPlugin::new();
        plugin.handle_packet("phone", Packet::ping()).await.unwrap();
        assert!(plugin.popups.shown.lock().unwrap().is_empty(), "not asked");

        plugin
            .popups
            .enable(registry_with("phone", "My phone").await);
        let long = "é".repeat(400);
        for body in [
            serde_json::json!({}),
            serde_json::json!({ "message": "look <here>" }),
            serde_json::json!({ "message": 7 }),
            serde_json::json!({ "message": long }),
        ] {
            let ping = Packet::new("kdeconnect.ping".to_string(), body);
            let reply = plugin.handle_packet("phone", ping).await.unwrap();
            assert!(reply.is_none());
        }
        let cut = format!("{}…", "é".repeat(300));
        let shown = plugin.popups.shown.lock().unwrap().clone();
        let expected = ["Ping!", "look &lt;here&gt;", "Ping!", &cut];
        assert_eq!(
            shown,
            expected.map(|body| ("My phone".to_string(), body.to_string()))
        );
    }
}
