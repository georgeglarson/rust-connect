//! SMS plugin
//!
//! Single Responsibility: Handle kdeconnect.sms packets.

pub(crate) mod attachments;
mod deleted;
#[cfg(test)]
mod deleted_tests;
#[cfg(test)]
mod kept_tests;
pub(crate) mod sending;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock as StdRwLock};
use std::time::Duration;

use tokio::time::Instant;
use tracing::{info, trace, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;
use crate::utils::kept_files::KeptFiles;

use super::plugin::Plugin;

/// What comes later is not the answer to a request for a conversation, but
/// new messages.
const ANSWERS_WITHIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct SmsAddress {
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(
    Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, Default, utoipa::ToSchema,
)]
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
    /// What names this message in its thread. Android
    /// numbers SMS and MMS rows in separate tables, so an id names a
    /// message only together with which of the two it is; the app sends
    /// an MMS with an `attachments` list and an SMS without one.
    fn identity(&self) -> Option<(i64, bool)> {
        Some((self.uid?, self.attachments.is_some()))
    }

    /// Android's MESSAGE_TYPE_INBOX.
    pub(crate) fn is_received(&self) -> bool {
        self.message_type == Some(1)
    }
}

type ThreadKey = (String, i64);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct SmsThread {
    pub thread_id: i64,
    /// Date of the conversation's newest message (ms since the epoch).
    pub date: Option<i64>,
    pub read_count: usize,
    pub addresses: Vec<SmsAddress>,
    pub name: Option<String>,
    pub snippet: Option<String>,
    /// Whether the newest message came in and has not been read on the phone.
    pub unread: bool,
    /// The SIM the conversation uses, as the phone numbers them.
    pub subscription_id: Option<i32>,
}

type SmsThreadStore = HashMap<ThreadKey, Vec<SmsMessage>>;

/// Ask the phone for `MESSAGES_PER_REQUEST` messages of a conversation: the
/// newest, or the newest of those up to `until` (ms since the epoch, itself
/// included). Answered with one `kdeconnect.sms.messages` packet
/// (kdeconnect-android SMSPlugin.kt `handleRequestSingleConversation`).
fn conversation_request_packet(thread_id: i64, until: Option<i64>) -> Packet {
    let mut body = serde_json::json!({
        "threadID": thread_id,
        "numberToRequest": MESSAGES_PER_REQUEST,
    });
    if let Some(until) = until {
        body["rangeStartTimestamp"] = until.into();
    }
    Packet::new("kdeconnect.sms.request_conversation".to_string(), body)
}

/// kdeconnect-kde's `SmsHelper::canonicalizePhoneNumber`
/// (smsapp/smshelper.cpp, at 39ddfd1a): drop spaces, dashes, brackets and
/// `+`, then leading zeros; a number that is all zeros stays as it was.
fn canonical_number(number: &str) -> String {
    let stripped: String = number
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '+'))
        .collect();
    let trimmed = stripped.trim_start_matches('0');
    if trimmed.is_empty() {
        number.to_string()
    } else {
        trimmed.to_string()
    }
}

/// kdeconnect-kde's `SmsHelper::isShortCode`: six digits or fewer
/// anywhere; in Australia (numbers starting 41) eight digits starting 19;
/// in the Czech Republic (420) nine digits or fewer. The country is read
/// from the longer of the two numbers, as upstream does.
fn is_short_code(number: &str, country_of: &str) -> bool {
    let len = number.chars().count();
    len <= 6
        || (country_of.starts_with("41") && len == 8 && number.starts_with("19"))
        || (country_of.starts_with("420") && len <= 9)
}

