//! Telephony plugin
//!
//! Single Responsibility: Handle kdeconnect.telephony packets for incoming
//! call and SMS notifications from the remote device.

use std::collections::HashMap;
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::info;

use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::plugin::Plugin;
use super::tool::{Tool, ToolParameter};

/// One telephony event as the phone sends it.
///
/// Wire shape from kdeconnect-android .../plugins/telephony/TelephonyPlugin.kt:
/// `phoneNumber` (:99), `contactName` (:78, :95), `phoneThumbnail` as a
/// base64 JPEG (:87), and `event` from the vocabulary "ringing" (:105),
/// "talking" (:109), "missedCall" (:129), plus the legacy "sms" that
/// kdeconnect-kde ignores (plugins/telephony/telephonyplugin.cpp:82).
/// kde reads the same keys at telephonyplugin.cpp:22-25.
///
/// There is no `timestamp` on this packet in any upstream implementation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TelephonyInfo {
    pub event: String,
    #[serde(default)]
    pub phone_number: Option<String>,
    #[serde(default)]
    pub contact_name: Option<String>,
    #[serde(default)]
    pub phone_thumbnail: Option<String>,
    /// The call ended. Android RESENDS the last event with this set, as a
    /// JSON STRING "true" (TelephonyPlugin.kt:113-116); a v8+ peer may send a
    /// real bool. kde checks it before anything else (telephonyplugin.cpp:74).
    /// Same both-encodings shape pausemusic already handles
    /// (src/plugins/pausemusic.rs:76-82).
    #[serde(default, deserialize_with = "de_is_cancel")]
    pub is_cancel: bool,
    /// When rust-connect received this event, ms since the epoch. The
    /// phone sends no time; `record` overwrites whatever a packet carried.
    /// (Not skip_deserializing: utoipa 4 drops such fields from the schema,
    /// and API clients read them back.)
    #[serde(default)]
    pub received_at: Option<i64>,
    /// When the phone said this event ended (its cancel), ms since the
    /// epoch. Set only by `record`.
    #[serde(default)]
    pub ended_at: Option<i64>,
}

/// A bool, or the string "true" / "false" (case-insensitive). Anything
/// else is unusable: `None`. Shared with pausemusic, which reads the same
/// packet, so the two agree on what a cancel is.
pub(crate) fn is_cancel_value(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        serde_json::Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

fn de_is_cancel<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize as _;
    let value = serde_json::Value::deserialize(deserializer)?;
    // Null is absence (not a cancel); an unusable value is an error, so
    // display_body warns and the default (not a cancel) applies.
    if value.is_null() {
        return Ok(false);
    }
    is_cancel_value(&value).ok_or_else(|| serde::de::Error::custom("isCancel is not a boolean"))
}

/// Cap on retained call events per device (2026-09-02 audit, B5): each
/// entry may carry a base64 `phoneThumbnail`, and a paired peer could grow
/// the log without bound for the life of a connection. Oldest out.
pub const MAX_CALLS_PER_DEVICE: usize = 100;

pub struct TelephonyPlugin {
    calls: Arc<StdRwLock<HashMap<String, Vec<TelephonyInfo>>>>,
    plugin_events: Arc<PluginEventBroadcaster>,
}

impl TelephonyPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            calls: Arc::new(StdRwLock::new(HashMap::new())),
            plugin_events,
        }
    }

    pub fn get_calls(&self, device_id: &str) -> Vec<TelephonyInfo> {
        let calls = self.calls.read().unwrap_or_else(|e| e.into_inner());
        calls.get(device_id).cloned().unwrap_or_default()
    }

    /// Stores one decoded call event received at `now` (ms since the
    /// epoch) and returns it with its time set.
    pub(crate) fn record(
        &self,
        device_id: &str,
        mut info: TelephonyInfo,
        now: i64,
    ) -> TelephonyInfo {
        info.received_at = Some(now);
        info.ended_at = None;
        // A cancel RESENDS the previous event (TelephonyPlugin.kt:113-116),
        // so it is the END of the call already in the list, not a new one.
        // kdeconnect-kde returns before creating any notification
        // (telephonyplugin.cpp:74-79). Appending would duplicate the entry;
        // instead the newest open entry it repeats (same event, same
        // number) is marked ended.
        if info.is_cancel {
            if let Ok(mut calls) = self.calls.write() {
                if let Some(open) = calls.get_mut(device_id).and_then(|log| {
                    log.iter_mut().rev().find(|c| {
                        c.ended_at.is_none()
                            && c.event == info.event
                            && c.phone_number == info.phone_number
                    })
                }) {
                    open.ended_at = Some(now);
                }
            }
        } else {
            if let Ok(mut calls) = self.calls.write() {
                let log = calls.entry(device_id.to_string()).or_default();
                // Answering sends talking and never ends the ringing
                // (seen on the S21): talking closes that number's ringing.
                if info.event == "talking" {
                    if let Some(open) = log.iter_mut().rev().find(|c| {
                        c.ended_at.is_none()
                            && c.event == "ringing"
                            && c.phone_number == info.phone_number
                    }) {
                        open.ended_at = Some(now);
                    }
                }
                log.push(info.clone());
                if log.len() > MAX_CALLS_PER_DEVICE {
                    let excess = log.len() - MAX_CALLS_PER_DEVICE;
                    log.drain(..excess);
                }
            }
        }

        info
    }
}

