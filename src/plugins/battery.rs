//! Battery plugin
//!
//! Single Responsibility: the batteries of the devices, and this
//! computer's for them. Watching this computer's is `services::own_battery`.

use std::collections::HashMap;
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::info;

use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::battery_estimate::Estimate;
use super::plugin::Plugin;
use super::tool::{Tool, ToolParameter};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatteryInfo {
    pub current_charge: i32,
    pub is_charging: bool,
    /// 1 when the battery is low.
    pub threshold_event: i32,
}

impl BatteryInfo {
    /// The device says its battery is low (batteryplugin.cpp:98).
    pub fn is_low(&self) -> bool {
        self.threshold_event == 1 && !self.is_charging
    }
}

pub const PLUGIN_NAME: &str = "battery";

pub struct BatteryPlugin {
    batteries: Arc<StdRwLock<HashMap<String, BatteryInfo>>>,
    estimates: StdRwLock<HashMap<String, Estimate>>,
    /// This computer's, if it has one.
    own: StdRwLock<Option<BatteryInfo>>,
    plugin_events: Arc<PluginEventBroadcaster>,
}

impl BatteryPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            batteries: Arc::new(StdRwLock::new(HashMap::new())),
            estimates: StdRwLock::default(),
            own: StdRwLock::default(),
            plugin_events,
        }
    }

    /// This computer's battery is like this now. Whether that is news.
    pub(crate) fn set_own(&self, battery: Option<BatteryInfo>) -> bool {
        let mut own = self.own.write().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *own, battery.clone()) != battery
    }

    /// What tells a device about this computer's battery.
    pub(crate) fn own_packet(&self) -> Option<Packet> {
        let own = self.own.read().unwrap_or_else(|e| e.into_inner());
        let body = serde_json::to_value(own.as_ref()?).ok()?;
        Some(Packet::new("kdeconnect.battery".to_string(), body))
    }

    /// What tells a device that this computer has no battery, or none any
    /// more, as KDE Connect says it.
    pub(crate) fn no_battery_packet() -> Packet {
        let none = BatteryInfo {
            current_charge: -1,
            is_charging: false,
            threshold_event: 0,
        };
        Packet::new("kdeconnect.battery".to_string(), serde_json::json!(none))
    }

    /// Seconds until the device's battery is empty, or full if it charges.
    pub fn seconds_left(&self, device_id: &str) -> Option<u64> {
        let estimates = self.estimates.read().unwrap_or_else(|e| e.into_inner());
        estimates.get(device_id)?.left().map(|left| left.as_secs())
    }

    pub fn get_battery(&self, device_id: &str) -> Option<BatteryInfo> {
        let batteries = self.batteries.read().unwrap_or_else(|e| e.into_inner());
        batteries.get(device_id).cloned()
    }
}