/// Whether a text's address and a contact's number name the same phone,
/// by kdeconnect-kde's rule (`SmsHelper::isPhoneNumberMatchCanonicalized`):
/// after canonicalizing, the longer must end with the shorter, and a short
/// code never matches a full number. So a contact saved as "7245550123"
/// matches a text from "+17245550123", and "07700 900123" matches
/// "+447700900123". The rule cannot tell a national number from the same
/// digits abroad: "7245550123" also matches "+447245550123", as upstream.
fn numbers_match(a: &str, b: &str) -> bool {
    let (a, b) = (canonical_number(a), canonical_number(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (longer, shorter) = if a.len() >= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    if is_short_code(shorter, longer) != is_short_code(longer, longer) {
        return false;
    }
    longer.ends_with(shorter.as_str())
}

/// A conversation's name from the phone's contacts: each member's contact
/// name, or their address when no contact matches, joined with ", ".
/// None when no member is a contact, so the caller shows the address.
pub fn thread_display_name(
    addresses: &[SmsAddress],
    contacts: &[crate::plugins::contacts::Contact],
) -> Option<String> {
    let mut any_named = false;
    let parts: Vec<String> = addresses
        .iter()
        .filter_map(|a| a.address.as_deref())
        .map(|address| {
            let found = contacts.iter().find_map(|c| {
                let hit = if address.contains('@') {
                    c.emails.iter().any(|e| e.eq_ignore_ascii_case(address))
                } else {
                    c.phone_numbers.iter().any(|n| numbers_match(n, address))
                };
                if hit {
                    c.name.clone()
                } else {
                    None
                }
            });
            match found {
                Some(name) => {
                    any_named = true;
                    name
                }
                None => address.to_string(),
            }
        })
        .collect();
    any_named.then(|| parts.join(", "))
}

/// Caps on peer-fed SMS state (2026-09-02 audit, B5): thread ids are
/// peer-controlled, so the thread count per device and the messages per
/// device are bounded, oldest out. One conversation may use most of the
/// budget: somebody who asks for older messages gets to see them.
/// Sized from a real phone (#197): a Galaxy S21 sent 564 conversations,
/// and the first cap of 200 dropped most of them. Opening a conversation
/// fetches up to `MESSAGES_PER_REQUEST`; the per-device budget
/// holds about 40 such histories next to the whole list.
pub const MAX_SMS_THREADS_PER_DEVICE: usize = 2_000;
pub const MESSAGES_PER_REQUEST: usize = 500;
pub const MAX_SMS_MESSAGES_PER_DEVICE: usize = 20_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SmsMessagePayload {
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub messages: Vec<SmsMessage>,
}

pub struct SmsPlugin {
    threads: Arc<StdRwLock<SmsThreadStore>>,
    events: Option<Arc<crate::plugins::events::PluginEventBroadcaster>>,
    /// The conversations as files, one each. None in most tests.
    kept: Option<KeptFiles>,
    /// Conversations whose messages were asked for and have not come yet,
    /// and when that was.
    asked: Mutex<HashMap<ThreadKey, Instant>>,
    /// Who waits for messages of which conversation.
    awaited: Mutex<Vec<(ThreadKey, tokio::sync::oneshot::Sender<()>)>>,
    attachments: attachments::Attachments,
    /// See `deleted`.
    listing: deleted::Listing,
    list_takes: Duration,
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
            events: None,
            kept: None,
            asked: Mutex::default(),
            awaited: Mutex::default(),
            attachments: attachments::Attachments::default(),
            listing: deleted::Listing::default(),
            list_takes: deleted::LIST_TAKES,
        }
    }

    /// Keep the conversations below `folder`, and start with those that the
    /// last run left there.
    pub fn with_folder(mut self, folder: std::path::PathBuf) -> Self {
        let kept = KeptFiles::new(folder.clone());
        let mut threads = SmsThreadStore::new();
        for (device_id, name, content) in kept.load() {
            let Ok(thread_id) = name.parse::<i64>() else {
                continue;
            };
            match serde_json::from_slice(&content) {
                Ok(messages) => {
                    threads.insert((device_id, thread_id), messages);
                }
                // The phone sends it again.
                Err(e) => warn!(
                    device_id = %device_id,
                    thread_id,
                    error = %e,
                    event = "sms_kept_unreadable",
                    "Could not read a conversation from the last run"
                ),
            }
        }
        self.threads = Arc::new(StdRwLock::new(threads));
        self.kept = Some(kept);
        self.attachments = self.attachments.with_folder(folder);
        self
    }

    pub fn with_connection_manager(
        mut self,
        connections: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        self.attachments = self.attachments.with_connection_manager(connections);
        self
    }

    /// The plugin as the daemon runs it: each stored batch is announced
    /// as `SmsThreadsUpdate`, which the web page listens for.
    pub fn with_events(events: Arc<crate::plugins::events::PluginEventBroadcaster>) -> Self {
        Self {
            events: Some(events),
            ..Self::new()
        }
    }

    /// The device's conversations, newest message first (ties by thread
    /// id, so the order is stable between calls).
    pub fn get_threads(&self, device_id: &str) -> Vec<SmsThread> {
        let threads = self.threads.read().unwrap_or_else(|e| e.into_inner());
        let mut list = threads
            .iter()
            .filter(|((did, _), _)| did == device_id)
            .map(|((_, thread_id), msgs)| {
                let read_count = msgs.len();
                // Who is in it now: people join and leave a group.
                let addresses = msgs
                    .iter()
                    .rfind(|m| !m.addresses.is_empty())
                    .map(|m| m.addresses.clone())
                    .unwrap_or_default();
                let snippet = msgs.last().and_then(|m| m.body.clone());
                let unread = msgs
                    .last()
                    .is_some_and(|m| m.is_received() && m.read == Some(0));
                SmsThread {
                    unread,
                    subscription_id: sim_of(msgs),
                    thread_id: *thread_id,
                    read_count,
                    addresses,
                    name: None,
                    date: msgs.last().and_then(|m| m.date),
                    snippet,
                }
            })
            .collect::<Vec<_>>();
        list.sort_by(|a, b| b.date.cmp(&a.date).then(b.thread_id.cmp(&a.thread_id)));
        list
    }

    /// The newest message of each of the device's conversations, and how many
    /// messages of it are here.
    pub(crate) fn newest(&self, device_id: &str) -> Vec<(SmsMessage, usize)> {
        let threads = self.threads.read().unwrap_or_else(PoisonError::into_inner);
        let of_device = threads.iter().filter(|((of, _), _)| of == device_id);
        let newest = of_device.filter_map(|(_, all)| Some((all.last()?.clone(), all.len())));
        let mut newest: Vec<_> = newest.collect();
        newest.sort_by_key(|(message, _)| message.thread_id);
        newest
    }

    pub fn get_thread(&self, device_id: &str, thread_id: i64) -> Vec<SmsMessage> {
        let threads = self.threads.read().unwrap_or_else(|e| e.into_inner());
        threads
            .get(&(device_id.to_string(), thread_id))
            .cloned()
            .unwrap_or_default()
    }

    /// The request for a conversation's newest messages, or for those up to
    /// `until`.
    pub fn request_thread(&self, device_id: &str, thread_id: i64, until: Option<i64>) -> Packet {
        let key = (device_id.to_string(), thread_id);
        self.lock_asked().insert(key, Instant::now());
        conversation_request_packet(thread_id, until)
    }

    /// Returns once the phone sent messages of this conversation. Call it
    /// before they are asked for.
    pub(crate) fn arrival(
        &self,
        device_id: &str,
        thread_id: i64,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let (told, arrived) = tokio::sync::oneshot::channel();
        let mut awaited = self.awaited.lock().unwrap_or_else(|e| e.into_inner());
        // Those who stopped waiting.
        awaited.retain(|(_, told)| !told.is_closed());
        awaited.push(((device_id.to_string(), thread_id), told));
        async move {
            let _ = arrived.await;
        }
    }

    fn lock_asked(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadKey, Instant>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop a conversation here; the phone keeps it. Whether there was one.
    pub fn forget_thread(&self, device_id: &str, thread_id: i64) -> bool {
        let mut threads = self.threads.write().unwrap_or_else(PoisonError::into_inner);
        let thread = threads.remove(&(device_id.to_string(), thread_id));
        let was_there = thread.is_some();
        self.attachments
            .forget(device_id, files_of(thread.iter().flatten()));
        // Under the lock, so that a message that arrives now is written
        // after this and not removed by it.
        if let Some(kept) = self.kept.as_ref().filter(|_| was_there) {
            kept.set(device_id, &thread_id.to_string(), None);
        }
        drop(threads);
        if was_there {
            self.announce(device_id);
        }
        was_there
    }

    fn announce(&self, device_id: &str) {
        if let Some(events) = &self.events {
            events.broadcast(crate::plugins::events::PluginEvent::SmsThreadsUpdate {
                device_id: device_id.to_string(),
            });
        }
    }

    fn keep(&self, threads: &SmsThreadStore, changed: HashSet<ThreadKey>) {
        let Some(kept) = &self.kept else {
            return;
        };
        for key in changed {
            let content = threads.get(&key).map(|messages| {
                // Plain values: there is nothing in them that fails.
                serde_json::to_vec(messages).unwrap_or_default()
            });
            kept.set(&key.0, &key.1.to_string(), content);
        }
    }

    /// A file of a message, fetched from the phone unless it is here.
    pub async fn attachment(
        &self,
        device_id: &str,
        part_id: i64,
    ) -> Result<attachments::Attachment> {
        let find = || {
            let threads = self.threads.read().unwrap_or_else(PoisonError::into_inner);
            let of_device = threads.iter().filter(|((of, _), _)| of == device_id);
            let mut files = files_of(of_device.flat_map(|(_, messages)| messages));
            let wanted = files.find(|file| file.is_part(part_id));
            wanted.ok_or_else(|| {
                crate::utils::errors::Error::not_found("attachment", Some(part_id.to_string()))
            })
        };
        let wanted = find()?;
        let file = self.attachments.get(device_id, wanted.clone()).await;
        // Its message was forgotten while the file came.
        find().inspect_err(|_| {
            let gone = std::iter::once(wanted);
            self.attachments.forget(device_id, gone);
        })?;
        file
    }
}

fn files_of<'a, I: Iterator<Item = &'a SmsMessage>>(
    messages: I,
) -> impl Iterator<Item = attachments::Wanted> + use<'a, I> {
    messages
        .filter_map(|message| message.attachments.as_ref())
        .flatten()
        .filter_map(attachments::Wanted::from_message)
}

