//! Shown-notification memory
//!
//! Single Responsibility: Remember which desktop notifications we
//! already showed, so a re-send of one of them does not pop up again.
//!
//! Two maps live here:
//!
//! - the **live** map: what we last posted for a (device, notification
//!   id) while the device is connected;
//! - the **shadow** map: a ghost of the live map that survives a
//!   disconnect, so Android's full re-dump on reconnect does not re-post
//!   every notification.
//!
//! The shadow holds a content hash and the last server id per
//! (device, id) — never servable content.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::popup;

mod persist;

#[cfg(test)]
use super::shown_store;

/// Disconnect-surviving dedupe shadow TTL. Finite so a wrong shadow
/// entry self-heals within a day of the phone last sending it (a
/// re-send that is suppressed keeps the entry live, and while it is live
/// each save writes it with a fresh day and a disconnect starts a fresh
/// one); 24 h specifically to cover overnight
/// suspend without a morning re-dump of unchanged notifications.
/// (Longer: nothing is lost — content-changed still Replace, new still
/// Post, history/SSE re-populate regardless. Shorter: the morning
/// reconnect would re-dump the whole pile.)
///
/// In memory the TTL runs on the monotonic clock, which stops during
/// suspend; the saved file uses wall-clock time, so a restart after a
/// long suspend can forget entries the running daemon would still
/// hold.
pub(super) const DEDUPE_SHADOW_TTL: Duration = Duration::from_secs(24 * 3600);

/// The most entries per device the shadow (and so the saved file) holds.
/// Entries past it are dropped soonest-expiry first, and a dropped one
/// only pops up again.
pub(super) const SHADOW_CAP_PER_DEVICE: usize = 500;

/// The longest notification id the memory remembers. The peer controls
/// the id: a longer one is never remembered, so it pops up on every
/// re-send, and a cancel cannot close it.
pub(super) const MAX_REMEMBERED_ID_LEN: usize = 1024;

/// The last desktop post for one (device, notification id).
#[derive(Debug, Clone, Copy)]
pub(super) struct DedupeEntry {
    /// Hash of (app_name, title, text).
    ///
    /// When `replaces_id != 0`, or `restored` or `seen` is true, this is the
    /// content the user has seen. Otherwise it is the content last
    /// tried, and it suppresses nothing: nobody has seen it.
    ///
    /// `track()` never changes it; `record_shown_since` does after a post or
    /// a replace succeeded, and `record_seen`.
    pub(super) signature: u64,
    /// The notification server's id for our post (0 = not yet shown: the
    /// freedesktop spec treats replaces_id 0 as "new notification").
    pub(super) replaces_id: u32,
    /// We showed it, but no popup is known to be there: it was before a
    /// restart, or the popup is gone. The same again must not pop up.
    pub(super) restored: bool,
    /// The phone had it already (`record_seen`). Forgotten when it leaves:
    /// back again, it says anew what it has, and not what was cleared.
    pub(super) seen: bool,
    /// The popup's buttons (`popup::buttons_signature`), if it is known
    /// which it has.
    pub(super) buttons: Option<u64>,
}

/// A ghost of a past desktop post that survives `on_disconnected`. No
/// servable content — a content hash and the last server id, with a
/// TTL so a wrong entry self-heals. Populated from the live dedupe map
/// at disconnect, consulted on a live-map miss during reconnect.
#[derive(Debug, Clone, Copy)]
pub(super) struct ShadowEntry {
    /// Same content signature as `DedupeEntry::signature`: the content
    /// that was on screen.
    pub(super) signature: u64,
    /// Server id of our last post (0 = none in use: restored from the
    /// saved file, or forgotten; a saved id waits in `pending`).
    pub(super) replaces_id: u32,
    /// Same meaning as `DedupeEntry::restored`.
    pub(super) restored: bool,
    /// Same meaning as `DedupeEntry::buttons`.
    pub(super) buttons: Option<u64>,
    /// Monotonic expiry; expired entries are pruned when encountered.
    pub(super) expires: Instant,
}

/// What the desktop side should do with an incoming notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DesktopAction {
    /// First sight of this id: post a new desktop notification.
    Post,
    /// Identical re-send of an already-posted id: do nothing. This is the
    /// usability extension BEYOND stock — kdeconnect-kde replaces on every
    /// re-send, which still re-surfaces the popup in some notification
    /// centers (swaync).
    Suppress,
    /// Same id, changed content: replace the existing desktop notification
    /// (carries the server's replaces_id).
    Replace(u32),
}

/// What we already showed the user, and for how long we remember it.
pub(super) struct ShownMemory {
    /// What we posted for a (device, notification id) while connected.
    live: Arc<RwLock<HashMap<(String, String), DedupeEntry>>>,
    /// The same, but surviving a disconnect.
    shadow: Arc<RwLock<HashMap<(String, String), ShadowEntry>>>,
    /// Where the memory is persisted between restarts. `None` means the
    /// memory lives in RAM only and dies with the daemon.
    path: OnceLock<Option<PathBuf>>,
    /// Serialises the writes: one writer at a time, and the rename
    /// happens while the lock is held.
    save_lock: Mutex<()>,
    /// Counts `forget_popups` calls. A popup id the server returned
    /// before the latest forget belongs to a server that may be gone.
    epoch: std::sync::atomic::AtomicU64,
    /// Popup ids held back until the watch confirms their server still
    /// owns the notification name: restored from the saved file, or kept
    /// from a watch that ended. Nothing uses them while they wait here.
    /// Lock order: after live and shadow.
    pending: Mutex<HashMap<(String, String), u32>>,
    /// The notification server the held popup ids came from, and whether
    /// the watch has confirmed it owns the name. Lock order: after
    /// pending.
    server: Mutex<ServerLabel>,
}