/// Desktop -> phone "mute the ringing call".
///
/// kdeconnect-kde sends this from a "Mute Call" action it attaches to the
/// ringing notification (`plugins/telephony/telephonyplugin.cpp:66,87-91`);
/// all three upstreams declare it outgoing
/// (`tests/fixtures/upstream-capabilities/*.yaml`).
pub const MUTE_REQUEST_PACKET_TYPE: &str = "kdeconnect.telephony.request_mute";

impl TelephonyPlugin {
    /// The mute-request packet, exactly as kdeconnect-kde builds it.
    ///
    /// The body is NOT empty: upstream sends `{"action": "mute"}`
    /// (`telephonyplugin.cpp:89`). Pure so the wire shape is pinned by a unit
    /// test with no device, no socket and no connection manager.
    pub fn mute_request_packet() -> Packet {
        Packet::new(
            MUTE_REQUEST_PACKET_TYPE.to_string(),
            serde_json::json!({ "action": "mute" }),
        )
    }
}

#[async_trait::async_trait]
impl Plugin for TelephonyPlugin {
    fn name(&self) -> &str {
        "telephony"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.telephony".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![MUTE_REQUEST_PACKET_TYPE.to_string()]
    }

    async fn on_disconnected(&self, device_id: &str) {
        if let Ok(mut calls) = self.calls.write() {
            calls.remove(device_id);
        }
    }

