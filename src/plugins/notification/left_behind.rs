//! Popups of notifications the phone does not have any more
//!
//! Single Responsibility: Close the popups nobody else will close: of what
//! went away on the phone while it was not connected, and of a device that
//! is unpaired or has this plugin turned off.
//!
//! Each connection counts, also one that takes the place of another: a phone
//! is often back before its old link is seen to be dead, and then nobody is
//! told that it was gone.
//!
//! Back again, a phone sends the notifications it has, and says neither
//! what is gone nor where the list ends. What it has not sent a while after
//! it began is taken for gone.
//!
//! The while starts with the first notification and not with the
//! connection: Android sends nothing until its listener runs, which was
//! once more than an hour. A phone that has none left sends none, so its
//! popups stay until it has one.
//!
//! Too late does little harm. Too early takes a popup away for good: the
//! phone sends its list as silent, and a silent one is not shown.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{debug, info};

use super::{close_popup_on, content_signature, drop_from_history, NotificationPlugin};
use crate::protocol::types::Packet;

/// In 233 reconnections of two phones no list had a gap of 5 s in it.
pub(super) const LIST_TAKES: Duration = Duration::from_secs(60);

/// So long after the list began it is asked for a second time. Android needs a
/// port for each icon, has about 25, and sends its list faster than any of
/// them gets free: a notification that finds none is lost
/// (LanLinkProvider.kt `openServerSocketOnFreePort`). It takes the lost icon
/// for sent all the same (NotificationsPlugin.kt `notificationsIcons`), so the
/// second list comes without icons, needs no ports, and is whole.
pub(super) const ASKS_AGAIN_AFTER: Duration = Duration::from_secs(5);

/// The ids come from the device. After a list this long nothing is closed.
const MOST_HEARD: usize = 10_000;

/// What each device has sent since it connected, until its list is through.
pub(super) type Listing = Arc<Mutex<HashMap<String, List>>>;

#[derive(Default)]
pub(super) struct List {
    /// Hashes of the ids.
    heard: HashSet<u64>,
    /// There once the list began. Dropped, it calls the look at what is
    /// left off.
    running: Option<DropGuard>,
}

/// `request` only: kdeconnect-kde notificationsplugin.cpp:29 and
/// kdeconnect-android ReceiveNotificationsPlugin.kt:39-41 both send this
/// single field. `cancel` on this packet type means "the peer dismissed
/// notification <id>" and carries a string (notificationsplugin.cpp:143);
/// a bool there is not a shape any upstream client emits.
pub(super) fn list_request() -> Packet {
    Packet::new(
        "kdeconnect.notification.request".to_string(),
        serde_json::json!({ "request": true }),
    )
}

fn hashed(id: &str) -> u64 {
    content_signature(id, "", "")
}

impl NotificationPlugin {
    /// The device connected, and will be asked for its notifications.
    pub(super) fn expect_list(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.insert(device_id.to_string(), List::default());
    }

    /// The device sent a notification, or took one back. Noted before
    /// anything slow is done with it.
    pub(super) fn heard_of(&self, device_id: &str, id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(list) = listing.get_mut(device_id) else {
            return;
        };
        if list.heard.len() < MOST_HEARD {
            list.heard.insert(hashed(id));
        }
        if list.running.is_some() {
            return;
        }
        let off = CancellationToken::new();
        list.running = Some(off.clone().drop_guard());
        drop(listing);
        let (listing, shown, bus) = (self.listing.clone(), self.shown.clone(), self.bus.clone());
        let (history, events) = (self.history.clone(), self.plugin_events.clone());
        let (device_id, takes) = (device_id.to_string(), self.list_takes);
        self.ask_again(&device_id, off.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = off.cancelled() => return,
                () = tokio::time::sleep(takes) => {}
            }
            // Before the ids are taken: those of an earlier server are not
            // closed.
            let epoch = shown.epoch();
            let popups = {
                // Held, so that a connection or a disconnection is wholly
                // before or after.
                let mut listing = listing.lock().unwrap_or_else(PoisonError::into_inner);
                if off.is_cancelled() {
                    return;
                }
                let Some(list) = listing.remove(&device_id) else {
                    return;
                };
                if list.heard.len() >= MOST_HEARD {
                    return;
                }
                let gone = |id: &str| !list.heard.contains(&hashed(id));
                drop_from_history(&history, &events, &device_id, gone);
                // One whose popup is not known, or not yet after a restart,
                // is kept.
                shown.take_where(&device_id, |id, popup_id| popup_id != 0 && gone(id))
            };
            if popups.is_empty() {
                return;
            }
            shown.save_logged();
            info!(device_id = %device_id, count = popups.len(), event = "notifications_gone_while_away", "Closing the popups of what the device does not have any more");
            for popup_id in popups {
                close_popup_on(&bus, &shown, epoch, popup_id).await;
            }
        });
    }

    fn ask_again(&self, device_id: &str, off: CancellationToken) {
        let Some(connections) = self.connection_manager.clone() else {
            return;
        };
        let (device_id, after) = (device_id.to_string(), self.asks_again_after);
        tokio::spawn(off.run_until_cancelled_owned(async move {
            tokio::time::sleep(after).await;
            let asked = connections.send_packet(&device_id, &list_request()).await;
            if let Err(e) = asked {
                debug!(device_id = %device_id, error = %e, "Could not ask for the notifications again");
            }
        }));
    }

    /// The device is gone: its next list is a new one.
    pub(super) fn list_over(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.remove(device_id);
    }

    /// Nothing more will be heard of any of the device's notifications.
    pub(super) async fn close_all_of(&self, device_id: &str) {
        self.list_over(device_id);
        self.icon_transfers.call_off(device_id);
        self.to_show.withdraw(device_id, |_| true);
        drop_from_history(&self.history, &self.plugin_events, device_id, |_| true);
        self.icons.clear_device(device_id);
        let popups = self.shown.take_where(device_id, |_, _| true);
        self.shown.save_logged();
        for popup_id in popups {
            self.close_popup(popup_id);
        }
    }
}
