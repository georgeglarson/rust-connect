//! Connectivity Report plugin
//!
//! Single Responsibility: Handle kdeconnect.connectivity_report packets
//! for receiving network signal and connectivity information from devices.
//!
//! Protocol (kdeconnect-android ConnectivityReportPlugin.kt):
//! - Incoming: kdeconnect.connectivity_report
//!   Body: { "signalStrengths": { "<subId>": { "signalStrength": 0-4, "networkType": "LTE",
//!   "name": "Vodafone", "slot": 0 } } }, the last two from newer versions

use std::collections::HashMap;
use std::sync::{Arc, RwLock as StdRwLock};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::events::{PluginEvent, PluginEventBroadcaster};
use super::plugin::Plugin;

/// No device has more; a longer report is cut off.
const MAX_SIMS: usize = 16;

/// One SIM of the device, or one modem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Sim {
    /// The number the device has for it: the `subId` of a message that is
    /// to go through it.
    pub id: i64,
    /// The operator's, or what the SIM is called on the device. Older
    /// devices do not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 0 to 4.
    pub signal_strength: i32,
    /// `LTE`, `5G`, …
    pub network_type: String,
}

pub struct ConnectivityPlugin {
    /// Each device's SIMs, in the order of their slots.
    reports: StdRwLock<HashMap<String, Vec<Sim>>>,
    plugin_events: Arc<PluginEventBroadcaster>,
}

impl ConnectivityPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            reports: StdRwLock::default(),
            plugin_events,
        }
    }

    /// The device's SIMs. `None` until it reports.
    pub fn sims(&self, device_id: &str) -> Option<Vec<Sim>> {
        let reports = self.reports.read().unwrap_or_else(|e| e.into_inner());
        reports.get(device_id).cloned()
    }
}

#[async_trait::async_trait]
impl Plugin for ConnectivityPlugin {
    fn name(&self) -> &str {
        "connectivity"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.connectivity_report".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // Nothing. The report is push-only: the phone sends it when the radio
        // state changes (kdeconnect-android
        // .../connectivityreport/ConnectivityReportPlugin.kt:51-68), and no
        // implementation consumes a `.request` — Android's
        // supportedPacketTypes is emptyArray() (:84) with onPacketReceived
        // returning false (:80-82), and kde's manifest declares
        // "X-KdeConnect-OutgoingPacketType": [] (plugins/connectivity-report/
        // kdeconnect_connectivity_report.json:155). The one mention anywhere
        // is prose in kde's plugins/connectivity-report/README:10.
        vec![]
    }

