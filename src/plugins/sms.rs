//! SMS plugin
//!
//! Single Responsibility: Handle kdeconnect.sms packets.

use std::collections::HashMap;
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::{info, trace};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::plugin::Plugin;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct SmsAddress {
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SmsMessage {
    #[serde(rename = "messageID")]
    pub message_id: Option<i64>,
    // The Android app sends its database column names (`thread_id`,
    // `_id`, `sub_id`; captured from KDE Connect Android 1.37.6,
    // 2026-12-10). The API keeps answering with the names below.
    #[serde(rename = "threadID", alias = "thread_id", default)]
    pub thread_id: Option<i64>,
    #[serde(default)]
    pub addresses: Vec<SmsAddress>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub date: Option<i64>,
    #[serde(rename = "type", default)]
    pub message_type: Option<i32>,
    #[serde(default)]
    pub read: Option<i32>,
    #[serde(rename = "uID", alias = "_id")]
    pub uid: Option<i64>,
    #[serde(default)]
    pub event: Option<i32>,
    #[serde(rename = "subscriptionID", alias = "sub_id")]
    pub subscription_id: Option<i32>,
    #[serde(rename = "attachments")]
    pub attachments: Option<Vec<serde_json::Value>>,
}

impl SmsMessage {
    /// Whether this is the message with id `uid` that `other` is. Android
    /// numbers SMS and MMS rows in separate tables, so an id names a
    /// message only together with which of the two it is; the app sends
    /// an MMS with an `attachments` list and an SMS without one.
    fn is_same_message(&self, uid: i64, other: &SmsMessage) -> bool {
        self.uid == Some(uid) && self.attachments.is_some() == other.attachments.is_some()
    }
}

type ThreadKey = (String, i64);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct SmsThread {
    pub thread_id: i64,
    pub read_count: usize,
    pub addresses: Vec<SmsAddress>,
    pub name: Option<String>,
    pub snippet: Option<String>,
}

type SmsThreadStore = HashMap<ThreadKey, Vec<SmsMessage>>;

/// Caps on peer-fed SMS state (2026-09-02 audit, B5): thread ids are
/// peer-controlled, so both the thread count per device and the messages
/// per thread are bounded, oldest out.
pub const MAX_SMS_THREADS_PER_DEVICE: usize = 200;
pub const MAX_SMS_MESSAGES_PER_THREAD: usize = 500;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SmsMessagePayload {
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub messages: Vec<SmsMessage>,
}

pub struct SmsPlugin {
    threads: Arc<StdRwLock<SmsThreadStore>>,
}

impl Default for SmsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SmsPlugin {
    pub fn new() -> Self {
        Self {
            threads: Arc::new(StdRwLock::new(HashMap::new())),
        }
    }

    pub fn get_threads(&self, device_id: &str) -> Vec<SmsThread> {
        let threads = self.threads.read().unwrap_or_else(|e| e.into_inner());
        threads
            .iter()
            .filter(|((did, _), _)| did == device_id)
            .map(|((_, thread_id), msgs)| {
                let read_count = msgs.len();
                let addresses = msgs
                    .first()
                    .map(|m| m.addresses.clone())
                    .unwrap_or_default();
                let snippet = msgs.last().and_then(|m| m.body.clone());
                SmsThread {
                    thread_id: *thread_id,
                    read_count,
                    addresses,
                    name: None,
                    snippet,
                }
            })
            .collect()
    }

    pub fn get_thread(&self, device_id: &str, thread_id: i64) -> Vec<SmsMessage> {
        let threads = self.threads.read().unwrap_or_else(|e| e.into_inner());
        threads
            .get(&(device_id.to_string(), thread_id))
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl Plugin for SmsPlugin {
    fn name(&self) -> &str {
        "sms"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.sms.messages".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.sms.request".to_string(),
            "kdeconnect.sms.request_conversations".to_string(),
        ]
    }

    fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
        vec![Packet::new(
            "kdeconnect.sms.request_conversations".to_string(),
            serde_json::json!({}),
        )]
    }

    async fn on_disconnected(&self, device_id: &str) {
        if let Ok(mut threads) = self.threads.write() {
            threads.retain(|(did, _), _| did != device_id);
        }
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        // Display-only: the messages are shown (plugins::peer_value). Each
        // message is read on its own, so one bad field costs that field,
        // and a message that cannot be read at all costs only itself.
        let raw: Vec<serde_json::Value> = match &packet.body {
            serde_json::Value::Array(messages) => messages.clone(),
            // A body that is neither the list nor an object holding it has
            // nothing to read: refused, as main refused it.
            body if !body.is_object() => {
                return Err(super::peer_value::refuse(
                    device_id,
                    "body",
                    &super::peer_value::kind(body),
                ))
            }
            body => {
                super::peer_value::display(device_id, body, "messages", |v| v.as_array().cloned())
                    .unwrap_or_default()
            }
        };
        let messages: Vec<SmsMessage> = raw
            .iter()
            .filter_map(|message| super::peer_value::display_entry(device_id, "messages", message))
            .collect();

        info!(
            device_id = %device_id,
            count = messages.len(),
            event = "sms_batch_received",
            "Received SMS message batch"
        );

        if let Ok(mut threads) = self.threads.write() {
            store_messages(&mut threads, device_id, messages);
        }

        Ok(None)
    }
}

/// Store a batch of received messages: one thread per (device, thread id),
/// capped per device and per thread. A thread reads oldest to newest by
/// date, a message the phone sends again (same id, and SMS or MMS alike)
/// is kept once, and a
/// full thread drops its oldest by date: the phone sends a thread in no
/// set order, so arrival order says nothing about age. Threads past the
/// per-device cap are dropped once the whole batch is stored, so a thread
/// is judged by its newest stored message, not by the first one this
/// batch brought.
fn store_messages(threads: &mut SmsThreadStore, device_id: &str, messages: Vec<SmsMessage>) {
    for msg in messages {
        trace!(
            thread_id = msg.thread_id.unwrap_or(0),
            event = "sms_received",
            "Received individual SMS message"
        );
        let key = (device_id.to_string(), msg.thread_id.unwrap_or(0));
        let thread = threads.entry(key).or_default();
        match msg.uid {
            Some(uid) => match thread.iter_mut().find(|m| m.is_same_message(uid, &msg)) {
                Some(existing) => *existing = msg,
                None => thread.push(msg),
            },
            None => thread.push(msg),
        }
        thread.sort_by_key(|m| m.date.unwrap_or(0));
        if thread.len() > MAX_SMS_MESSAGES_PER_THREAD {
            let excess = thread.len() - MAX_SMS_MESSAGES_PER_THREAD;
            thread.drain(..excess);
        }
    }
    evict_oldest_threads_over_cap(threads, device_id);
}

/// Past the per-device cap, drop the device's threads whose newest message
/// is oldest, down to the cap. Threads that just arrived are candidates
/// too, so an old conversation never pushes out a newer one. Under the cap
/// this only counts. Past it, each thread's newest date is read once and
/// one partition picks the oldest excess, not a scan per dropped thread.
fn evict_oldest_threads_over_cap(threads: &mut SmsThreadStore, device_id: &str) {
    if threads.keys().filter(|k| k.0 == device_id).count() <= MAX_SMS_THREADS_PER_DEVICE {
        return;
    }
    let mut by_newest: Vec<(i64, ThreadKey)> = threads
        .iter()
        .filter(|(k, _)| k.0 == device_id)
        .map(|(k, msgs)| {
            let newest = msgs.iter().filter_map(|m| m.date).max().unwrap_or(0);
            (newest, k.clone())
        })
        .collect();
    let excess = by_newest.len() - MAX_SMS_THREADS_PER_DEVICE;
    by_newest.select_nth_unstable_by_key(excess - 1, |(newest, _)| *newest);
    for (_, key) in by_newest.into_iter().take(excess) {
        threads.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[tokio::test]
    async fn test_sms_plugin() {
        let plugin = SmsPlugin::new();
        assert_eq!(plugin.name(), "sms");
    }

    #[tokio::test]
    async fn test_handle_sms_messages_stores_data() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "messageID": 1,
                "threadID": 100,
                "addresses": [{"address": "+1234567890"}],
                "body": "Hello",
                "date": 1700000000000i64,
                "type": 1,
                "read": 0
            }]}),
        );
        plugin
            .handle_packet("test", packet)
            .await
            .expect("Value expected to be present");

        let thread = plugin.get_thread("test", 100);
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].body.as_deref(), Some("Hello"));
    }

    #[tokio::test]
    async fn test_empty_threads() {
        let plugin = SmsPlugin::new();
        assert!(plugin.get_threads("test").is_empty());
        assert!(plugin.get_thread("test", 999).is_empty());
    }

    #[tokio::test]
    async fn test_handle_malformed_sms_packet() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": "not an array"}),
        );
        // Messages are display-only (plugins::peer_value): an unusable
        // list is replaced by the default, empty, with a warning.
        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            assert!(plugin.handle_packet("test", packet).await.is_ok());
        })
        .await;
        assert!(
            crate::utils::log_capture::has_event(&lines, "peer_value_defaulted"),
            "{lines:?}"
        );
        assert!(plugin.get_threads("test").is_empty());
    }

    #[tokio::test]
    async fn test_handle_sms_missing_fields() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{"body": "incomplete"}]}),
        );
        let result = plugin.handle_packet("test", packet).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_sms_outgoing_capabilities() {
        let plugin = SmsPlugin::new();
        assert!(plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.sms.request".to_string()));
    }

    fn sms_packet(thread_id: i64, message_id: i64) -> Packet {
        Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "messageID": message_id,
                "threadID": thread_id,
                "addresses": [{"address": "+1234567890"}],
                "body": format!("m{message_id}"),
                "date": 1700000000000i64 + message_id,
                "type": 1,
                "read": 0
            }]}),
        )
    }

    /// B5 (2026-09-02 audit): thread ids are peer-controlled and the
    /// store grew without bound for the life of a connection. Thread count
    /// per device and messages per thread are both capped, oldest out.
    #[tokio::test]
    async fn test_sms_threads_per_device_are_capped() {
        let plugin = SmsPlugin::new();
        for t in 0..(MAX_SMS_THREADS_PER_DEVICE as i64 + 25) {
            plugin
                .handle_packet("phone1", sms_packet(t, t))
                .await
                .expect("handle");
        }
        let threads = plugin.get_threads("phone1");
        assert_eq!(
            threads.len(),
            MAX_SMS_THREADS_PER_DEVICE,
            "thread count must be capped"
        );
        assert!(
            !plugin
                .get_thread("phone1", MAX_SMS_THREADS_PER_DEVICE as i64 + 24)
                .is_empty(),
            "the newest thread must survive eviction"
        );
    }

    #[tokio::test]
    async fn test_sms_messages_per_thread_are_capped() {
        let plugin = SmsPlugin::new();
        for m in 0..(MAX_SMS_MESSAGES_PER_THREAD as i64 + 25) {
            plugin
                .handle_packet("phone1", sms_packet(7, m))
                .await
                .expect("handle");
        }
        let msgs = plugin.get_thread("phone1", 7);
        assert_eq!(
            msgs.len(),
            MAX_SMS_MESSAGES_PER_THREAD,
            "messages per thread must be capped"
        );
        assert_eq!(
            msgs.last().and_then(|m| m.body.as_deref()),
            Some(format!("m{}", MAX_SMS_MESSAGES_PER_THREAD as i64 + 24).as_str()),
            "the newest message must survive eviction"
        );
    }

    #[tokio::test]
    async fn test_on_disconnected_cleans_up() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "messageID": 1,
                "threadID": 100,
                "addresses": [{"address": "+1234567890"}],
                "body": "Hello",
                "date": 1700000000000i64,
                "type": 1,
                "read": 0
            }]}),
        );
        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("Value expected to be present");
        assert!(!plugin.get_threads("phone-1").is_empty());

        plugin.on_disconnected("phone-1").await;
        assert!(plugin.get_threads("phone-1").is_empty());
    }

    #[tokio::test]
    async fn test_on_disconnected_keeps_other_devices() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "messageID": 1,
                "threadID": 100,
                "addresses": [{"address": "+1234567890"}],
                "body": "Hello",
                "date": 1700000000000i64,
                "type": 1,
                "read": 0
            }]}),
        );
        plugin
            .handle_packet("phone-1", packet.clone())
            .await
            .expect("Value expected to be present");
        plugin
            .handle_packet("phone-2", packet)
            .await
            .expect("Value expected to be present");

        plugin.on_disconnected("phone-1").await;
        assert!(plugin.get_threads("phone-1").is_empty());
        assert!(!plugin.get_threads("phone-2").is_empty());
    }

    // =====================================================================
    // TESTS FROM PROTOCOL REFERENCE (kdeconnect-android SMSHelper.kt)
    // These tests use the ACTUAL format from the Android implementation
    // =====================================================================

    #[tokio::test]
    async fn test_handle_sms_with_addresses_array_from_android() {
        // Upstream wire literal — see fixture provenance
        // tests/fixtures/upstream-wire/provenance.yaml: sms/message_batch.json
        // cited against kdeconnect-android SMSHelper.kt:911-933
        // (Message.toJSONObject() emits the {addresses, body, date, type,
        // read, thread_id, _id, event, sub_id} shape).
        let plugin = SmsPlugin::new();

        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/sms/message_batch.json"),
            )
            .expect("sms/message_batch.json"),
        )
        .expect("sms/message_batch.json parses");

        let packet = Packet::new("kdeconnect.sms.messages".to_string(), body);
        let result = plugin.handle_packet("test", packet).await;
        assert!(
            result.is_ok(),
            "SMS plugin should handle addresses array from Android"
        );

        let thread = plugin.get_thread("test", 100);
        assert_eq!(thread.len(), 1, "Should have stored the message");
        assert_eq!(thread[0].body.as_deref(), Some("Hello from Android"));
    }

    #[tokio::test]
    async fn test_handle_sms_with_read_as_int() {
        // kdeconnect-android sends "read" as int, not bool
        // See SMSHelper.kt line 921: json.put(READ, read) where read is Int
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "addresses": [{"address": "+1234567890"}],
                "body": "Test message",
                "date": 1700000000000i64,
                "type": 1,
                "read": 0,  // int from Android, not bool
                "threadID": 100,
                "uID": 1,
                "event": 0
            }]}),
        );
        let result = plugin.handle_packet("test", packet).await;
        assert!(
            result.is_ok(),
            "SMS plugin should handle read as int from Android"
        );
    }

    #[tokio::test]
    async fn test_handle_sms_multiple_addresses() {
        // Group messages can have multiple addresses in the array
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "addresses": [
                    {"address": "+1234567890"},
                    {"address": "+0987654321"}
                ],
                "body": "Group message",
                "date": 1700000000000i64,
                "type": 2,
                "read": 1,
                "threadID": 200,
                "uID": 2,
                "event": 0
            }]}),
        );
        let result = plugin.handle_packet("test", packet).await;
        assert!(
            result.is_ok(),
            "SMS plugin should handle multiple addresses"
        );

        let thread = plugin.get_thread("test", 200);
        assert_eq!(thread.len(), 1);
    }

    #[tokio::test]
    async fn test_handle_sms_with_event_flags() {
        // Android sends event flags - should not cause parse error
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "addresses": [{"address": "+1234567890"}],
                "body": "Incoming SMS",
                "date": 1700000000000i64,
                "type": 1,
                "read": 0,
                "threadID": 300,
                "uID": 3,
                "event": 1,  // EVENT_SINGLE_PART_SMS
                "subscriptionID": 1
            }]}),
        );
        let result = plugin.handle_packet("test", packet).await;
        assert!(result.is_ok(), "SMS plugin should handle event flags");
    }

    #[tokio::test]
    async fn test_handle_sms_without_optional_fields() {
        // Minimum required fields from Android's toJSONObject
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [{
                "addresses": [{"address": "+1234567890"}],
                "body": "Minimal message",
                "date": 1700000000000i64,
                "type": 1,
                "read": 0,
                "threadID": 400,
                "uID": 4,
                "event": 0
                // subscriptionID is optional in some cases
            }]}),
        );
        let result = plugin.handle_packet("test", packet).await;
        assert!(
            result.is_ok(),
            "SMS plugin should handle minimal message format"
        );
    }

    /// One message in the shape the Android app actually sends, captured
    /// from a Galaxy S21 on KDE Connect 1.37.6 (2026-12-10): the keys are
    /// the Android database column names, `_id`, `thread_id`, `sub_id`.
    fn captured_shape(id: i64, thread_id: i64, date: i64) -> serde_json::Value {
        serde_json::json!({
            "_id": id,
            "addresses": [{"address": "+15550100"}],
            "body": format!("m{id}"),
            "date": date,
            "event": 1,
            "read": 0,
            "sub_id": 1,
            "thread_id": thread_id,
            "type": 1
        })
    }

    #[tokio::test]
    async fn test_messages_from_the_phone_land_in_their_own_threads() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [
                captured_shape(4996, 20, 1_796_933_636_546),
                captured_shape(4995, 21, 1_796_933_600_000),
            ]}),
        );
        plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle");

        let first = plugin.get_thread("phone1", 20);
        assert_eq!(first.len(), 1, "thread 20 holds its own message");
        assert_eq!(first[0].thread_id, Some(20));
        assert_eq!(first[0].uid, Some(4996));
        assert_eq!(first[0].subscription_id, Some(1));
        assert_eq!(plugin.get_thread("phone1", 21).len(), 1);
        assert!(
            plugin.get_thread("phone1", 0).is_empty(),
            "nothing falls back to thread 0"
        );
    }

    #[tokio::test]
    async fn test_a_full_thread_drops_its_oldest_by_date_not_by_arrival() {
        let plugin = SmsPlugin::new();
        let newest = 1_796_933_636_546;
        // The newest message arrives first, then a full thread of older ones.
        let mut batch = vec![captured_shape(1, 20, newest)];
        for i in 0..MAX_SMS_MESSAGES_PER_THREAD as i64 {
            batch.push(captured_shape(100 + i, 20, 1_600_000_000_000 + i));
        }
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({ "messages": batch }),
        );
        plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle");

        let msgs = plugin.get_thread("phone1", 20);
        assert_eq!(msgs.len(), MAX_SMS_MESSAGES_PER_THREAD);
        assert!(
            msgs.iter().any(|m| m.date == Some(newest)),
            "the newest message must survive the cap"
        );
        assert!(
            !msgs.iter().any(|m| m.date == Some(1_600_000_000_000)),
            "the oldest message is the one dropped"
        );
        assert_eq!(
            msgs.last().and_then(|m| m.date),
            Some(newest),
            "a thread reads oldest to newest"
        );
    }

    #[tokio::test]
    async fn test_a_message_sent_again_is_kept_once() {
        let plugin = SmsPlugin::new();
        for read in 0..3 {
            let mut msg = captured_shape(4996, 20, 1_796_933_636_546);
            msg["read"] = serde_json::json!(read);
            let packet = Packet::new(
                "kdeconnect.sms.messages".to_string(),
                serde_json::json!({"messages": [msg]}),
            );
            plugin
                .handle_packet("phone1", packet)
                .await
                .expect("handle");
        }
        let thread = plugin.get_thread("phone1", 20);
        assert_eq!(thread.len(), 1);
        assert_eq!(
            thread[0].read,
            Some(2),
            "the latest copy replaces the earlier one"
        );
    }

    #[tokio::test]
    async fn test_an_sms_and_an_mms_sharing_an_id_are_both_kept() {
        // Android numbers SMS and MMS rows in separate tables, so one
        // conversation can hold an SMS and an MMS with the same `_id`. The
        // app sends an MMS with an `attachments` list (empty or not) and an
        // SMS without one (SMSHelper.kt parseSMS / parseMMS).
        let plugin = SmsPlugin::new();
        let sms = captured_shape(5, 20, 1_796_933_600_000);
        let mut mms = captured_shape(5, 20, 1_796_933_636_000);
        mms["attachments"] = serde_json::json!([]);
        for _ in 0..2 {
            let packet = Packet::new(
                "kdeconnect.sms.messages".to_string(),
                serde_json::json!({"messages": [sms.clone(), mms.clone()]}),
            );
            plugin
                .handle_packet("phone1", packet)
                .await
                .expect("handle");
        }
        assert_eq!(
            plugin.get_thread("phone1", 20).len(),
            2,
            "the SMS and the MMS are different messages, each kept once"
        );
    }

    #[tokio::test]
    async fn test_the_api_still_names_the_ids_as_before() {
        let plugin = SmsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [captured_shape(4996, 20, 1_796_933_636_546)]}),
        );
        plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle");
        let out = serde_json::to_value(&plugin.get_thread("phone1", 20)[0]).expect("serialize");
        assert_eq!(out["threadID"], 20);
        assert_eq!(out["uID"], 4996);
        assert_eq!(out["subscriptionID"], 1);
        assert!(out.get("thread_id").is_none() && out.get("_id").is_none());
    }

    #[tokio::test]
    async fn test_the_newest_conversations_are_kept_whatever_order_they_arrive() {
        // The phone lists its conversations newest first. Once the cap is
        // full, a conversation older than every stored one must not push
        // out a newer one.
        let plugin = SmsPlugin::new();
        let total = MAX_SMS_THREADS_PER_DEVICE as i64 + 1;
        let newest = 1_796_933_636_546i64;
        for rank in 0..total {
            let packet = Packet::new(
                "kdeconnect.sms.messages".to_string(),
                serde_json::json!({"messages": [captured_shape(rank, rank, newest - rank * 1000)]}),
            );
            plugin
                .handle_packet("phone1", packet)
                .await
                .expect("handle");
        }
        assert_eq!(
            plugin.get_threads("phone1").len(),
            MAX_SMS_THREADS_PER_DEVICE
        );
        assert!(
            !plugin.get_thread("phone1", total - 2).is_empty(),
            "the 200th newest conversation stays"
        );
        assert!(
            plugin.get_thread("phone1", total - 1).is_empty(),
            "the oldest conversation is the one left out"
        );
    }

    #[tokio::test]
    async fn test_a_new_conversation_keeps_its_older_texts_from_the_same_batch() {
        // At the cap, a batch brings a new conversation whose first text is
        // older than every stored one and whose second is the newest of
        // all. The conversation stays, with both texts.
        let plugin = SmsPlugin::new();
        let base = 1_796_900_000_000i64;
        for t in 0..MAX_SMS_THREADS_PER_DEVICE as i64 {
            let packet = Packet::new(
                "kdeconnect.sms.messages".to_string(),
                serde_json::json!({"messages": [captured_shape(t, t, base + t * 1000)]}),
            );
            plugin
                .handle_packet("phone1", packet)
                .await
                .expect("handle");
        }
        let new_thread = 9_999i64;
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({"messages": [
                captured_shape(50_000, new_thread, base - 1_000_000),
                captured_shape(50_001, new_thread, base + 10_000_000),
            ]}),
        );
        plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle");
        assert_eq!(
            plugin.get_threads("phone1").len(),
            MAX_SMS_THREADS_PER_DEVICE
        );
        assert_eq!(
            plugin.get_thread("phone1", new_thread).len(),
            2,
            "both texts of the new conversation are kept"
        );
        assert!(
            plugin.get_thread("phone1", 0).is_empty(),
            "the stored conversation with the oldest newest text is the one dropped"
        );
    }

    #[tokio::test]
    async fn test_one_batch_of_more_conversations_than_the_cap_keeps_the_newest() {
        // The phone can send its whole conversation list in one packet.
        let plugin = SmsPlugin::new();
        let total = MAX_SMS_THREADS_PER_DEVICE as i64 + 25;
        let newest = 1_796_933_636_546i64;
        let messages: Vec<_> = (0..total)
            .map(|rank| captured_shape(rank, rank, newest - rank * 1000))
            .collect();
        let packet = Packet::new(
            "kdeconnect.sms.messages".to_string(),
            serde_json::json!({ "messages": messages }),
        );
        plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle");
        assert_eq!(
            plugin.get_threads("phone1").len(),
            MAX_SMS_THREADS_PER_DEVICE
        );
        assert!(!plugin
            .get_thread("phone1", MAX_SMS_THREADS_PER_DEVICE as i64 - 1)
            .is_empty());
        assert!(plugin
            .get_thread("phone1", MAX_SMS_THREADS_PER_DEVICE as i64)
            .is_empty());
    }
}