/// The SIM the newest message that names one went over.
fn sim_of(messages: &[SmsMessage]) -> Option<i32> {
    let mut sims = messages.iter().rev().filter_map(|m| m.subscription_id);
    // Android says -1 for a message it has no SIM of.
    sims.find(|sim| *sim >= 0)
}

#[async_trait::async_trait]
impl Plugin for SmsPlugin {
    fn name(&self) -> &str {
        "sms"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.sms.messages".to_string(),
            attachments::FILE_PACKET.to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.sms.request".to_string(),
            "kdeconnect.sms.request_conversations".to_string(),
            "kdeconnect.sms.request_conversation".to_string(),
            attachments::REQUEST_PACKET.to_string(),
        ]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        self.expect_list(device_id);
        vec![Packet::new(
            "kdeconnect.sms.request_conversations".to_string(),
            serde_json::json!({}),
        )]
    }

    /// The conversations stay, to be read while the phone is away.
    async fn on_disconnected(&self, device_id: &str) {
        self.lock_asked().retain(|(of, _), _| of != device_id);
        self.attachments.call_off(device_id);
        self.list_over(device_id);
    }

    async fn forget(&self, device_id: &str) {
        self.list_over(device_id);
        let mut threads = self.threads.write().unwrap_or_else(PoisonError::into_inner);
        let before = threads.len();
        threads.retain(|(of, _), _| of != device_id);
        let had_some = threads.len() < before;
        if let Some(kept) = &self.kept {
            kept.forget(device_id);
        }
        drop(threads);
        if had_some {
            self.announce(device_id);
        }
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type == attachments::FILE_PACKET {
            self.attachments.arrives(device_id, packet);
            return Ok(None);
        }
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

        self.heard_of(device_id, &messages);
        let answer = packet.body.get("messages").and_then(|all| all.as_array());
        if answer.is_some_and(Vec::is_empty) {
            self.nothing_there(device_id);
        }
        let threads = messages.iter().map(|m| m.thread_id.unwrap_or(0));
        let arrived: HashSet<i64> = threads.collect();
        let stored_any = !messages.is_empty()
            && match self.threads.write() {
                Ok(mut threads) => {
                    let mut changed =
                        self.drop_what_the_phone_deleted(&mut threads, device_id, &messages);
                    changed.extend(store_messages(&mut threads, device_id, messages));
                    self.keep(&threads, changed);
                    true
                }
                Err(_) => false,
            };
        if stored_any {
            self.announce(device_id);
            let mut awaited = self.awaited.lock().unwrap_or_else(|e| e.into_inner());
            let came =
                |(device, thread): &ThreadKey| device == device_id && arrived.contains(thread);
            for (_, told) in awaited.extract_if(.., |(key, _)| came(key)) {
                let _ = told.send(());
            }
        }

        Ok(None)
    }
}

