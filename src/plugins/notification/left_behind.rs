//! Popups of notifications the phone does not have any more
//!
//! Single Responsibility: Close the popups nobody else will close: of what
//! went away on the phone while it was not connected, and of a device that
//! is unpaired or has this plugin turned off.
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

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::info;

use super::{close_popup_on, NotificationPlugin};

/// In 233 reconnections of two phones no list had a gap of 5 s in it.
pub(super) const LIST_TAKES: Duration = Duration::from_secs(60);

/// The devices whose list began since they connected. Dropping the guard
/// calls the look at what is left off.
pub(super) type Listing = Arc<Mutex<HashMap<String, DropGuard>>>;

impl NotificationPlugin {
    /// The device sent a notification, or took one back.
    pub(super) fn list_began(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        if listing.contains_key(device_id) {
            return;
        }
        let off = CancellationToken::new();
        listing.insert(device_id.to_string(), off.clone().drop_guard());
        drop(listing);
        let (listing, shown, bus) = (self.listing.clone(), self.shown.clone(), self.bus.clone());
        let (device_id, takes) = (device_id.to_string(), self.list_takes);
        tokio::spawn(async move {
            tokio::select! {
                () = off.cancelled() => return,
                () = tokio::time::sleep(takes) => {}
            }
            let popups = {
                // Held, so that a disconnection is wholly before or after:
                // with it everything counts as not sent yet.
                let _listing = listing.lock().unwrap_or_else(PoisonError::into_inner);
                if off.is_cancelled() {
                    return;
                }
                shown.take_not_sent_again(&device_id)
            };
            if popups.is_empty() {
                return;
            }
            shown.save_logged();
            info!(device_id = %device_id, count = popups.len(), event = "notifications_gone_while_away", "Closing the popups of what the device does not have any more");
            for popup_id in popups {
                close_popup_on(&bus, popup_id).await;
            }
        });
    }

    /// The device is gone: its next list is a new one.
    pub(super) fn list_over(&self, device_id: &str) {
        let mut listing = self.listing.lock().unwrap_or_else(PoisonError::into_inner);
        listing.remove(device_id);
    }

    /// Nothing more will be heard of any of the device's notifications.
    pub(super) async fn close_all_of(&self, device_id: &str) {
        self.list_over(device_id);
        let popups = self.shown.take_all(device_id);
        self.shown.save_logged();
        for popup_id in popups {
            self.close_popup(popup_id).await;
        }
    }
}