/// Which notification server the popup ids belong to.
#[derive(Debug)]
pub(super) struct ServerLabel {
    /// The server (see `desktop_close::server_key`); `None` when it is not
    /// known.
    pub(super) key: Option<String>,
    /// A watch is following the name: it started after the last restore,
    /// and has not ended (every owner change since is seen and handled).
    /// A popup id the server hands out while this is false comes from a
    /// server nobody checked, and is not kept. True before the first
    /// watch: the ids recorded then are forgotten when it starts, since no
    /// saved server matches.
    pub(super) confirmed: bool,
}

impl ShownMemory {
    pub(super) fn new() -> Self {
        Self {
            live: Arc::new(RwLock::new(HashMap::new())),
            shadow: Arc::new(RwLock::new(HashMap::new())),
            path: OnceLock::new(),
            save_lock: Mutex::new(()),
            epoch: std::sync::atomic::AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            // Nothing held yet: an id recorded before the first watch is
            // forgotten when that watch starts anyway (no saved server
            // matches).
            server: Mutex::new(ServerLabel {
                key: None,
                confirmed: true,
            }),
        }
    }

    /// The current popup-id epoch; read it before asking the server for a
    /// popup, and hand it to [`Self::record_shown_since`].
    pub(super) fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Like `record_shown`, for a popup asked for in `epoch`. When the ids
    /// were forgotten since (the server may have changed under the call),
    /// the popup is recorded as on screen but with no id, like a forgotten
    /// one: its id may belong to a server that is gone.
    pub(super) fn record_shown_since(
        &self,
        device_id: &str,
        id: &str,
        replaces_id: u32,
        signature: u64,
        epoch: u64,
    ) {
        let key = (device_id.to_string(), id.to_string());
        // The live map's write lock is held while the epoch is read, and
        // forget_popups bumps it under the same lock, so a forget either
        // lands wholly before this record or wholly after it.
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        // An id from a server the watch has not confirmed (after a
        // restart, or while no watch runs) is not kept either.
        let confirmed = self
            .server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .confirmed;
        let current = self.epoch() == epoch && confirmed;
        if let Some(entry) = live.get_mut(&key) {
            entry.signature = signature;
            entry.replaces_id = if current { replaces_id } else { 0 };
            entry.restored = !current;
            entry.seen = false;
        }
    }

    /// Who takes the close of a popup shown in `epoch`: the server that
    /// showed it, by its own name, so that one which takes over the
    /// common name meanwhile is not told to close one of its own. `None`
    /// when the server may have changed since.
    pub(super) fn closer(&self, epoch: u64) -> Option<String> {
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        if self.epoch() != epoch {
            return None;
        }
        Some(
            match server.key.as_deref().and_then(|key| key.split_once(' ')) {
                Some((_, owner)) => owner.to_string(),
                // Nobody follows the name: whoever has it.
                None => popup::SERVER.to_string(),
            },
        )
    }

    /// As if the popup ids came from `key`, without forgetting them.
    #[cfg(test)]
    pub(super) fn pretend_server(&self, key: Option<&str>) {
        self.server.lock().unwrap_or_else(|e| e.into_inner()).key = key.map(str::to_string);
    }

    /// Set where the memory is persisted. Set once, before the first load
    /// or save; a later call is ignored.
    pub(super) fn set_path(&self, path: Option<PathBuf>) {
        let _ = self.path.set(path);
    }

    /// Where the memory is persisted, if anywhere.
    fn path(&self) -> Option<PathBuf> {
        self.path.get().cloned().flatten()
    }

    /// The shadow map itself. Only a test needs it: it seeds an
    /// already-expired entry directly, which no public path can produce.
    #[cfg(test)]
    pub(super) fn shadow_map(&self) -> &Arc<RwLock<HashMap<(String, String), ShadowEntry>>> {
        &self.shadow
    }

    /// Decide the desktop action for an incoming (non-cancel) notification
    /// and track it.
    ///
    /// An entry's `signature` describes what the user has seen when
    /// `replaces_id != 0`, or `restored` or `seen` is true. Otherwise it is
    /// the content last tried, and it suppresses nothing.
    ///
    /// `track()` never changes an existing entry's signature;
    /// `record_shown_since` does, after a post or a replace succeeds, and
    /// `record_seen`. A replace that failed therefore leaves the memory
    /// describing what the user can still see.
    ///
    /// Only what was seen is suppressed. An identical re-send
    /// suppresses when the earlier post actually appeared (the server gave
    /// us an id) or when the entry is marked `restored` or `seen`; a
    /// tracked-but-never-shown entry posts again, so a failed post is
    /// retried instead of silently swallowed. Changed content replaces the
    /// popup we have — and posts a new one when we have none.
    ///
    /// On a live-map miss, consult the disconnect-surviving shadow so a
    /// reconnect resync (which Android re-sends as a full list) suppresses
    /// unchanged notifications and replaces changed ones via the saved
    /// server id. Shadow restoration always re-populates the live map so
    /// subsequent re-sends hit the live path; expired entries are pruned
    /// when encountered.
    pub(super) fn track(&self, device_id: &str, id: &str, signature: u64) -> DesktopAction {
        // The peer controls the id: a longer one is never remembered, so
        // it pops up on every re-send and a cancel cannot close it.
        if id.len() > MAX_REMEMBERED_ID_LEN {
            return DesktopAction::Post;
        }
        let key = (device_id.to_string(), id.to_string());
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());