impl SmsPlugin {
    /// The phone does not say what it deletes. But the answer to a request
    /// for a conversation has every message between its oldest and its
    /// newest, so one that is here and not there is gone.
    fn drop_what_the_phone_deleted(
        &self,
        threads: &mut SmsThreadStore,
        device_id: &str,
        messages: &[SmsMessage],
    ) -> HashSet<ThreadKey> {
        let thread_id = messages[0].thread_id.unwrap_or(0);
        let key = (device_id.to_string(), thread_id);
        let is_one_thread = messages
            .iter()
            .all(|m| m.thread_id == messages[0].thread_id);
        // One message is between nothing. It may come with the list of
        // conversations, before the answer.
        if messages.len() < 2 || !is_one_thread {
            return HashSet::new();
        }
        let asked = self.lock_asked().remove(&key);
        if asked.is_none_or(|asked| asked.elapsed() > ANSWERS_WITHIN) {
            return HashSet::new();
        }
        let dates = || messages.iter().filter_map(|m| m.date);
        let (Some(oldest), Some(newest)) = (dates().min(), dates().max()) else {
            return HashSet::new();
        };
        let Some(thread) = threads.get_mut(&key) else {
            return HashSet::new();
        };
        let there: HashSet<_> = messages.iter().filter_map(SmsMessage::identity).collect();
        let mut gone = Vec::new();
        thread.retain(|kept| {
            let is_between = kept.date.is_some_and(|date| oldest < date && date < newest);
            let stays = !is_between || kept.identity().is_some_and(|id| there.contains(&id));
            if !stays {
                gone.push(kept.clone());
            }
            stays
        });
        self.attachments.forget(device_id, files_of(gone.iter()));
        (!gone.is_empty()).then_some(key).into_iter().collect()
    }
}