    async fn on_disconnected(&self, device_id: &str) {
        if let Ok(mut reports) = self.reports.write() {
            reports.remove(device_id);
        }
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type != "kdeconnect.connectivity_report" {
            return Ok(None);
        }

        // A connectivity report is only shown: an unusable value is
        // replaced by the default, with a warning (plugins::peer_value).
        use super::peer_value::display;
        let Some(entries) = display(
            device_id,
            &packet.body,
            "signalStrengths",
            serde_json::Value::as_object,
        ) else {
            return Ok(None);
        };
        let mut sims = Vec::new();
        for (sub_id, info) in entries.iter().take(MAX_SIMS) {
            let Ok(id) = sub_id.parse() else {
                warn!(
                    device_id = %device_id,
                    subscription_id = ?sub_id,
                    event = "peer_value_defaulted",
                    "A connectivity entry is of no SIM; skipping it"
                );
                continue;
            };
            // An entry that is not an object has nothing to show; a report
            // made of defaults would be invented.
            if !info.is_object() {
                warn!(
                    device_id = %device_id,
                    subscription_id = ?sub_id,
                    value = %super::peer_value::kind(info),
                    event = "peer_value_defaulted",
                    "A connectivity entry is not an object; skipping it"
                );
                continue;
            }
            // The peer reports a 0-4 signal strength; anything else is
            // unusable and shown as 0.
            let signal_strength = display(device_id, info, "signalStrength", |v| {
                super::peer_value::as_i32(v).filter(|s| (0..=4).contains(s))
            })
            .unwrap_or(0);
            let text = |key| display(device_id, info, key, serde_json::Value::as_str);
            let sim = Sim {
                id,
                name: text("name").map(str::to_string),
                signal_strength,
                network_type: text("networkType").unwrap_or("Unknown").to_string(),
            };
            info!(
                device_id = %device_id,
                subscription_id = ?sub_id,
                signal_strength = signal_strength,
                network_type = ?sim.network_type,
                event = "connectivity_report",
                "Received connectivity report"
            );
            // Without a slot the order is that of the ids, as in
            // connectivity_reportplugin.cpp:89-92.
            let slot = display(device_id, info, "slot", serde_json::Value::as_i64);
            sims.push((slot.unwrap_or(-1), id, sim));
        }
        sims.sort_by_key(|(slot, id, _)| (*slot, *id));
        let sims: Vec<Sim> = sims.into_iter().map(|(_, _, sim)| sim).collect();
        {
            let mut reports = self.reports.write().unwrap_or_else(|e| e.into_inner());
            reports.insert(device_id.to_string(), sims.clone());
        }
        self.plugin_events
            .broadcast(PluginEvent::ConnectivityUpdate {
                device_id: device_id.to_string(),
                sims,
            });

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    fn plugin() -> ConnectivityPlugin {
        ConnectivityPlugin::new(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    #[tokio::test]
    async fn a_report_of_thousands_of_sims_is_cut_off() {
        let plugin = plugin();
        let sims: serde_json::Map<_, _> = (0..5_000)
            .map(|id| (id.to_string(), serde_json::json!({ "signalStrength": 1 })))
            .collect();
        let packet = Packet::new(
            "kdeconnect.connectivity_report".to_string(),
            serde_json::json!({ "signalStrengths": sims }),
        );
        plugin.handle_packet("phone", packet).await.unwrap();
        assert_eq!(plugin.sims("phone").unwrap().len(), MAX_SIMS);
    }

    #[tokio::test]
    async fn test_connectivity_plugin_name() {
        let plugin = plugin();
        assert_eq!(plugin.name(), "connectivity");
    }

    #[tokio::test]
    async fn test_connectivity_capabilities() {
        let plugin = plugin();
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.connectivity_report".to_string()));
    }

    #[tokio::test]
    async fn test_handle_connectivity_packet() {
        // Upstream wire literal — see fixture provenance
        // tests/fixtures/upstream-wire/provenance.yaml: connectivity/report.json
        // cited against kdeconnect-android ConnectivityReportPlugin.kt:51-68.
        let plugin = plugin();
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/connectivity/report.json"),
            )
            .expect("connectivity/report.json"),
        )
        .expect("connectivity/report.json parses");
        let packet = Packet::new("kdeconnect.connectivity_report".to_string(), body);
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
    }

    /// A signal strength is only shown, so one that cannot be used (the
    /// wrong type, or outside i32, which `as i32` used to wrap into a
    /// negative strength) is reported as the default, 0, with a warning
    /// naming the device (plugins::peer_value).
    #[tokio::test]
    async fn test_unusable_signal_strength_reads_as_the_default_with_a_warning() {
        for value in [
            serde_json::json!(u64::MAX),
            serde_json::json!(i32::MAX as i64 + 1),
            serde_json::json!(2.5),
            serde_json::json!("3"),
            serde_json::json!(5),
            serde_json::json!(-1),
        ] {
            let plugin = plugin();
            let packet = Packet::new(
                "kdeconnect.connectivity_report".to_string(),
                serde_json::json!({
                    "signalStrengths": { "6": { "signalStrength": value.clone(), "networkType": "LTE" } }
                }),
            );
            let lines = crate::utils::log_capture::capture_logs_async(|| async {
                assert!(plugin.handle_packet("device1", packet).await.is_ok());
            })
            .await;
            let sims = plugin.sims("device1").unwrap();
            assert_eq!(sims[0].signal_strength, 0, "signalStrength = {value}");
            assert_eq!(sims[0].network_type, "LTE");
            assert!(
                crate::utils::log_capture::has_event(&lines, "peer_value_defaulted")
                    && lines.join("\n").contains("device1"),
                "signalStrength = {value} is reported: {lines:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_on_disconnected_clears_report() {
        let plugin = plugin();
        let packet = Packet::new(
            "kdeconnect.connectivity_report".to_string(),
            serde_json::json!({
                "signalStrengths": {
                    "6": {
                        "signalStrength": 4,
                        "networkType": "LTE"
                    }
                }
            }),
        );
        plugin
            .handle_packet("device1", packet)
            .await
            .expect("Value expected to be present");
        assert_eq!(plugin.sims("device1").unwrap().len(), 1);

        plugin.on_disconnected("device1").await;
        assert_eq!(plugin.sims("device1"), None);
    }

    /// Every SIM in the order of the slots, and one that was taken out is
    /// gone with the next report.
    #[tokio::test]
    async fn every_sim_is_kept_in_its_order() {
        let events = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut heard = events.subscribe();
        let plugin = ConnectivityPlugin::new(events);
        let report = |sims| {
            Packet::new(
                "kdeconnect.connectivity_report".to_string(),
                serde_json::json!({ "signalStrengths": sims }),
            )
        };
        let sim = |id, name: Option<&str>, signal_strength, network_type: &str| Sim {
            id,
            name: name.map(str::to_string),
            signal_strength,
            network_type: network_type.to_string(),
        };
        let both = report(serde_json::json!({
            "2": { "signalStrength": 4, "networkType": "5G", "name": "Work", "slot": 1 },
            "10": { "signalStrength": 1, "networkType": "LTE", "name": "Home", "slot": 0 },
            "11": "not a SIM",
            "none": { "signalStrength": 2 },
        }));
        plugin.handle_packet("device1", both).await.unwrap();
        let expected = [
            sim(10, Some("Home"), 1, "LTE"),
            sim(2, Some("Work"), 4, "5G"),
        ];
        assert_eq!(plugin.sims("device1"), Some(expected.to_vec()));
        match heard.recv().await.unwrap() {
            PluginEvent::ConnectivityUpdate { device_id, sims } => {
                assert_eq!((device_id.as_str(), &sims[..]), ("device1", &expected[..]));
            }
            other => panic!("not this: {other:?}"),
        }

        // Without slots the ids count, as numbers.
        let older = report(serde_json::json!({
            "10": { "signalStrength": 3, "networkType": "HSPA" },
            "9": { "signalStrength": 2, "networkType": "LTE" },
        }));
        plugin.handle_packet("device1", older).await.unwrap();
        let expected = [sim(9, None, 2, "LTE"), sim(10, None, 3, "HSPA")];
        assert_eq!(plugin.sims("device1"), Some(expected.to_vec()));
        plugin
            .handle_packet("device1", report(serde_json::json!({})))
            .await
            .unwrap();
        assert_eq!(plugin.sims("device1"), Some(vec![]), "none, and it said so");
    }

    /// Connect must send NOTHING. `kdeconnect.connectivity_report.request` is
    /// implemented by no upstream: kdeconnect-android
    /// .../connectivityreport/ConnectivityReportPlugin.kt:80-84 returns false
    /// from onPacketReceived and declares `supportedPacketTypes = emptyArray()`;
    /// kdeconnect-kde plugins/connectivity-report/kdeconnect_connectivity_report.json:155
    /// declares `"X-KdeConnect-OutgoingPacketType": []`. The report is
    /// push-only (ConnectivityReportPlugin.kt:51-68).
    #[tokio::test]
    async fn test_on_connected_sends_nothing() {
        let plugin = plugin();
        assert!(plugin.on_connected("test-device").is_empty());
    }

    #[tokio::test]
    async fn test_no_outgoing_capabilities() {
        let plugin = plugin();
        assert!(plugin.outgoing_capabilities().is_empty());
    }
}