    fn tools(&self) -> Vec<Tool> {
        vec![Tool {
            name: "get_telephony".to_string(),
            description: "Get recent telephony events from a device".to_string(),
            capability: "kdeconnect.telephony".to_string(),
            endpoint: "/api/v1/devices/{device_id}/telephony".to_string(),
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
        // It ends a call here and resumes the music in pausemusic: both
        // refuse a packet where it is unusable.
        super::peer_value::action(device_id, &packet.body, "isCancel", is_cancel_value)?;
        // Display-only: the call is shown (plugins::peer_value).
        let info: TelephonyInfo = super::peer_value::display_body(device_id, &packet.body)?;
        // The phone sends no time (TelephonyPlugin.kt); this is ours.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        // Mask by CHARACTER, not by byte: phoneNumber is peer-controlled and
        // a byte slice panics when the tail splits a multi-byte character.
        let masked_number = info.phone_number.as_ref().map(|n| {
            let count = n.chars().count();
            if count > 4 {
                let tail: String = n.chars().skip(count - 4).collect();
                format!("****{tail}")
            } else {
                n.clone()
            }
        });

        info!(
            device_id = %device_id,
            event_type = ?info.event,
            phone_number = ?masked_number,
            is_cancel = info.is_cancel,
            event = "telephony_update",
            "Received telephony update"
        );

        let info = self.record(device_id, info, now);

        self.plugin_events.broadcast(PluginEvent::TelephonyUpdate {
            device_id: device_id.to_string(),
            info,
        });

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    fn setup() -> (TelephonyPlugin, Arc<PluginEventBroadcaster>) {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        (TelephonyPlugin::new(broadcaster.clone()), broadcaster)
    }

    fn telephony_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.telephony".to_string(), body)
    }

    #[test]
    fn test_mute_request_wire_shape_matches_upstream() {
        // kdeconnect-kde plugins/telephony/telephonyplugin.cpp:89 —
        //   NetworkPacket(PACKET_TYPE_TELEPHONY_REQUEST_MUTE,
        //                 {{"action", "mute"}})
        // The body is NOT empty. The lane brief said "likely empty-body,
        // verify, don't assume", and the assumption would have been wrong.
        let packet = TelephonyPlugin::mute_request_packet();
        assert_eq!(packet.packet_type, MUTE_REQUEST_PACKET_TYPE);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/telephony/request_mute.json");
        let upstream = std::fs::read_to_string(path).expect("the fixture");
        let upstream: serde_json::Value = serde_json::from_str(&upstream).expect("JSON");
        assert_eq!(packet.body, upstream);
    }

    #[tokio::test]
    async fn test_mute_request_is_advertised_as_outgoing() {
        // All three upstreams declare it outgoing
        // (tests/fixtures/upstream-capabilities/*.yaml). Advertising it is
        // what tells the phone we can send it.
        let (plugin, _) = setup();
        assert!(
            plugin
                .outgoing_capabilities()
                .contains(&MUTE_REQUEST_PACKET_TYPE.to_string()),
            "outgoing was {:?}",
            plugin.outgoing_capabilities()
        );
    }

    #[tokio::test]
    async fn test_mute_request_is_not_claimed_as_incoming() {
        // We SEND request_mute; the phone consumes it. Claiming it incoming
        // would advertise a handler that does not exist.
        let (plugin, _) = setup();
        assert!(!plugin
            .incoming_capabilities()
            .contains(&MUTE_REQUEST_PACKET_TYPE.to_string()));
    }

    #[tokio::test]
    async fn test_telephony_plugin_name_and_capabilities() {
        let (plugin, _) = setup();
        assert_eq!(plugin.name(), "telephony");
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.telephony".to_string()));
        // Was `is_empty()` while the plugin was receive-only. The mute leg
        // (vk #1043) makes request_mute the ONE outgoing capability, so pin
        // the exact set rather than loosening the assertion to nothing.
        assert_eq!(
            plugin.outgoing_capabilities(),
            vec![MUTE_REQUEST_PACKET_TYPE.to_string()]
        );
    }

    /// EXACT body Android sends on an incoming call with contacts permission
    /// granted (kdeconnect-android .../telephony/TelephonyPlugin.kt:78,99,105).
    /// Fixture: tests/fixtures/upstream-wire/telephony/ringing.json
    ///   kdeconnect-android@a88f6fa0 TelephonyPlugin.kt:78,95,99,105
    #[tokio::test]
    async fn test_ringing_real_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/telephony/ringing.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read telephony ringing fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        plugin
            .handle_packet("device1", telephony_packet(upstream_body))
            .await
            .unwrap();
        let calls = plugin.get_calls("device1");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].event, "ringing");
        assert_eq!(calls[0].phone_number.as_deref(), Some("+1234567890"));
        assert_eq!(calls[0].contact_name.as_deref(), Some("John Doe"));
        assert!(!calls[0].is_cancel);
    }

    /// Regression: `number` was this plugin's own invention. A packet
    /// carrying only that key must capture nothing, so nobody reintroduces
    /// it as an "alias" without evidence it is on the wire.
    #[tokio::test]
    async fn test_invented_number_field_captures_nothing() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                telephony_packet(serde_json::json!({
                    "event": "ringing",
                    "number": "+1234567890"
                })),
            )
            .await
            .unwrap();
        let calls = plugin.get_calls("device1");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].phone_number.is_none());
    }

    /// The real event vocabulary: ringing (TelephonyPlugin.kt:105), talking
    /// (:109), missedCall (:129). "incoming" and "missed" were ours.
    #[tokio::test]
    async fn test_real_event_vocabulary_is_recorded() {
        let (plugin, _) = setup();
        for event in ["ringing", "talking", "missedCall"] {
            plugin
                .handle_packet(
                    "device1",
                    telephony_packet(serde_json::json!({
                        "event": event,
                        "phoneNumber": "+1234567890"
                    })),
                )
                .await
                .unwrap();
        }
        let calls = plugin.get_calls("device1");
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].event, "missedCall");
    }

    /// EXACT cancel shape: the LAST packet resent with isCancel as a JSON
    /// STRING (TelephonyPlugin.kt:113-116). It ends the call it names, so it
    /// must not append a second call-list entry.
    #[tokio::test]
    async fn test_cancel_string_true_does_not_append_duplicate() {
        let (plugin, _) = setup();
        let ringing = serde_json::json!({
            "event": "ringing",
            "phoneNumber": "+1234567890",
            "contactName": "John Doe"
        });
        plugin
            .handle_packet("device1", telephony_packet(ringing.clone()))
            .await
            .unwrap();

        let mut cancel = ringing;
        cancel["isCancel"] = serde_json::Value::String("true".to_string());
        plugin
            .handle_packet("device1", telephony_packet(cancel))
            .await
            .unwrap();

        assert_eq!(plugin.get_calls("device1").len(), 1);
    }

    /// A v8+ peer may send a real bool; kde's QVariant read accepts either
    /// (telephonyplugin.cpp:74).
    #[tokio::test]
    async fn test_cancel_bool_true_recognized() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                telephony_packet(serde_json::json!({ "event": "talking" })),
            )
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                telephony_packet(serde_json::json!({ "event": "talking", "isCancel": true })),
            )
            .await
            .unwrap();
        assert_eq!(plugin.get_calls("device1").len(), 1);
    }

    /// The cancel still reaches subscribers so a UI can close its banner,
    /// the way kde closes m_currentCallNotification (telephonyplugin.cpp:74-78).
    #[tokio::test]
    async fn test_cancel_is_broadcast_with_flag_set() {
        let (plugin, broadcaster) = setup();
        let mut rx = broadcaster.subscribe();
        plugin
            .handle_packet(
                "device1",
                telephony_packet(serde_json::json!({ "event": "ringing", "isCancel": "true" })),
            )
            .await
            .unwrap();
        let event = rx.recv().await.expect("Value expected to be present");
        match event {
            PluginEvent::TelephonyUpdate { device_id, info } => {
                assert_eq!(device_id, "device1");
                assert!(info.is_cancel);
            }
            _ => panic!("Wrong event type"),
        }
    }

    #[tokio::test]
    async fn test_is_cancel_value_parsing() {
        assert_eq!(is_cancel_value(&serde_json::json!(true)), Some(true));
        assert_eq!(is_cancel_value(&serde_json::json!("true")), Some(true));
        assert_eq!(is_cancel_value(&serde_json::json!("TRUE")), Some(true));
        assert_eq!(is_cancel_value(&serde_json::json!(false)), Some(false));
        assert_eq!(is_cancel_value(&serde_json::json!("false")), Some(false));
        assert_eq!(is_cancel_value(&serde_json::json!(1)), None);
        assert_eq!(is_cancel_value(&serde_json::json!("yes")), None);
        assert_eq!(is_cancel_value(&serde_json::json!(null)), None);
    }

    /// Base64 JPEG of the contact photo (TelephonyPlugin.kt:87,
    /// telephonyplugin.cpp:25).
    #[tokio::test]
    async fn test_phone_thumbnail_captured() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                telephony_packet(serde_json::json!({
                    "event": "ringing",
                    "phoneNumber": "+1234567890",
                    "phoneThumbnail": "/9j/4AAQSkZJRg=="
                })),
            )
            .await
            .unwrap();
        assert_eq!(
            plugin.get_calls("device1")[0].phone_thumbnail.as_deref(),
            Some("/9j/4AAQSkZJRg==")
        );
    }

    /// phoneNumber is peer-controlled. Masking used to slice bytes, which
    /// panics when the last four bytes split a multi-byte character.
    #[tokio::test]
    async fn test_multibyte_phone_number_does_not_panic() {
        let (plugin, _) = setup();
        assert!(plugin
            .handle_packet(
                "device1",
                telephony_packet(serde_json::json!({
                    "event": "ringing",
                    "phoneNumber": "☎☎☎☎☎"
                })),
            )
            .await
            .is_ok());
        assert_eq!(plugin.get_calls("device1").len(), 1);
    }

    /// B5 (2026-09-02 audit): the per-device call log grew without bound
    /// for the life of a connection, each entry carrying a base64
    /// thumbnail. Oldest entries are evicted past `MAX_CALLS_PER_DEVICE`.
    #[tokio::test]
    async fn test_call_log_is_capped_per_device() {
        let (plugin, _broadcaster) = setup();
        for i in 0..(MAX_CALLS_PER_DEVICE + 25) {
            let packet = Packet::new(
                "kdeconnect.telephony".to_string(),
                serde_json::json!({
                    "event": "missedCall",
                    "phoneNumber": format!("+1555{i:07}"),
                    "contactName": format!("caller {i}")
                }),
            );
            plugin
                .handle_packet("phone1", packet)
                .await
                .expect("handle");
        }
        let calls = plugin.get_calls("phone1");
        assert_eq!(calls.len(), MAX_CALLS_PER_DEVICE, "call log must be capped");
        assert_eq!(
            calls.last().and_then(|c| c.contact_name.as_deref()),
            Some(format!("caller {}", MAX_CALLS_PER_DEVICE + 24).as_str()),
            "the newest call must survive eviction"
        );
    }

    #[tokio::test]
    async fn test_on_disconnected_clears_calls() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                telephony_packet(
                    serde_json::json!({ "event": "ringing", "phoneNumber": "+1234567890" }),
                ),
            )
            .await
            .unwrap();
        assert_eq!(plugin.get_calls("device1").len(), 1);
        plugin.on_disconnected("device1").await;
        assert!(plugin.get_calls("device1").is_empty());
    }

    #[tokio::test]
    async fn test_telephony_info_defaults() {
        let info: TelephonyInfo = serde_json::from_value(serde_json::json!({ "event": "ringing" }))
            .expect("Value expected to be present");
        assert_eq!(info.event, "ringing");
        assert!(info.phone_number.is_none());
        assert!(info.contact_name.is_none());
        assert!(info.phone_thumbnail.is_none());
        assert!(!info.is_cancel);
    }

    // =====================================================================
    // Real phone: calls to a Galaxy S21 (KDE Connect Android 1.37.6),
    // recorded 2026-12-11 and scrubbed (number, contact name and photo
    // replaced). Two calls left to ring out, one answered. Issue #200.
    // =====================================================================

    fn s21_calls() -> Vec<Packet> {
        let raw = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/upstream-wire/telephony/s21_calls.json"),
        )
        .expect("telephony/s21_calls.json");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("parses");
        rows.into_iter()
            .map(|r| Packet::new(r["type"].as_str().unwrap().to_string(), r["body"].clone()))
            .collect()
    }

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    /// Every stored call event carries when rust-connect received it; the
    /// phone sends no time (#200: the page showed none).
    #[tokio::test]
    async fn test_real_calls_carry_the_time_they_arrived() {
        let (plugin, _b) = setup();
        let before = now_ms();
        for p in s21_calls() {
            plugin.handle_packet("s21", p).await.unwrap();
        }
        let after = now_ms();
        let calls = plugin.get_calls("s21");
        let events: Vec<&str> = calls.iter().map(|c| c.event.as_str()).collect();
        assert_eq!(
            events,
            [
                "ringing",
                "missedCall",
                "ringing",
                "missedCall",
                "ringing",
                "talking"
            ]
        );
        for c in &calls {
            let at = c.received_at.expect("received_at");
            assert!(before <= at && at <= after, "{at} not in {before}..{after}");
        }
    }

    /// A cancel ends the event it repeats: the ringing that went unanswered
    /// and the answered call's talking are marked ended; nothing else is.
    #[tokio::test]
    async fn test_real_call_ends_mark_the_event_they_end() {
        let (plugin, _b) = setup();
        for p in s21_calls() {
            plugin.handle_packet("s21", p).await.unwrap();
        }
        let ended: Vec<bool> = plugin
            .get_calls("s21")
            .iter()
            .map(|c| c.ended_at.is_some())
            .collect();
        assert_eq!(ended, [true, false, true, false, true, true]);
        for c in plugin.get_calls("s21") {
            if let (Some(a), Some(e)) = (c.received_at, c.ended_at) {
                assert!(e >= a);
            }
        }
    }

    /// A call ends at the time its end arrives: the stored interval is the
    /// gap between the two packets, never zero.
    #[test]
    fn test_a_call_ends_when_its_end_arrives() {
        let (plugin, _b) = setup();
        let info = |cancel: bool| TelephonyInfo {
            event: "talking".to_string(),
            phone_number: Some("+15550000001".to_string()),
            contact_name: None,
            phone_thumbnail: None,
            is_cancel: cancel,
            received_at: None,
            ended_at: None,
        };
        plugin.record("s21", info(false), 1_000);
        plugin.record("s21", info(true), 7_408);
        let c = &plugin.get_calls("s21")[0];
        assert_eq!((c.received_at, c.ended_at), (Some(1_000), Some(7_408)));
    }

    /// A phone's junk in the time keys never drops its call.
    #[tokio::test]
    async fn test_junk_times_from_a_phone_still_store_the_call() {
        let (plugin, _b) = setup();
        let packet = Packet::new(
            "kdeconnect.telephony".to_string(),
            serde_json::json!({"event": "ringing", "phoneNumber": "+15550000001",
                               "receivedAt": "junk", "endedAt": {"a": 2}}),
        );
        plugin.handle_packet("s21", packet).await.unwrap();
        let c = &plugin.get_calls("s21")[0];
        assert!(c.received_at.unwrap() > 1_700_000_000_000);
        assert_eq!(c.ended_at, None);
    }

    /// An API client reading a call back gets the times the daemon sent.
    #[test]
    fn test_a_call_reads_back_with_its_times() {
        let json = serde_json::json!({"event": "talking", "phoneNumber": "+15550000001",
                                      "isCancel": false, "receivedAt": 1000, "endedAt": 7408});
        let c: TelephonyInfo = serde_json::from_value(json).unwrap();
        assert_eq!((c.received_at, c.ended_at), (Some(1000), Some(7408)));
    }

    fn call(event: &str, number: &str, cancel: bool) -> Packet {
        Packet::new(
            "kdeconnect.telephony".to_string(),
            serde_json::json!({"event": event, "phoneNumber": number, "isCancel": cancel}),
        )
    }

    /// Two calls ringing from one number, then two ends: each end takes
    /// the newest call still open, so both close.
    #[tokio::test]
    async fn test_each_end_closes_a_different_open_call() {
        let (plugin, _b) = setup();
        for p in [
            call("ringing", "+15550000001", false),
            call("ringing", "+15550000001", false),
            call("ringing", "+15550000001", true),
        ] {
            plugin.handle_packet("s21", p).await.unwrap();
        }
        let ended = |plugin: &TelephonyPlugin| -> Vec<bool> {
            plugin
                .get_calls("s21")
                .iter()
                .map(|c| c.ended_at.is_some())
                .collect()
        };
        assert_eq!(
            ended(&plugin),
            [false, true],
            "the first end takes the newest"
        );
        plugin
            .handle_packet("s21", call("ringing", "+15550000001", true))
            .await
            .unwrap();
        assert_eq!(ended(&plugin), [true, true]);
    }

    /// An end closes only the event it repeats: a ringing end never closes
    /// a missed call, even one that arrived after the ringing.
    #[tokio::test]
    async fn test_an_end_closes_only_its_own_event() {
        let (plugin, _b) = setup();
        for p in [
            call("ringing", "+15550000001", false),
            call("missedCall", "+15550000001", false),
            call("ringing", "+15550000001", true),
        ] {
            plugin.handle_packet("s21", p).await.unwrap();
        }
        let calls = plugin.get_calls("s21");
        assert!(calls[0].ended_at.is_some());
        assert_eq!(calls[1].ended_at, None);
    }

    /// Answering sends talking with no end for the ringing: talking closes
    /// that number's open ringing, and no other number's.
    #[tokio::test]
    async fn test_answering_ends_the_ringing() {
        let (plugin, _b) = setup();
        for p in [
            call("ringing", "+15550000001", false),
            call("missedCall", "+15550000001", false),
            call("ringing", "+15550000002", false),
            call("talking", "+15550000001", false),
        ] {
            plugin.handle_packet("s21", p).await.unwrap();
        }
        let ended: Vec<bool> = plugin
            .get_calls("s21")
            .iter()
            .map(|c| c.ended_at.is_some())
            .collect();
        assert_eq!(ended, [true, false, false, false]);
    }

    /// The times are rust-connect's own: a phone cannot set them.
    #[tokio::test]
    async fn test_a_phone_cannot_set_the_times() {
        let (plugin, _b) = setup();
        let packet = Packet::new(
            "kdeconnect.telephony".to_string(),
            serde_json::json!({"event": "ringing", "phoneNumber": "+15550000001",
                               "receivedAt": 1, "endedAt": 2}),
        );
        plugin.handle_packet("s21", packet).await.unwrap();
        let c = &plugin.get_calls("s21")[0];
        assert!(c.received_at.unwrap() > 1_700_000_000_000);
        assert_eq!(c.ended_at, None);
    }

    /// The API names the fields as the phone does, plus the two times.
    #[tokio::test]
    async fn test_the_api_shape_of_a_call() {
        let (plugin, _b) = setup();
        for p in s21_calls() {
            plugin.handle_packet("s21", p).await.unwrap();
        }
        let c = &plugin.get_calls("s21")[0];
        let v = serde_json::to_value(c).unwrap();
        for key in ["event", "phoneNumber", "isCancel"] {
            assert!(v.get(key).is_some(), "{key} missing from {v}");
        }
        assert_eq!(v["receivedAt"], c.received_at.unwrap());
        assert_eq!(v["endedAt"], c.ended_at.unwrap());
        assert!(v.get("number").is_none());
    }
}