/// Store a batch of received messages: one thread per (device, thread id),
/// capped per device. A thread reads oldest to newest by
/// date, a message the phone sends again (same id, and SMS or MMS alike)
/// is kept once. The phone sends a thread in no
/// set order, so arrival order says nothing about age. Threads past the
/// per-device cap are dropped once the whole batch is stored, so a thread
/// is judged by its newest stored message, not by the first one this
/// batch brought. Returns the threads that are not as they were.
fn store_messages(
    threads: &mut SmsThreadStore,
    device_id: &str,
    messages: Vec<SmsMessage>,
) -> HashSet<ThreadKey> {
    let mut changed = HashSet::new();
    let mut touched: HashSet<i64> = HashSet::new();
    // Where each message is, so that a long batch does not look through a
    // long thread for every message. Nothing moves until the end.
    let mut known: HashMap<i64, HashMap<(i64, bool), usize>> = HashMap::new();
    for msg in messages {
        touched.insert(msg.thread_id.unwrap_or(0));
        trace!(
            thread_id = msg.thread_id.unwrap_or(0),
            event = "sms_received",
            "Received individual SMS message"
        );
        let key = (device_id.to_string(), msg.thread_id.unwrap_or(0));
        let thread = threads.entry(key.clone()).or_default();
        let known = known.entry(key.1).or_insert_with(|| {
            let ids = thread.iter().enumerate();
            ids.filter_map(|(i, m)| Some((m.identity()?, i))).collect()
        });
        match msg.identity().and_then(|id| known.get(&id).copied()) {
            Some(at) if thread[at] == msg => continue,
            Some(at) => thread[at] = msg,
            None => {
                known.extend(msg.identity().map(|id| (id, thread.len())));
                thread.push(msg);
            }
        }
        changed.insert(key);
    }
    for key in &changed {
        if let Some(thread) = threads.get_mut(key) {
            thread.sort_by_key(|m| m.date.unwrap_or(0));
        }
    }
    changed.extend(evict_oldest_threads_over_cap(threads, device_id));
    changed.extend(trim_history_over_budget(threads, device_id, &touched));
    changed
}

/// Past the per-device message budget, cut the history of the
/// conversations whose newest message is oldest, each down to that newest
/// message, until the device is within budget. Every conversation stays in
/// the list; the ones this batch just filled (`spared`) are cut last, so a
/// history the user just opened is not thrown away on arrival.
fn trim_history_over_budget(
    threads: &mut SmsThreadStore,
    device_id: &str,
    spared: &HashSet<i64>,
) -> Vec<ThreadKey> {
    let mut trimmed = Vec::new();
    let mut total: usize = threads
        .iter()
        .filter(|(k, _)| k.0 == device_id)
        .map(|(_, m)| m.len())
        .sum();
    if total <= MAX_SMS_MESSAGES_PER_DEVICE {
        return trimmed;
    }
    let mut order: Vec<(bool, i64, ThreadKey)> = threads
        .iter()
        .filter(|(k, m)| k.0 == device_id && m.len() > 1)
        .map(|(k, m)| {
            let newest = m.last().and_then(|x| x.date).unwrap_or(0);
            (spared.contains(&k.1), newest, k.clone())
        })
        .collect();
    order.sort();
    for (_, _, key) in order {
        if total <= MAX_SMS_MESSAGES_PER_DEVICE {
            break;
        }
        if let Some(msgs) = threads.get_mut(&key) {
            let cut = (msgs.len() - 1).min(total - MAX_SMS_MESSAGES_PER_DEVICE);
            msgs.drain(..cut);
            total -= cut;
            trimmed.push(key);
        }
    }
    trimmed
}

