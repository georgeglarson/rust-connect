//! Showing a phone's notification
//!
//! Single Responsibility: decide whether a notification pops up here, and
//! remember the popup it got. This is done behind the device's back: the
//! desktop may take a minute to be there (Plasma holds a popup until its
//! shell has started), and what the device sends next must not wait.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

use tracing::{debug, info, warn};

use super::icon_fetch::Icon;
use super::popup::{self, Popup, Words};
use super::shown_memory::{DesktopAction, ShownMemory};
use super::{
    bus_of, close_popup_on, content_signature, should_show, Bus, DesktopFailureLog,
    NotificationEntry,
};
use crate::config::alerts::Occasion;
use crate::plugins::DesktopPopups;

/// Those that are still to be shown.
#[derive(Default)]
pub(super) struct Waiting(Mutex<VecDeque<(String, String, Weak<AtomicBool>)>>);

impl Waiting {
    /// Says whether this one is gone meanwhile.
    pub(super) fn add(&self, device_id: &str, id: &str) -> Arc<AtomicBool> {
        let gone = Arc::new(AtomicBool::new(false));
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|(_, _, gone)| gone.strong_count() > 0);
        let one = (device_id.to_string(), id.to_string(), Arc::downgrade(&gone));
        waiting.push_back(one);
        gone
    }

    /// The device's notifications with such an id are gone.
    pub(super) fn withdraw(&self, device_id: &str, is_it: impl Fn(&str) -> bool) {
        let waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for (device, id, gone) in waiting.iter() {
            if device == device_id && is_it(id) {
                if let Some(gone) = gone.upgrade() {
                    gone.store(true, Ordering::SeqCst);
                }
            }
        }
    }
}

/// The desktop, and what is known of the popups on it.
pub(super) struct Desktop {
    pub(super) is_wanted: bool,
    pub(super) history: Arc<RwLock<VecDeque<NotificationEntry>>>,
    pub(super) shown: Arc<ShownMemory>,
    pub(super) failures: Arc<DesktopFailureLog>,
    pub(super) bus: Bus,
    pub(super) popups: Arc<DesktopPopups>,
}

/// A notification on its way to the desktop.
pub(super) struct Showing {
    pub(super) note: NotificationEntry,
    pub(super) words: Words,
    pub(super) icon: Icon,
    /// Whether there is a web page to answer it on.
    pub(super) page: bool,
    pub(super) gone: Arc<AtomicBool>,
    pub(super) desktop: Desktop,
}

impl Showing {
    pub(super) async fn show(self) {
        // First: it may be gone by the time its icon is here.
        let icon = self.icon.clone().path().await;
        if self.gone.load(Ordering::SeqCst) {
            return;
        }
        let Desktop { shown, popups, .. } = &self.desktop;
        let (device_id, id) = (self.note.device_id.as_str(), self.note.id.as_str());
        let silent = self.note.silent;
        // An id already shown with unchanged content is suppressed; changed
        // content replaces the popup that is there; a new id gets a popup of
        // its own. One with no id cannot be told from others.
        let signature =
            content_signature(&self.note.app_name, &self.words.title, &self.words.plain());
        // Read before the action is chosen: a forget after this point
        // (the server changed) marks whatever this post records as
        // having no id, including a replace chosen from an old id.
        let epoch = shown.epoch();
        let action = if id.is_empty() {
            DesktopAction::Post
        } else {
            shown.track(device_id, id, signature)
        };
        // The same words, but the buttons of the popup would not do what
        // they say any more.
        let buttons = popup::buttons_signature(&self.note);
        let outdated = match action {
            DesktopAction::Suppress => shown.other_buttons(device_id, id, buttons),
            _ => None,
        };
        let action = outdated.map_or(action, DesktopAction::Replace);
        if matches!(action, DesktopAction::Suppress) {
            // INFO, not debug: suppression is the observable oracle for
            // the re-dump shadow — the journal must be readable at the
            // unit's default level (2026-09-04 soak-read follow-up).
            info!(
                device_id = %device_id,
                notification_id = id,
                event = "notification_represent_suppressed",
                "Identical re-send suppressed (already posted)"
            );
        }
        if silent && action == DesktopAction::Post && !id.is_empty() {
            shown.record_seen(device_id, id, signature, &self.gone);
        }
        let wanted = should_show(self.desktop.is_wanted, action, silent);
        if wanted && !silent && outdated.is_none() {
            popups.sound(device_id, Occasion::Notification).await;
        }
        if !wanted || !popups.alert(Occasion::Notification).popup {
            self.shelve_unless_kept();
            return;
        }
        let device = popups.device_name(device_id).await;
        let bus = bus_of(&self.desktop.bus).await;
        let watched = matches!(bus, Ok((_, true)));
        let popup = Popup {
            note: &self.note,
            words: &self.words,
            icon: icon.as_ref().and_then(|path| path.to_str()),
            device: device.as_deref(),
            replaces: match action {
                DesktopAction::Replace(popup_id) => popup_id,
                _ => 0,
            },
            page: self.page,
            answerable: watched && !id.is_empty(),
            quiet: silent || outdated.is_some(),
        };
        let answer = match bus {
            Ok((bus, _)) => popup.show(&bus).await,
            Err(e) => Err(e),
        };
        // The popup ids may be forgotten while the server answers (the
        // server changed); the id it hands back is then kept out of the
        // memory (`epoch`, read above).
        let popup_id = match answer {
            Ok(popup_id) => popup_id,
            Err(e) => {
                self.failed(&e);
                self.shelve_unless_kept();
                return;
            }
        };
        self.desktop.failures.on_success();
        if !id.is_empty() {
            // Should the device have left while the server answered, nothing
            // is known of this one any more.
            shown.track(device_id, id, signature);
            shown.record_shown_since(device_id, id, popup_id, signature, epoch);
            // Without any, it gets them when it is sent again.
            if watched {
                shown.record_buttons(device_id, id, popup_id, buttons);
            }
        }
        // It went while the server answered: nobody else knows this popup.
        if self.gone.load(Ordering::SeqCst) {
            shown.take(device_id, id);
            close_popup_on(&self.desktop.bus, shown, epoch, popup_id).await;
        }
        if id.is_empty() {
            return;
        }
        self.shelve_unless_kept();
        shown.save_logged();
    }

    /// One that is not kept any more, because the device left or sent many
    /// others, is only remembered for when it is sent again.
    fn shelve_unless_kept(&self) {
        let history = &self.desktop.history;
        let history = history.read().unwrap_or_else(PoisonError::into_inner);
        let (device_id, id) = (&self.note.device_id, &self.note.id);
        let is_kept = history
            .iter()
            .any(|e| e.device_id == *device_id && e.id == *id);
        drop(history);
        if !is_kept {
            let key = (device_id.clone(), id.clone());
            self.desktop.shown.shelve_live_keys(&[key]);
        }
    }

    fn failed(&self, error: &zbus::Error) {
        if self.desktop.failures.on_failure() == tracing::Level::WARN {
            warn!(
                error = %error,
                event = "desktop_notification_failed",
                "Failed to show desktop notification"
            );
        } else {
            debug!(
                error = %error,
                event = "desktop_notification_failed",
                "Failed to show desktop notification"
            );
        }
    }
}
