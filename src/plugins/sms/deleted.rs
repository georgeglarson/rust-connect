//! Conversations the phone does not have any more
//!
//! Single Responsibility: Drop a conversation here that was deleted on the
//! phone. The phone does not say so.
//!
//! Asked for its conversations, Android sends the newest message of each,
//! one packet each, the conversation with the newest first (SMSHelper.kt
//! `getConversations`). It does not say where the list ends. A while after
//! the last one it is taken for complete.
//!
//! It may have stopped half-way, so only what is newer than the oldest
//! conversation it named is taken for gone. An older one may be one it did
//! not come to, and stays.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::info;

use super::{attachments, files_of, SmsMessage, SmsPlugin, ThreadKey};
use crate::plugins::events::PluginEvent;

/// So long after the last conversation there are no more.
pub(super) const QUIET: Duration = Duration::from_secs(60);

/// The ids come from the device. After a list this long nothing is dropped.
const MOST_HEARD: usize = 10_000;

/// What each device has sent since it was asked, until its list is through.
pub(super) type Listing = Arc<Mutex<HashMap<String, List>>>;

#[derive(Default)]
pub(super) struct List {
    heard: HashSet<i64>,
    /// How far back the list got.
    oldest: Option<i64>,
    /// When something came last, and what calls the look at it off when
    /// dropped. There once the list began.
    running: Option<(Instant, DropGuard)>,
}

impl SmsPlugin {
    /// The device is being asked for its conversations.
    pub(crate) fn expect_list(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.insert(device_id.to_string(), List::default());
    }

    pub(super) fn list_over(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.remove(device_id);
    }

    /// Messages came. Called before they are stored.
    pub(super) fn heard_of(&self, device_id: &str, messages: &[SmsMessage]) {
        // The history of one conversation goes back further than the list.
        let in_list = match messages {
            [one] => {
                let key: ThreadKey = (device_id.to_string(), one.thread_id.unwrap_or(0));
                one.date.filter(|_| !self.lock_asked().contains_key(&key))
            }
            _ => None,
        };
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(list) = listing.get_mut(device_id) else {
            return;
        };
        for message in messages {
            if list.heard.len() < MOST_HEARD {
                list.heard.insert(message.thread_id.unwrap_or(0));
            }
        }
        list.oldest = list.oldest.into_iter().chain(in_list).min();
        if let Some((last, _)) = &mut list.running {
            *last = Instant::now();
            return;
        }
        let off = CancellationToken::new();
        list.running = Some((Instant::now(), off.clone().drop_guard()));
        drop(listing);
        self.drop_the_deleted_after_the_list(device_id.to_string(), off);
    }

    fn drop_the_deleted_after_the_list(&self, device_id: String, off: CancellationToken) {
        let (listing, threads) = (self.listing.clone(), self.threads.clone());
        let (kept, events) = (self.kept.clone(), self.events.clone());
        let files = self.attachments.folder().map(ToOwned::to_owned);
        tokio::spawn(async move {
            let mut until = Instant::now() + QUIET;
            let count = loop {
                tokio::select! {
                    () = off.cancelled() => return,
                    () = tokio::time::sleep_until(until) => {}
                }
                // Held to the end, so that a connection or a message is
                // wholly before or after.
                let mut listing = listing.lock().unwrap_or_else(PoisonError::into_inner);
                if off.is_cancelled() {
                    return;
                }
                let last = listing.get(&device_id).and_then(|l| l.running.as_ref());
                until = last.map_or(until, |(last, _)| *last + QUIET);
                if until > Instant::now() {
                    continue;
                }
                let Some(list) = listing.remove(&device_id) else {
                    return;
                };
                let Some(oldest) = list.oldest.filter(|_| list.heard.len() < MOST_HEARD) else {
                    return;
                };
                let mut threads = threads.write().unwrap_or_else(PoisonError::into_inner);
                let gone = threads.extract_if(|(of, id), messages| {
                    let newest = messages.last().and_then(|m| m.date);
                    *of == device_id
                        && !list.heard.contains(id)
                        && newest.is_some_and(|newest| newest > oldest)
                });
                let mut count = 0;
                for ((_, id), messages) in gone {
                    attachments::forget_in(files.as_deref(), &device_id, files_of(messages.iter()));
                    if let Some(kept) = &kept {
                        kept.set(&device_id, &id.to_string(), None);
                    }
                    count += 1;
                }
                break count;
            };
            if count == 0 {
                return;
            }
            info!(device_id = %device_id, count, event = "sms_threads_gone", "Dropped the conversations the device does not have any more");
            if let Some(events) = &events {
                events.broadcast(PluginEvent::SmsThreadsUpdate { device_id });
            }
        });
    }
}