/// Past the per-device cap, drop the device's threads whose newest message
/// is oldest, down to the cap. Threads that just arrived are candidates
/// too, so an old conversation never pushes out a newer one. Under the cap
/// this only counts. Past it, each thread's newest date is read once and
/// one partition picks the oldest excess, not a scan per dropped thread.
fn evict_oldest_threads_over_cap(threads: &mut SmsThreadStore, device_id: &str) -> Vec<ThreadKey> {
    if threads.keys().filter(|k| k.0 == device_id).count() <= MAX_SMS_THREADS_PER_DEVICE {
        return Vec::new();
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
    let evicted = by_newest.into_iter().take(excess);
    evicted
        .map(|(_, key)| {
            threads.remove(&key);
            key
        })
        .collect()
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
    async fn test_what_was_there_stays_until_the_device_is_forgotten() {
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
        plugin.on_disconnected("phone-1").await;
        assert!(!plugin.get_threads("phone-1").is_empty());

        plugin.forget("phone-1").await;
        assert!(plugin.get_threads("phone-1").is_empty());
    }

    #[tokio::test]
    async fn test_forgetting_a_device_keeps_the_others() {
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

        plugin.forget("phone-1").await;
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
        for i in 0..MAX_SMS_MESSAGES_PER_DEVICE as i64 {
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
        assert_eq!(msgs.len(), MAX_SMS_MESSAGES_PER_DEVICE);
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

    // =====================================================================
    // Real phone: the conversation list a Galaxy S21 (KDE Connect Android
    // 1.37.6) sent on connect, 2026-12-11, scrubbed (numbers, text and
    // thumbnails replaced; ids, dates, types and shapes kept). Issue #197.
    // =====================================================================

    fn s21_conversation_list() -> Vec<Packet> {
        let raw = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/upstream-wire/sms/s21_conversation_list.json"),
        )
        .expect("sms/s21_conversation_list.json");
        let packets: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("parses");
        packets
            .into_iter()
            .map(|p| Packet::new(p["type"].as_str().unwrap().to_string(), p["body"].clone()))
            .collect()
    }

    async fn load_s21(plugin: &SmsPlugin) -> usize {
        let packets = s21_conversation_list();
        let n = packets.len();
        for packet in packets {
            plugin.handle_packet("s21", packet).await.expect("handle");
        }
        n
    }

    /// The S21 holds 564 conversations; the old cap of 200 silently
    /// dropped 364 of them from the list.
    #[tokio::test]
    async fn test_real_s21_conversation_list_keeps_every_conversation() {
        let plugin = SmsPlugin::new();
        let sent = load_s21(&plugin).await;
        assert_eq!(sent, 564);
        assert_eq!(plugin.get_threads("s21").len(), 564);
    }

    /// The list reads like the phone's: the conversation with the newest
    /// message first.
    #[tokio::test]
    async fn test_real_s21_threads_are_listed_newest_first() {
        let plugin = SmsPlugin::new();
        load_s21(&plugin).await;
        let threads = plugin.get_threads("s21");
        let dates: Vec<i64> = threads.iter().map(|t| t.date.unwrap_or(0)).collect();
        let mut sorted = dates.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(dates, sorted, "threads must be newest first");
        assert!(dates[0] > dates[dates.len() - 1]);
    }

    /// Opening a conversation asks the phone for its history: the packet
    /// kdeconnect-android answers with the thread's messages
    /// (SMSPlugin.kt handleRequestSingleConversation: `threadID`, and
    /// `numberToRequest` for the newest N).
    #[test]
    fn test_conversation_history_request_packet() {
        let packet = conversation_request_packet(928, None);
        assert_eq!(packet.packet_type, "kdeconnect.sms.request_conversation");
        assert_eq!(
            packet.body,
            serde_json::json!({"threadID": 928, "numberToRequest": MESSAGES_PER_REQUEST})
        );
        let older = conversation_request_packet(928, Some(1_700_000_000_000));
        assert_eq!(older.body["rangeStartTimestamp"], 1_700_000_000_000_i64);
        assert!(SmsPlugin::new()
            .outgoing_capabilities()
            .contains(&"kdeconnect.sms.request_conversation".to_string()));
    }

    /// A history reply is one packet holding the whole thread; all of it
    /// is kept, newest last.
    #[tokio::test]
    async fn test_a_history_reply_fills_the_thread() {
        let plugin = SmsPlugin::new();
        load_s21(&plugin).await;
        let first = plugin.get_threads("s21")[0].clone();
        let messages: Vec<serde_json::Value> = (0..40i64)
            .map(|i| {
                serde_json::json!({
                    "_id": 900_000 + i, "thread_id": first.thread_id,
                    "addresses": [{"address": "+15550000001"}],
                    "body": format!("history {i}"), "date": 1_700_000_000_000i64 + i,
                    "type": 1 + (i % 2), "read": 1, "event": 1, "sub_id": 1
                })
            })
            .collect();
        plugin
            .handle_packet(
                "s21",
                Packet::new(
                    "kdeconnect.sms.messages".to_string(),
                    serde_json::json!({"version": 2, "messages": messages}),
                ),
            )
            .await
            .expect("handle");
        let thread = plugin.get_thread("s21", first.thread_id);
        assert_eq!(thread.len(), 41);
        assert_eq!(
            thread.last().and_then(|m| m.date),
            first.date,
            "the newest message stays last"
        );
        let listed = plugin.get_threads("s21");
        let again = listed
            .iter()
            .find(|t| t.thread_id == first.thread_id)
            .unwrap();
        assert_eq!(
            again.date, first.date,
            "a thread is dated by its newest message"
        );
        assert_eq!(
            listed[0].thread_id, first.thread_id,
            "older history does not move it down"
        );
    }

    /// The web page refreshes SMS on `SmsThreadsUpdate`; the plugin must
    /// send it when a batch lands (before this, nothing did).
    #[tokio::test]
    async fn test_a_stored_batch_tells_listeners() {
        let events = Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
            16, "plugin",
        ));
        let mut rx = events.subscribe();
        let plugin = SmsPlugin::with_events(events);
        let packet = s21_conversation_list().remove(0);
        plugin.handle_packet("s21", packet).await.expect("handle");
        match rx.try_recv().expect("an event") {
            crate::plugins::events::PluginEvent::SmsThreadsUpdate { device_id } => {
                assert_eq!(device_id, "s21")
            }
            other => panic!("wrong event {other:?}"),
        }
    }

    /// Number matching is kdeconnect-kde's (smsapp/smshelper.cpp
    /// isPhoneNumberMatch, at 39ddfd1a); these are its own test cases
    /// (tests/smshelpertest.cpp), each with upstream's expected answer.
    #[test]
    fn test_number_matching_follows_kdeconnect_kde() {
        let cases: &[(&str, &str, bool)] = &[
            ("+1 (222) 333-4444", "+1 (222) 333-4444", true), // testSimplePhoneMatch
            ("12223334444", "+1 (222) 333-4444", true),       // testMessyPhoneMatch
            ("(222) 333-4444", "+1 (222) 333-4444", true),    // testMissingCountryCode
            ("+1 (222) 333-4444", "001 (222) 333-4444", true), // testLeadingZeros
            ("333-4444", "+1 (222) 333-4444", true),          // testLongDistancePhoneNumber
            ("44455", "222-334-4455", false),                 // testShortCodePhoneNumberNonMatch
            ("44455", "44455", true),                         // testShortCodeMatch
            ("44455", "66677", false),                        // testShortCodeNonMatch
            ("19333444", "+41 02 1233 3444", false), // testAustralianShortCodeNumberNonMatch
            ("12333444", "12333444", true),          // testAustralianShortCodeMatch
            ("12333444", "12555666", false),         // testAustralianShortCodeNonMatch
            ("9090930", "+420 809 090 930", false),  // testCzechRepublicShortCodeNumberNonMatch
            ("9090930", "9090930", true),            // testCzechRepublicShortCodeMatch
            ("9090930", "9080990", false),           // testCzechRepublicShortCodeNonMatch
            ("+1 (222) 333-4444", "+1 (333) 222-4444", false), // testDifferentPhoneNumbers1
            ("+1 (222) 333-4444", "122-2333", false), // testDifferentPhoneNumbers2
            ("", "44455", false),                    // testEmptyInput
            ("", "+1 (222) 333-4444", false),        // testEmptyInput
            // National-format contacts abroad (review round 2 on #197).
            ("07700 900123", "+447700900123", true),
            ("9876543210", "+919876543210", true),
            // Upstream's Australian rule where it decides the answer: an
            // eight-digit 19 number is a short code against an Australian
            // (41) number even when the digits are a suffix.
            ("19333444", "+41 02 1933 3444", false),
            ("19333444", "+1 (222) 1933-3444", true),
            // The suffix rule cannot tell a national number from the same
            // digits abroad; upstream answers yes, and so does this.
            ("7245550123", "+447245550123", true),
            // Lengths are characters, as QString::length() counts them.
            // "44455é" is six characters (a short code) but seven bytes.
            ("44455é", "144455é", false),
        ];
        // testAllZeros: an all-zero number is kept whole, not emptied.
        assert_eq!(canonical_number("00000"), "00000");
        assert!(numbers_match("00000", "00000"));
        for (a, b, want) in cases {
            assert_eq!(numbers_match(a, b), *want, "{a:?} vs {b:?}");
            assert_eq!(numbers_match(b, a), *want, "{b:?} vs {a:?}");
        }
    }

    /// A batch that stores nothing tells nobody (review finding on #197:
    /// an empty batch made the page re-read every page of the list).
    #[tokio::test]
    async fn test_an_empty_batch_tells_nobody() {
        let events = Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
            16, "plugin",
        ));
        let mut rx = events.subscribe();
        let plugin = SmsPlugin::with_events(events);
        plugin
            .handle_packet(
                "s21",
                Packet::new(
                    "kdeconnect.sms.messages".to_string(),
                    serde_json::json!({"version": 2, "messages": []}),
                ),
            )
            .await
            .expect("handle");
        assert!(
            matches!(
                rx.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ),
            "an empty batch sent an update"
        );
    }

    /// If the store's lock is poisoned nothing is stored, so nothing is
    /// announced.
    #[tokio::test]
    async fn test_a_batch_that_could_not_be_stored_tells_nobody() {
        let events = Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
            16, "plugin",
        ));
        let mut rx = events.subscribe();
        let plugin = SmsPlugin::with_events(events);
        let threads = plugin.threads.clone();
        let _ = std::thread::spawn(move || {
            let _guard = threads.write().unwrap();
            panic!("poison the store");
        })
        .join();
        assert!(plugin.threads.is_poisoned());
        let packet = s21_conversation_list().remove(0);
        plugin.handle_packet("s21", packet).await.expect("handle");
        assert!(
            matches!(
                rx.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ),
            "announced a batch that was not stored"
        );
        assert!(
            plugin.get_threads("s21").is_empty(),
            "stored into a poisoned store"
        );
    }

    /// Past the per-device message budget, the oldest conversations lose
    /// their history first, down to their newest message, so every
    /// conversation stays in the list; the batch just stored is spared.
    #[tokio::test]
    async fn test_the_message_budget_trims_old_history_not_conversations() {
        let plugin = SmsPlugin::new();
        let mut store = SmsThreadStore::new();
        // Conversation t (1..=n) has `per` messages, newest dated t.
        let per = 500i64;
        let n = (MAX_SMS_MESSAGES_PER_DEVICE as i64 / per) + 2;
        for t in 1..=n {
            let msgs = (0..per)
                .map(|i| SmsMessage {
                    uid: Some(t * 10_000 + i),
                    thread_id: Some(t),
                    date: Some(t * 1_000_000 - (per - i)),
                    ..Default::default()
                })
                .collect();
            store_messages(&mut store, "d", msgs);
        }
        let total: usize = store.values().map(Vec::len).sum();
        assert!(total <= MAX_SMS_MESSAGES_PER_DEVICE, "total {total}");
        assert_eq!(store.len() as i64, n, "no conversation is dropped");
        assert_eq!(
            store[&("d".to_string(), 1)].len(),
            1,
            "oldest trimmed to one"
        );
        assert_eq!(
            store[&("d".to_string(), n)].len(),
            per as usize,
            "the batch just stored keeps its history"
        );
        // Opening the OLDEST conversation: its fresh history survives,
        // newer conversations give up theirs instead.
        let history = (0..per)
            .map(|i| SmsMessage {
                uid: Some(10_000 + i),
                thread_id: Some(1),
                date: Some(1_000_000 - (per - i)),
                ..Default::default()
            })
            .collect();
        store_messages(&mut store, "d", history);
        assert_eq!(store[&("d".to_string(), 1)].len(), per as usize);
        let total: usize = store.values().map(Vec::len).sum();
        assert!(total <= MAX_SMS_MESSAGES_PER_DEVICE, "total {total}");
        drop(plugin);
    }

    // ----- names from the phone's contacts -----

    fn contact(name: &str, numbers: &[&str]) -> crate::plugins::contacts::Contact {
        crate::plugins::contacts::Contact {
            uid: name.to_string(),
            name: Some(name.to_string()),
            phone_numbers: numbers.iter().map(|s| s.to_string()).collect(),
            emails: vec![],
            has_photo: false,
            vcard: String::new(),
        }
    }

    /// The S21's contacts store 10-digit numbers ("7245550123") while its
    /// texts carry +1 numbers ("+17245550123"); short codes are exact.
    #[test]
    fn test_thread_names_come_from_contacts() {
        let contacts = vec![
            contact("Brother", &["7245550123"]),
            contact("Pharmacy", &["(412) 555-0199"]),
            contact("Bank alerts", &["72727"]),
        ];
        let addr = |a: &str| SmsAddress {
            address: Some(a.to_string()),
        };
        assert_eq!(
            thread_display_name(&[addr("+17245550123")], &contacts).as_deref(),
            Some("Brother")
        );
        assert_eq!(
            thread_display_name(&[addr("+14125550199"), addr("+17245550123")], &contacts)
                .as_deref(),
            Some("Pharmacy, Brother")
        );
        assert_eq!(
            thread_display_name(&[addr("+14125550100"), addr("+17245550123")], &contacts)
                .as_deref(),
            Some("+14125550100, Brother"),
            "an unknown member shows as their number"
        );
        assert_eq!(
            thread_display_name(&[addr("72727")], &contacts).as_deref(),
            Some("Bank alerts")
        );
        assert_eq!(
            thread_display_name(&[addr("+1 (222) 337-2727")], &contacts),
            None,
            "a full number ending in a short code is not that short code"
        );
        assert_eq!(
            thread_display_name(&[addr("+19995550123")], &contacts),
            None
        );
        assert_eq!(
            thread_display_name(&[addr("17245550123")], &contacts).as_deref(),
            Some("Brother"),
            "a US number with its 1 and without its + is still the contact"
        );
    }
}