        if let Some(known) = live.get(&key).copied() {
            return action_for(
                known.signature,
                known.replaces_id,
                known.restored || known.seen,
                signature,
            );
        }

        // Live-map miss: the shadow may still know what was on screen.
        let shadow_hit = match shadow.get(&key).cloned() {
            Some(entry) if entry.expires > Instant::now() => Some(entry),
            Some(_) => {
                // Expired: the TTL is the self-heal guarantee.
                shadow.remove(&key);
                None
            }
            None => None,
        };
        let Some(shadow_entry) = shadow_hit else {
            live.insert(key, fresh_entry(signature));
            return DesktopAction::Post;
        };

        // The shadow's entry becomes the live one: it says what was on
        // screen, and that is what the live map must hold.
        let known = live_entry_of(&shadow_entry);
        live.insert(key, known);
        action_for(
            known.signature,
            known.replaces_id,
            known.restored,
            signature,
        )
    }

    /// The phone had this one already and says so without a sound: it gets no
    /// popup now, nor when it is sent again with the same words. Phones do
    /// that when something else of the same application arrives.
    ///
    /// `gone` is set before one that was taken back is forgotten, which takes
    /// the lock this has: what is there then may be the next one.
    pub(super) fn record_seen(&self, device_id: &str, id: &str, signature: u64, gone: &AtomicBool) {
        let key = (device_id.to_string(), id.to_string());
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        if gone.load(Ordering::SeqCst) {
            return;
        }
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // Its popup may be on screen still, with the words we have.
        if pending.contains_key(&key) {
            return;
        }
        if let Some(entry) = live.get_mut(&key).filter(|entry| entry.replaces_id == 0) {
            entry.signature = signature;
            (entry.seen, entry.restored) = (true, false);
        }
    }

    /// The popup of a notification, if it is on screen with other buttons
    /// than these.
    pub(super) fn other_buttons(&self, device_id: &str, id: &str, buttons: u64) -> Option<u32> {
        let key = (device_id.to_string(), id.to_string());
        let live = self.live.read().unwrap_or_else(|e| e.into_inner());
        let shown = live.get(&key).filter(|shown| shown.replaces_id != 0)?;
        (shown.buttons? != buttons).then_some(shown.replaces_id)
    }

    /// The popup just recorded as shown has these buttons.
    pub(super) fn record_buttons(&self, device_id: &str, id: &str, popup_id: u32, buttons: u64) {
        let key = (device_id.to_string(), id.to_string());
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        if let Some(shown) = live.get_mut(&key) {
            shown.buttons = (shown.replaces_id == popup_id).then_some(buttons);
        }
    }

    /// Fill in what a successful post or replace put on screen: the
    /// server's id and the content that is on screen now.
    ///
    /// The signature changes here and nowhere else, so an entry's
    /// signature is always the content the user can see.
    #[cfg(test)]
    pub(super) fn record_shown(&self, device_id: &str, id: &str, replaces_id: u32, signature: u64) {
        self.record_shown_since(device_id, id, replaces_id, signature, self.epoch());
    }

    /// Drop the dedupe entry for a cancelled notification, returning the
    /// server id to close, if any. Also drops the shadow entry: cancel
    /// and dismiss must forget the notification completely across
    /// disconnects (a future identical notification posts fresh).
    ///
    /// The shadow counts too: an entry shelved by the history eviction
    /// or handed over at a disconnect still names a popup on screen, and
    /// the cancel has to close it. The live entry's id wins when it has
    /// one; otherwise the shadow's; and an entry that names no popup
    /// still reports that it existed.
    pub(super) fn take(&self, device_id: &str, id: &str) -> Option<u32> {
        let key = (device_id.to_string(), id.to_string());
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let live_id = live.remove(&key).map(|entry| entry.replaces_id);
        let shadow_id = shadow.remove(&key).map(|entry| entry.replaces_id);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        match (live_id, shadow_id) {
            (Some(live_id), Some(shadow_id)) => {
                Some(if live_id != 0 { live_id } else { shadow_id })
            }
            (Some(live_id), None) => Some(live_id),
            (None, Some(shadow_id)) => Some(shadow_id),
            (None, None) => None,
        }
    }

    /// Forget those of a device that are `gone`, told by id and popup (0:
    /// not known), and give their popups.
    pub(super) fn take_where(&self, device_id: &str, gone: impl Fn(&str, u32) -> bool) -> Vec<u32> {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|(device, id), _| device != device_id || !gone(id, 0));
        let live = live
            .extract_if(|(device, id), entry| device == device_id && gone(id, entry.replaces_id));
        let shadow = shadow
            .extract_if(|(device, id), entry| device == device_id && gone(id, entry.replaces_id));
        // One that was sent again is in both.
        let popups: std::collections::BTreeSet<u32> = live
            .map(|(_, entry)| entry.replaces_id)
            .chain(shadow.map(|(_, entry)| entry.replaces_id))
            .filter(|popup_id| *popup_id != 0)
            .collect();
        popups.into_iter().collect()
    }

    /// Hand a device's live entries over to the shadow and clear its live
    /// entries.
    ///
    /// Audit 2026-09-02 §C re-dump finding (2026-09-03): Android re-sends
    /// its full active-notification list on every reconnect; clearing the
    /// live dedupe map made every re-send `Post` a fresh desktop popup.
    /// Before clearing, MERGE the device's live entries into the
    /// disconnect-surviving shadow so the resync suppresses unchanged
    /// notifications and replaces changed ones via the saved server id.
    ///
    /// Only what was on screen is worth remembering: an entry whose post
    /// never landed goes with the live map, the way the history eviction
    /// drops it. It was never seen, so remembering it is waste — and the
    /// shadow's cap would spend it on a notification that pushes a
    /// notification that WAS on screen out.
    ///
    /// Lock order: live before shadow, everywhere. Both are held for the
    /// whole move, so a cancel (`take`) or a save never sees an entry
    /// that is in neither map.
    pub(super) fn on_disconnected(&self, device_id: &str) {
        let mut map = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let collected: Vec<((String, String), ShadowEntry)> = {
            let now = Instant::now();
            let entries: Vec<_> = map
                .iter()
                .filter(|((dev, _), _)| dev.as_str() == device_id)
                .filter(|(_, entry)| entry.replaces_id != 0 || entry.restored)
                .map(|(k, v)| {
                    (
                        k.clone(),
                        ShadowEntry {
                            signature: v.signature,
                            replaces_id: v.replaces_id,
                            restored: v.restored,
                            buttons: v.buttons,
                            expires: now + DEDUPE_SHADOW_TTL,
                        },
                    )
                })
                .collect();
            map.retain(|(dev, _), _| dev.as_str() != device_id);
            entries
        };

        // Merge (insert/overwrite per key, leave others untouched) and
        // prune expired entries for ALL devices — keeps the map tight
        // without a timer, at the cost of one O(n) sweep per disconnect.
        let now = Instant::now();
        shadow.retain(|_, entry| entry.expires > now);
        for (k, v) in collected {
            shadow.insert(k, v);
        }
        cap_device(&mut shadow, device_id);
        drop(shadow);
        drop(map);
    }

    /// Move the live entries whose keys the history evicted into the
    /// shadow.
    ///
    /// The history cap bounds what the API serves, not what was on
    /// screen: an evicted id the phone re-sends must still suppress. Only
    /// the entries worth remembering move — a shown one, or a restored
    /// one; the rest are dropped, because nothing was on screen for them.
    ///
    /// Lock order: live before shadow, both held for the whole move, as
    /// in `on_disconnected`.
    pub(super) fn shelve_live_keys(&self, keys: &[(String, String)]) {
        let now = Instant::now();
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let shelved: Vec<((String, String), ShadowEntry)> = {
            let mut shelved = Vec::new();
            for key in keys {
                let Some(entry) = live.remove(key) else {
                    continue;
                };
                if entry.replaces_id == 0 && !entry.restored {
                    // Never shown and not restored: nothing to remember.
                    continue;
                }
                shelved.push((
                    key.clone(),
                    ShadowEntry {
                        signature: entry.signature,
                        replaces_id: entry.replaces_id,
                        restored: entry.restored,
                        buttons: entry.buttons,
                        expires: now + DEDUPE_SHADOW_TTL,
                    },
                ));
            }
            shelved
        };
        if shelved.is_empty() {
            return;
        }

        let mut devices: Vec<String> = Vec::new();
        for (key, entry) in shelved {
            if !devices.contains(&key.0) {
                devices.push(key.0.clone());
            }
            shadow.insert(key, entry);
        }
        for device in devices {
            cap_device(&mut shadow, &device);
        }
        drop(shadow);
        drop(live);
    }

    /// Number of (device_id, id) keys the live map holds.
    #[cfg(test)]
    pub(super) fn size(&self) -> usize {
        self.live.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Number of (device_id, id) keys the shadow map holds.
    #[cfg(test)]
    pub(super) fn shadow_size(&self) -> usize {
        self.shadow.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// The (device, notification id) whose popup the notification server
    /// knows as `popup_id`, if it is one of ours.
    ///
    /// The live map is searched first, then the shadow (a popup shown
    /// before the phone disconnected is still on screen). Id 0 names no
    /// popup.
    pub(super) fn find_popup(&self, popup_id: u32) -> Option<(String, String)> {
        if popup_id == 0 {
            return None;
        }
        // Lock order: live before shadow, everywhere.
        let live = self.live.read().unwrap_or_else(|e| e.into_inner());
        let shadow = self.shadow.read().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        live.iter()
            .find(|(_, entry)| entry.replaces_id == popup_id)
            .map(|(key, _)| key.clone())
            .or_else(|| {
                shadow
                    .iter()
                    .find(|(_, entry)| entry.replaces_id == popup_id && entry.expires > now)
                    .map(|(key, _)| key.clone())
            })
    }

    /// The popup is not on screen any more. What it showed still counts as
    /// shown: the same again shows nothing, and something else a new popup.
    /// Returns whether it was one of ours.
    pub(super) fn popup_gone(&self, popup_id: u32) -> bool {
        if popup_id == 0 {
            return false;
        }
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let mut ours = false;
        for entry in live.values_mut().filter(|e| e.replaces_id == popup_id) {
            (entry.replaces_id, entry.restored, ours) = (0, true, true);
        }
        for entry in shadow.values_mut().filter(|e| e.replaces_id == popup_id) {
            (entry.replaces_id, entry.restored, ours) = (0, true, true);
        }
        ours
    }

    /// The watch learned which server owns the notification name now
    /// (`None`: none runs). If it is the server the held ids came from,
    /// the ids waiting in `pending` are used again; otherwise every id is
    /// forgotten, as after a server change. Either way the current server
    /// is the one the ids come from from now on.
    pub(super) fn verify_server(&self, current: Option<&str>) {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_some() && server.key.as_deref() == current {
            for (key, popup_id) in pending.drain() {
                // Only an entry still held with no id takes its id back
                // (one cancelled since is gone). An entry re-posted while
                // the server was unconfirmed also has no id: of its two
                // popups, the parked one is the one whose id this server
                // handed out, so it is the one the entry follows.
                if let Some(entry) = live.get_mut(&key) {
                    if entry.replaces_id == 0 && entry.restored {
                        entry.replaces_id = popup_id;
                        entry.restored = false;
                    }
                } else if let Some(entry) = shadow.get_mut(&key) {
                    if entry.replaces_id == 0 && entry.restored {
                        entry.replaces_id = popup_id;
                        entry.restored = false;
                    }
                }
            }
        } else {
            self.forget_locked(&mut live, &mut shadow, &mut pending);
        }
        server.key = current.map(str::to_string);
        server.confirmed = true;
    }

    /// The watch ended: until the next one confirms the server, the ids
    /// wait in `pending`, so nothing uses an id a new server may have
    /// handed to somebody else's popup. What was on screen still counts
    /// as shown.
    pub(super) fn suspend_popups(&self) {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        // A popup answered across this moves its id nowhere: it is
        // recorded with no id (see `record_shown_since`).
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        server.confirmed = false;
        // Only entries the memory still holds keep a waiting id.
        pending.retain(|key, _| live.contains_key(key) || shadow.contains_key(key));
        // The id an entry holds now is newer than one already waiting, and
        // the live entry is newer than the shadow's: the shadow goes first,
        // so the live entry's id is the one left waiting.
        for (key, entry) in shadow
            .iter_mut()
            .filter(|(_, entry)| entry.replaces_id != 0)
        {
            pending.insert(key.clone(), entry.replaces_id);
            entry.replaces_id = 0;
            entry.restored = true;
        }
        for (key, entry) in live.iter_mut().filter(|(_, entry)| entry.replaces_id != 0) {
            pending.insert(key.clone(), entry.replaces_id);
            entry.replaces_id = 0;
            entry.restored = true;
        }
    }

    /// The notification server was replaced by `new` (`None`: the name is
    /// free now): every id is forgotten, and later ones come from `new`.
    pub(super) fn server_replaced(&self, new: Option<&str>) {
        // The forget and the new name happen under the same locks, so no
        // record and no save sees the old server's name with the new
        // server's ids.
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        self.forget_locked(&mut live, &mut shadow, &mut pending);
        server.key = new.map(str::to_string);
    }

    /// A server took the free notification name (D-Bus activation, often
    /// by our own post): nothing held is forgotten, since no server ran to
    /// hand out ids in between, and later ids come from `new`.
    pub(super) fn server_appeared(&self, new: Option<&str>) {
        self.server.lock().unwrap_or_else(|e| e.into_inner()).key = new.map(str::to_string);
    }

    /// The server the held ids came from.
    #[cfg(test)]
    pub(super) fn server(&self) -> Option<String> {
        self.server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .key
            .clone()
    }

    /// Hold the saved popup ids of `server` until the watch confirms it.
    pub(super) fn restore_pending(
        &self,
        server: Option<String>,
        ids: Vec<((String, String), u32)>,
    ) {
        // Only the ids of entries the shadow kept (after its cap) wait.
        let shadow = self.shadow.read().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut label = self.server.lock().unwrap_or_else(|e| e.into_inner());
        pending.extend(ids.into_iter().filter(|(key, _)| shadow.contains_key(key)));
        label.key = server;
        label.confirmed = false;
    }

    /// The popup id waiting in `pending` for `key`, if any.
    #[cfg(test)]
    pub(super) fn pending_popup(&self, key: &(String, String)) -> u32 {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    /// Forget every popup id: the notification server that handed them
    /// out may be gone, and a new one numbers its popups afresh, so an old
    /// id could name somebody else's popup.
    ///
    /// What was on screen is kept as if restored from the saved file (the
    /// state after a daemon restart): an unchanged re-send still shows
    /// nothing, and neither a cancel from the phone nor a desktop
    /// dismissal can reach the popup any more. A new notification server
    /// is treated like a login without a reboot in the 12-08 design.
    #[cfg(test)]
    pub(super) fn forget_popups(&self) {
        // Lock order: live before shadow, both held, so no other writer
        // sees one map changed and the other not.
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.forget_locked(&mut live, &mut shadow, &mut pending);
    }

    /// `forget_popups` with the locks already held.
    fn forget_locked(
        &self,
        live: &mut HashMap<(String, String), DedupeEntry>,
        shadow: &mut HashMap<(String, String), ShadowEntry>,
        pending: &mut HashMap<(String, String), u32>,
    ) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        pending.clear();
        for entry in live.values_mut().filter(|entry| entry.replaces_id != 0) {
            entry.replaces_id = 0;
            entry.restored = true;
        }
        for entry in shadow.values_mut().filter(|entry| entry.replaces_id != 0) {
            entry.replaces_id = 0;
            entry.restored = true;
        }
    }
}

/// What to do with an incoming notification, given what the memory says
/// is on screen.
///
/// The same content suppresses only when something is on screen to
/// suppress: a server id, or an entry restored from the saved file.
/// Other content replaces the popup we have, and posts a new one when we
/// have none.
fn action_for(known: u64, replaces_id: u32, was_seen: bool, signature: u64) -> DesktopAction {
    if known == signature {
        return if replaces_id != 0 || was_seen {
            DesktopAction::Suppress
        } else {
            DesktopAction::Post
        };
    }
    if replaces_id != 0 {
        return DesktopAction::Replace(replaces_id);
    }
    DesktopAction::Post
}

/// A live entry for an id nothing was shown for: the content was tried,
/// no popup came of it.
fn fresh_entry(signature: u64) -> DedupeEntry {
    DedupeEntry {
        signature,
        replaces_id: 0,
        restored: false,
        seen: false,
        buttons: None,
    }
}

/// The live entry a shadow entry describes: the same content, the same
/// server id, the same restored flag.
fn live_entry_of(shadow_entry: &ShadowEntry) -> DedupeEntry {
    DedupeEntry {
        signature: shadow_entry.signature,
        replaces_id: shadow_entry.replaces_id,
        restored: shadow_entry.restored,
        seen: false,
        buttons: shadow_entry.buttons,
    }
}

/// Drop the device's shadow entries past the cap, soonest-expiry first.
///
/// The cap bounds what the memory holds, not what was on screen: a
/// dropped entry only pops up again, because nothing suppresses it any
/// more.
fn cap_device(shadow: &mut HashMap<(String, String), ShadowEntry>, device_id: &str) {
    let mut entries: Vec<(Instant, (String, String))> = shadow
        .iter()
        .filter(|((dev, _), _)| dev.as_str() == device_id)
        .map(|(key, entry)| (entry.expires, key.clone()))
        .collect();
    if entries.len() <= SHADOW_CAP_PER_DEVICE {
        return;
    }
    entries.sort_by_key(|(expires, _)| *expires);
    let excess = entries.len() - SHADOW_CAP_PER_DEVICE;
    for (_, key) in entries.into_iter().take(excess) {
        shadow.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    const DEV: &str = "devabcdef0123456789abcdef0123aaaa";

    /// A stand-in for the plugin's content signature: distinct texts get
    /// distinct values, the same text always gets the same one.
    fn sig(text: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        hasher.finish()
    }

    /// The number of shadow entries one device holds.
    fn shadow_count_for(memory: &ShownMemory, device_id: &str) -> usize {
        memory
            .shadow
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .filter(|(dev, _)| dev == device_id)
            .count()
    }

    /// A notification whose post never landed (no server id) must post
    /// again on an identical re-send: there is no popup on screen to
    /// suppress.
    #[test]
    fn test_unshown_post_is_not_suppressed_live() {
        let memory = ShownMemory::new();
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "first sight of an id must post"
        );
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "a notification that never appeared must post again"
        );
    }

    /// The same, across a disconnect: the shadow carries the entry, and a
    /// shadow entry that never appeared must not suppress either.
    #[test]
    fn test_unshown_post_is_not_suppressed_after_disconnect() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.on_disconnected(DEV);
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "a notification that never appeared must post again after a disconnect"
        );
    }

    /// A notification that DID appear (the server gave us an id) is
    /// suppressed on an identical re-send.
    #[test]
    fn test_shown_post_is_suppressed_live() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "an identical re-send of a shown notification must suppress"
        );
    }

    /// The same, across a disconnect: the shadow carries the server id, so
    /// the resync still suppresses.
    #[test]
    fn test_shown_post_is_suppressed_after_disconnect() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        memory.on_disconnected(DEV);
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "an identical re-send of a shown notification must suppress after a disconnect"
        );
    }

    /// Changed content replaces the popup we already have — but only when
    /// we actually have one.
    #[test]
    fn test_changed_content_replaces_only_what_is_on_screen() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Post,
            "changed content with no server id must post"
        );

        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Replace(42),
            "changed content must replace the popup that is on screen"
        );
    }

    /// A replace that FAILED is not a post: the content on screen did not
    /// change. The memory must keep describing what the user can still
    /// see, and the next identical re-send replaces again instead of
    /// suppressing a popup that was never updated.
    #[test]
    fn test_a_failed_replace_keeps_the_content_that_is_on_screen() {
        let memory = ShownMemory::new();
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        memory.record_shown(DEV, "n1", 42, sig("a"));
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Replace(42),
            "changed content must replace the popup that is on screen"
        );
        // The replace failed: nothing was recorded.
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Replace(42),
            "a replace that did not land must be repeated, not suppressed"
        );
        memory.record_shown(DEV, "n1", 42, sig("b"));
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Suppress,
            "the replace landed: the new content is on screen"
        );
    }

    /// The same across a disconnect: the shadow carries the content that
    /// was on screen, so a replace that failed leaves it alone.
    #[test]
    fn test_a_failed_replace_keeps_the_content_that_was_on_screen_after_a_disconnect() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        memory.on_disconnected(DEV);
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Replace(42),
            "changed content must replace the popup that was on screen"
        );
        // The replace failed: nothing was recorded.
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Replace(42),
            "a replace that did not land must be repeated, not suppressed"
        );
        memory.record_shown(DEV, "n1", 42, sig("b"));
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Suppress,
            "the replace landed: the new content is on screen"
        );
    }

    /// A remembered entry describes what was ON SCREEN. A re-send with
    /// other content must not rewrite that: the memory still has to know
    /// what the user can see, and the content that was on screen must
    /// still suppress.
    #[test]
    fn test_track_does_not_rewrite_what_the_memory_knows() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                server: None,
                entries: vec![shown_store::ShownFileEntry {
                    device_id: DEV.to_string(),
                    id: "n1".to_string(),
                    signature: sig("a"),
                    expires_unix: persist::unix_now() + 3600,
                    popup_id: 0,
                }],
            },
        )
        .expect("write");
        let memory = ShownMemory::new();
        memory.set_path(Some(path));
        memory.load();

        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Post,
            "changed content must post: no popup id was saved, so there is none to replace"
        );
        // The entry is live now, and a live hit must not rewrite it
        // either.
        assert_eq!(
            memory.track(DEV, "n1", sig("c")),
            DesktopAction::Post,
            "changed content must post: there is no popup to replace"
        );
        {
            let live = memory.live.read().unwrap_or_else(|e| e.into_inner());
            let entry = live
                .get(&(DEV.to_string(), "n1".to_string()))
                .expect("the entry must be live");
            assert_eq!(
                entry.signature,
                sig("a"),
                "track must not rewrite the signature of a known entry"
            );
        }
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "the content that was on screen must still suppress"
        );
    }

    /// An entry that was never shown describes no popup, so it suppresses
    /// nothing: the same content posts again, and so does other content.
    #[test]
    fn test_a_never_shown_entry_suppresses_nothing() {
        let memory = ShownMemory::new();
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Post,
            "changed content must post: no popup is on screen"
        );
        assert_eq!(
            memory.track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "nothing was on screen, so nothing may suppress"
        );
    }

    /// A cancel must find the popup even when the entry only lives in
    /// the shadow: an entry the history evicted, or that a disconnect
    /// handed over, still names a popup on screen.
    #[test]
    fn test_a_cancel_finds_a_popup_the_shadow_holds() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        memory.shelve_live_keys(&[(DEV.to_string(), "n1".to_string())]);
        assert_eq!(
            memory.take(DEV, "n1"),
            Some(42),
            "the shelved entry still names a popup on screen"
        );
    }

    /// The same after a disconnect: the handover put the entry in the
    /// shadow, and the popup is still on screen.
    #[test]
    fn test_a_cancel_finds_a_popup_the_shadow_holds_after_a_disconnect() {
        let memory = ShownMemory::new();
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        memory.on_disconnected(DEV);
        assert_eq!(
            memory.take(DEV, "n1"),
            Some(42),
            "the shadow still names a popup on screen"
        );
    }

    /// Only what was on screen enters the shadow. A notification whose
    /// post never landed was never seen, so remembering it is waste:
    /// it must not push a notification that WAS on screen out of the
    /// shadow.
    #[test]
    fn test_only_what_was_on_screen_enters_the_shadow() {
        let memory = ShownMemory::new();
        for i in 0..SHADOW_CAP_PER_DEVICE {
            let id = format!("shown-{i}");
            memory.track(DEV, &id, sig(&id));
            memory.record_shown(DEV, &id, 42, sig(&id));
        }
        memory.on_disconnected(DEV);
        for i in 0..100 {
            let id = format!("unshown-{i}");
            memory.track(DEV, &id, sig(&id));
        }
        memory.on_disconnected(DEV);

        assert_eq!(
            shadow_count_for(&memory, DEV),
            SHADOW_CAP_PER_DEVICE,
            "the shadow must hold only what was on screen"
        );
        for i in 0..SHADOW_CAP_PER_DEVICE {
            let id = format!("shown-{i}");
            assert_eq!(
                memory.track(DEV, &id, sig(&id)),
                DesktopAction::Suppress,
                "a notification that was on screen must still suppress"
            );
        }
    }

    /// An id past the limit is never remembered: it pops up on every
    /// re-send, and a cancel cannot close it.
    #[test]
    fn test_a_too_long_id_is_not_remembered() {
        let memory = ShownMemory::new();
        let too_long = "x".repeat(MAX_REMEMBERED_ID_LEN + 1);
        assert_eq!(
            memory.track(DEV, &too_long, sig("a")),
            DesktopAction::Post,
            "an id past the limit must post"
        );
        assert_eq!(memory.size(), 0, "the id must not be remembered");
        memory.record_shown(DEV, &too_long, 42, sig("a"));
        assert_eq!(
            memory.track(DEV, &too_long, sig("a")),
            DesktopAction::Post,
            "an id past the limit must still post: it was never remembered"
        );
        assert_eq!(memory.size(), 0, "the id must not be remembered");
    }

    /// The shadow must stay bounded across disconnects: a peer that
    /// sends hundreds of unique ids and then disconnects must not grow
    /// the shadow (and so the saved file) without bound.
    #[test]
    fn test_the_shadow_stays_bounded_across_disconnects() {
        let memory = ShownMemory::new();
        for cycle in 0..3 {
            for i in 0..400 {
                let id = format!("n-{cycle}-{i}");
                memory.track(DEV, &id, sig(&id));
                memory.record_shown(DEV, &id, 42, sig(&id));
            }
            memory.on_disconnected(DEV);
            assert!(
                shadow_count_for(&memory, DEV) <= SHADOW_CAP_PER_DEVICE,
                "the shadow of one device must stay bounded (cycle {cycle}, got {})",
                shadow_count_for(&memory, DEV)
            );
        }
    }

    #[test]
    fn a_popup_is_closed_by_the_server_that_showed_it() {
        let memory = ShownMemory::new();
        assert_eq!(memory.closer(0).as_deref(), Some(popup::SERVER));
        memory.verify_server(Some("guid :1.20"));
        let epoch = memory.epoch();
        assert_eq!(memory.closer(epoch).as_deref(), Some(":1.20"));
        memory.suspend_popups();
        assert_eq!(memory.closer(epoch), None);
    }

    /// A restored entry hands a cancel no popup id: its saved id waits
    /// for the watch, and a cancel must not close what may be somebody
    /// else's popup.
    #[test]
    fn test_a_cancel_of_a_restored_entry_closes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("shown.json");
        let before = ShownMemory::new();
        before.set_path(Some(path.clone()));
        before.verify_server(Some("guid :1.20"));
        assert_eq!(before.track(DEV, "n1", sig("a")), DesktopAction::Post);
        before.record_shown(DEV, "n1", 7, sig("a"));
        before.save().expect("save");

        let after = ShownMemory::new();
        after.set_path(Some(path));
        after.load();
        assert_eq!(after.take(DEV, "n1"), Some(0));
    }

    /// It was taken back while it waited for its turn, and there is another.
    #[test]
    fn one_that_is_gone_says_nothing_about_the_next() {
        let memory = ShownMemory::new();
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        memory.record_seen(DEV, "n1", sig("a"), &AtomicBool::new(true));
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        memory.record_seen(DEV, "n1", sig("a"), &AtomicBool::new(false));
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Suppress);
    }

    /// Whose popup it is turns out later: until then a silent one changes
    /// nothing, or the popup would keep the old words.
    #[test]
    fn a_silent_one_leaves_a_popup_that_waits_for_its_server_alone() {
        let memory = ShownMemory::new();
        memory.verify_server(Some("guid :1.20"));
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        memory.record_shown(DEV, "n1", 7, sig("a"));
        memory.suspend_popups();
        memory.record_seen(DEV, "n1", sig("b"), &AtomicBool::new(false));
        memory.verify_server(Some("guid :1.20"));
        assert_eq!(memory.track(DEV, "n1", sig("b")), DesktopAction::Replace(7));
    }

    /// A watch that ends parks the id the entry holds now (the live
    /// entry's), not the shadow's older one.
    #[test]
    fn test_a_watch_end_parks_the_newest_id() {
        let memory = ShownMemory::new();
        memory.verify_server(Some("guid :1.20"));
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        memory.record_shown(DEV, "n1", 7, sig("a"));
        memory.on_disconnected(DEV);
        assert_eq!(memory.track(DEV, "n1", sig("b")), DesktopAction::Replace(7));
        memory.record_shown(DEV, "n1", 8, sig("b"));
        memory.suspend_popups();
        assert_eq!(
            memory.pending_popup(&(DEV.to_string(), "n1".to_string())),
            8
        );
        memory.verify_server(Some("guid :1.20"));
        assert_eq!(
            memory.find_popup(8),
            Some((DEV.to_string(), "n1".to_string()))
        );
    }

    /// An entry the memory let go of (here: dropped from the shadow) keeps
    /// no waiting id at the next watch end.
    #[test]
    fn test_a_dropped_entry_keeps_no_waiting_id() {
        let memory = ShownMemory::new();
        memory.verify_server(Some("guid :1.20"));
        assert_eq!(memory.track(DEV, "n1", sig("a")), DesktopAction::Post);
        memory.record_shown(DEV, "n1", 7, sig("a"));
        memory.on_disconnected(DEV);
        memory.suspend_popups();
        let key = (DEV.to_string(), "n1".to_string());
        assert_eq!(memory.pending_popup(&key), 7);
        memory
            .shadow_map()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        memory.suspend_popups();
        assert_eq!(memory.pending_popup(&key), 0);
    }

    /// A saved entry the per-device cap drops on load leaves no waiting id.
    #[test]
    fn test_a_capped_saved_entry_leaves_no_waiting_id() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("shown.json");
        let now = persist::unix_now();
        let mut entries = vec![shown_store::ShownFileEntry {
            device_id: DEV.to_string(),
            id: "soonest".to_string(),
            signature: 1,
            expires_unix: now + 60,
            popup_id: 5,
        }];
        for n in 0..SHADOW_CAP_PER_DEVICE {
            entries.push(shown_store::ShownFileEntry {
                device_id: DEV.to_string(),
                id: format!("n{n}"),
                signature: 1,
                expires_unix: now + 3600,
                popup_id: 100 + n as u32,
            });
        }
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                server: Some("guid :1.20".to_string()),
                entries,
            },
        )
        .expect("write");
        let memory = ShownMemory::new();
        memory.set_path(Some(path));
        memory.load();
        assert_eq!(
            memory.pending_popup(&(DEV.to_string(), "soonest".to_string())),
            0
        );
        assert_eq!(
            memory.pending_popup(&(DEV.to_string(), "n0".to_string())),
            100
        );
    }
}