#[async_trait::async_trait]
impl Plugin for BatteryPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.battery".to_string(),
            "kdeconnect.battery.request".to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.battery".to_string(),
            "kdeconnect.battery.request".to_string(),
        ]
    }

    async fn on_disconnected(&self, device_id: &str) {
        if let Ok(mut batteries) = self.batteries.write() {
            batteries.remove(device_id);
        }
        let mut estimates = self.estimates.write().unwrap_or_else(|e| e.into_inner());
        if let Some(estimate) = estimates.get_mut(device_id) {
            estimate.pause();
        }
    }

    fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
        let ask = Packet::new(
            "kdeconnect.battery.request".to_string(),
            // GSConnect battery.js:364-368 `_requestState` sends
            // {"request": true}. We sent an empty body (vk #1018).
            serde_json::json!({ "request": true }),
        );
        std::iter::once(ask).chain(self.own_packet()).collect()
    }

    fn tools(&self) -> Vec<Tool> {
        vec![Tool {
            name: "get_battery".to_string(),
            description: "Get battery status of a device".to_string(),
            capability: "kdeconnect.battery".to_string(),
            endpoint: "/api/v1/devices/{device_id}/battery".to_string(),
            method: "GET".to_string(),
            parameters: vec![ToolParameter {
                name: "device_id".to_string(),
                param_type: "string".to_string(),
                required: true,
                description: "Target device ID".to_string(),
            }],
            available: true,
        }]
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type == "kdeconnect.battery.request" {
            return Ok(self.own_packet().map(|own| vec![own]));
        }
        // Display-only (plugins::peer_value).
        let info: BatteryInfo = super::peer_value::display_body(device_id, &packet.body)?;
        // What a desktop without a battery sends: there is no charge to show.
        if info.current_charge == -1 {
            // Nor does the time without one count for the next.
            self.on_disconnected(device_id).await;
            self.plugin_events.broadcast(PluginEvent::Battery {
                device_id: device_id.to_string(),
                current_charge: info.current_charge,
                is_charging: info.is_charging,
                is_low: false,
                seconds_left: None,
            });
            return Ok(None);
        }
        if !(0..=100).contains(&info.current_charge) {
            return Err(super::peer_value::refuse(
                device_id,
                "currentCharge",
                "not a percentage",
            ));
        }

        info!(
            device_id = %device_id,
            charge = info.current_charge,
            charging = info.is_charging,
            event = "battery_update",
            "Received battery update"
        );

        if let Ok(mut batteries) = self.batteries.write() {
            batteries.insert(device_id.to_string(), info.clone());
        }
        {
            let mut estimates = self.estimates.write().unwrap_or_else(|e| e.into_inner());
            let estimate = estimates.entry(device_id.to_string()).or_default();
            let now = std::time::Instant::now();
            estimate.read(info.current_charge, info.is_charging, now);
        }

        self.plugin_events.broadcast(PluginEvent::Battery {
            device_id: device_id.to_string(),
            current_charge: info.current_charge,
            is_charging: info.is_charging,
            is_low: info.is_low(),
            seconds_left: self.seconds_left(device_id),
        });

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    fn make_plugin() -> BatteryPlugin {
        BatteryPlugin::new(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    #[tokio::test]
    async fn test_battery_plugin_capabilities() {
        let plugin = make_plugin();
        assert_eq!(plugin.name(), "battery");
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.battery".to_string()));
    }

    #[tokio::test]
    async fn test_handle_battery_packet_stores_data() {
        let plugin = make_plugin();
        let packet = Packet::new(
            "kdeconnect.battery".to_string(),
            serde_json::json!({
                "currentCharge": 85,
                "isCharging": true,
                "thresholdEvent": 0
            }),
        );

        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("Value expected to be present");
        let battery = plugin.get_battery("phone-1");
        assert!(battery.is_some());
        let battery = battery.expect("Value expected to be present");
        assert_eq!(battery.current_charge, 85);
        assert!(battery.is_charging);
    }

    #[tokio::test]
    async fn test_get_battery_none_initially() {
        let plugin = make_plugin();
        assert!(plugin.get_battery("test").is_none());
    }

    #[tokio::test]
    async fn test_handle_malformed_battery_packet() {
        let plugin = make_plugin();
        let packet = Packet::new(
            "kdeconnect.battery".to_string(),
            serde_json::json!({"garbage": true}),
        );
        let result = plugin.handle_packet("test", packet).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_outgoing_capabilities() {
        let plugin = make_plugin();
        assert!(plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.battery.request".to_string()));
    }

    #[tokio::test]
    async fn test_on_disconnected_cleans_up() {
        let plugin = make_plugin();
        let packet = Packet::new(
            "kdeconnect.battery".to_string(),
            serde_json::json!({
                "currentCharge": 85,
                "isCharging": true,
                "thresholdEvent": 0
            }),
        );
        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("Value expected to be present");
        assert!(plugin.get_battery("phone-1").is_some());

        // Ten minutes for each percent, measured when the second one passed.
        let now = std::time::Instant::now();
        let mut estimate = Estimate::default();
        for (level, minutes) in [(50, 20), (49, 10), (48, 0)] {
            let ago = std::time::Duration::from_secs(minutes * 60);
            estimate.read(level, false, now.checked_sub(ago).expect("up that long"));
        }
        let estimates = &plugin.estimates;
        let id = "phone-1".to_string();
        estimates.write().expect("lock").insert(id, estimate);
        assert_eq!(plugin.seconds_left("phone-1"), Some(48 * 600));

        plugin.on_disconnected("phone-1").await;
        assert!(plugin.get_battery("phone-1").is_none());
        assert_eq!(plugin.seconds_left("phone-1"), None);

        // Its battery is taken out: the time without one is no use of it.
        let says = |charge: i32| {
            let body = serde_json::json!({
                "currentCharge": charge, "isCharging": false, "thresholdEvent": 0
            });
            Packet::new("kdeconnect.battery".to_string(), body)
        };
        plugin.handle_packet("phone-1", says(48)).await.expect("ok");
        assert!(plugin.seconds_left("phone-1").is_some());
        plugin.handle_packet("phone-1", says(-1)).await.expect("ok");
        assert_eq!(plugin.seconds_left("phone-1"), None);
    }

    #[tokio::test]
    async fn test_on_connected_requests_battery() {
        // Was a DIVERGENCE PIN (vk #1018): we sent an empty body where
        // GSConnect sends {"request": true} (battery.js:364-368
        // `_requestState`). Aligned 2026-08-25; the pin said to invert to
        // assert_eq! when it landed, so this now asserts equality with the
        // upstream fixture rather than difference from it.
        let plugin = make_plugin();
        let packets = plugin.on_connected("test-device");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.battery.request");
        let upstream_body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/battery/request.json"),
            )
            .expect("battery/request.json"),
        )
        .expect("battery/request.json parses");
        assert_eq!(
            upstream_body["request"], true,
            "fixture is the upstream shape"
        );
        assert_eq!(
            packets[0].body, upstream_body,
            "on_connected must send the upstream request shape verbatim"
        );
    }

    #[tokio::test]
    async fn test_battery_broadcasts_event() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = BatteryPlugin::new(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.battery".to_string(),
            serde_json::json!({
                "currentCharge": 75,
                "isCharging": false,
                "thresholdEvent": 0
            }),
        );
        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("Value expected to be present");

        let event = rx.recv().await.expect("Value expected to be present");
        match event {
            PluginEvent::Battery {
                device_id,
                current_charge,
                is_charging,
                ..
            } => {
                assert_eq!(device_id, "phone-1");
                assert_eq!(current_charge, 75);
                assert!(!is_charging);
            }
            _ => panic!("Wrong event type"),
        }
    }
}
