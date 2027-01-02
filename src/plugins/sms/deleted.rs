//! Conversations the phone does not have any more
//!
//! Single Responsibility: Drop a conversation here that was deleted on the
//! phone. The phone does not say so.
//!
//! Asked for its conversations, Android sends the newest message of each,
//! and does not say where the list ends. One it could not read is left out
//! as well (SMSHelper.kt `getConversations`). So a while later it is asked
//! for each one that it did not name. It answers with the messages, or with
//! an empty list, and only then the conversation goes.
//!
//! The empty list does not say which conversation it is for, so they are
//! asked for one after the other.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::info;

use super::{SmsMessage, SmsPlugin, ANSWERS_WITHIN};
use crate::protocol::types::Packet;
use crate::protocol::ConnectionManager;

/// 580 conversations took a phone a few seconds. One that is still to come
/// by then is asked for, which does no harm.
pub(super) const LIST_TAKES: Duration = Duration::from_secs(60);

/// A phone that says nothing for so long is not asked for more. It is asked
/// again when it connects.
const ANSWER_TAKES: Duration = Duration::from_secs(30);

/// What each device has said since it connected.
pub(super) type Listing = Arc<Mutex<HashMap<String, List>>>;

pub(super) struct List {
    heard: HashSet<i64>,
    /// The conversation it was asked for, and who waits for the answer.
    asked: Option<(i64, oneshot::Sender<()>)>,
    /// Dropped, it ends the asking.
    _running: DropGuard,
}

impl SmsPlugin {
    /// The device is being asked for its conversations.
    pub(crate) fn expect_list(&self, device_id: &str) {
        let Some(connections) = self.attachments.connections() else {
            return;
        };
        let off = CancellationToken::new();
        let list = List {
            heard: HashSet::new(),
            asked: None,
            _running: off.clone().drop_guard(),
        };
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.insert(device_id.to_string(), list);
        drop(listing);
        let (listing, threads) = (self.listing.clone(), self.threads.clone());
        let (device_id, takes) = (device_id.to_string(), self.list_takes);
        let ask_for_the_missing = async move {
            tokio::time::sleep(takes).await;
            let here: Vec<i64> = {
                let threads = threads.read().unwrap_or_else(PoisonError::into_inner);
                let of_device = threads.keys().filter(|(of, _)| *of == device_id);
                of_device.map(|(_, thread)| *thread).collect()
            };
            for thread in here {
                if !ask(&connections, &listing, &device_id, thread).await {
                    return;
                }
            }
        };
        tokio::spawn(off.run_until_cancelled_owned(ask_for_the_missing));
    }

    pub(super) fn list_over(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.remove(device_id);
    }

    /// Messages came. Called before they are stored.
    pub(super) fn heard_of(&self, device_id: &str, messages: &[SmsMessage]) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(list) = listing.get_mut(device_id) else {
            return;
        };
        for message in messages {
            let thread = message.thread_id.unwrap_or(0);
            list.heard.insert(thread);
            if let Some((_, told)) = list.asked.take_if(|(asked, _)| *asked == thread) {
                let _ = told.send(());
            }
        }
    }

    /// The device answered with no messages at all.
    pub(super) fn nothing_there(&self, device_id: &str) {
        // The user opened another one, and it may be the answer to that.
        let is_recent = |asked: &tokio::time::Instant| asked.elapsed() <= ANSWERS_WITHIN;
        let is_ambiguous = self
            .lock_asked()
            .iter()
            .any(|((of, _), asked)| of == device_id && is_recent(asked));
        let asked = {
            let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
            listing.get_mut(device_id).and_then(|l| l.asked.take())
        };
        let Some((thread, told)) = asked else {
            return;
        };
        if !is_ambiguous && self.forget_thread(device_id, thread) {
            info!(device_id = %device_id, thread_id = thread, event = "sms_thread_gone", "Dropped a conversation the device does not have any more");
        }
        let _ = told.send(());
    }
}

/// Ask the device for a conversation, unless it was heard of. Returns whether
/// it answered.
async fn ask(
    connections: &ConnectionManager,
    listing: &Listing,
    device_id: &str,
    thread: i64,
) -> bool {
    let (told, answered) = oneshot::channel();
    {
        let mut listing = listing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(list) = listing.get_mut(device_id) else {
            return false;
        };
        if list.heard.contains(&thread) {
            return true;
        }
        list.asked = Some((thread, told));
    }
    let body = serde_json::json!({ "threadID": thread, "numberToRequest": 1 });
    let request = Packet::new("kdeconnect.sms.request_conversation".to_string(), body);
    let sent = connections
        .send_packet(&device_id.to_string(), &request)
        .await;
    if sent.is_ok() && tokio::time::timeout(ANSWER_TAKES, answered).await.is_ok() {
        return true;
    }
    let mut listing = listing.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(list) = listing.get_mut(device_id) {
        list.asked = None;
    }
    false
}
