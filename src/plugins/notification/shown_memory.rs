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
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use tracing::warn;

use super::shown_store;

/// Disconnect-surviving dedupe shadow TTL. Finite so a wrong shadow
/// entry self-heals within a day; 24 h specifically to cover overnight
/// suspend without a morning re-dump of unchanged notifications.
/// (Longer: nothing is lost — content-changed still Replace, new still
/// Post, history/SSE re-populate regardless. Shorter: the morning
/// reconnect would re-dump the whole pile.)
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
    /// When `replaces_id != 0` or `restored` is true, this is the
    /// content that is ON SCREEN. Otherwise it is the content last
    /// tried, and it suppresses nothing: there is no popup on screen to
    /// suppress.
    ///
    /// `track()` never changes it; only `record_shown` does, and only
    /// after a post or a replace succeeded.
    pub(super) signature: u64,
    /// The notification server's id for our post (0 = not yet shown: the
    /// freedesktop spec treats replaces_id 0 as "new notification").
    pub(super) replaces_id: u32,
    /// The entry was restored from the saved file rather than posted by
    /// this run: we showed it before a restart, so an identical re-send
    /// must not pop up again.
    pub(super) restored: bool,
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
    /// Server id of our last post (0 = tracked but never shown).
    pub(super) replaces_id: u32,
    /// Same meaning as `DedupeEntry::restored`.
    pub(super) restored: bool,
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
}

impl ShownMemory {
    pub(super) fn new() -> Self {
        Self {
            live: Arc::new(RwLock::new(HashMap::new())),
            shadow: Arc::new(RwLock::new(HashMap::new())),
            path: OnceLock::new(),
            save_lock: Mutex::new(()),
        }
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
    /// An entry's `signature` describes what is ON SCREEN when
    /// `replaces_id != 0` or `restored` is true. Otherwise it is the
    /// content last tried, and it suppresses nothing: there is no popup
    /// on screen to suppress.
    ///
    /// `track()` never changes an existing entry's signature; only
    /// `record_shown` does, after a post or a replace succeeds. A
    /// replace that failed therefore leaves the memory describing what
    /// the user can still see.
    ///
    /// Only what is on screen is suppressed. An identical re-send
    /// suppresses when the earlier post actually appeared (the server gave
    /// us an id) or when the entry was restored from the saved file; a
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
                known.restored,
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

    /// Fill in what a successful post or replace put on screen: the
    /// server's id and the content that is on screen now.
    ///
    /// The signature changes here and nowhere else, so an entry's
    /// signature is always the content the user can see.
    pub(super) fn record_shown(&self, device_id: &str, id: &str, replaces_id: u32, signature: u64) {
        let key = (device_id.to_string(), id.to_string());
        if let Some(entry) = self
            .live
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&key)
        {
            entry.signature = signature;
            entry.replaces_id = replaces_id;
            entry.restored = false;
        }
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
        match (live_id, shadow_id) {
            (Some(live_id), Some(shadow_id)) => {
                Some(if live_id != 0 { live_id } else { shadow_id })
            }
            (Some(live_id), None) => Some(live_id),
            (None, Some(shadow_id)) => Some(shadow_id),
            (None, None) => None,
        }
    }

    /// Forget a notification completely (the desktop-dismiss path): drop
    /// the live and the shadow entry, so a future identical notification
    /// posts fresh instead of suppressing.
    pub(super) fn forget(&self, device_id: &str, id: &str) {
        let _ = self.take(device_id, id);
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
    /// Lock order: live before shadow, everywhere. Here the live guard
    /// is dropped before the shadow is taken: taking the shadow inside
    /// the live guard would be a fourth nesting level, and the lock-order
    /// rule forbids it.
    pub(super) fn on_disconnected(&self, device_id: &str) {
        let collected: Vec<((String, String), ShadowEntry)> = {
            let mut map = self.live.write().unwrap_or_else(|e| e.into_inner());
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
        {
            let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            shadow.retain(|_, entry| entry.expires > now);
            for (k, v) in collected {
                shadow.insert(k, v);
            }
            cap_device(&mut shadow, device_id);
        }
    }

    /// Move the live entries whose keys the history evicted into the
    /// shadow.
    ///
    /// The history cap bounds what the API serves, not what was on
    /// screen: an evicted id the phone re-sends must still suppress. Only
    /// the entries worth remembering move — a shown one, or a restored
    /// one; the rest are dropped, because nothing was on screen for them.
    ///
    /// Lock order: live → drop live → shadow (alone), as in
    /// `on_disconnected`.
    pub(super) fn shelve_live_keys(&self, keys: &[(String, String)]) {
        let now = Instant::now();
        let shelved: Vec<((String, String), ShadowEntry)> = {
            let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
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
                        expires: now + DEDUPE_SHADOW_TTL,
                    },
                ));
            }
            shelved
        };
        if shelved.is_empty() {
            return;
        }

        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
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

    /// Load the memory that a previous run saved.
    ///
    /// A file we cannot use is not fatal: the memory starts empty and the
    /// daemon keeps working, with one warning that names the path and the
    /// reason. An entry that expires impossibly far ahead is clamped to
    /// the shadow TTL, not skipped — the clock may have stepped back
    /// between the save and the load, and dropping the memory then would
    /// pop every notification the phone still holds.
    pub(super) fn load(&self) {
        let Some(path) = self.path() else {
            return;
        };
        let file = match shown_store::read_shown_file(&path) {
            Ok(Some(file)) => file,
            Ok(None) => return,
            Err(reason) => {
                warn!(
                    path = %path.display(),
                    reason = %reason,
                    "Ignoring the saved shown-notification memory"
                );
                return;
            }
        };
        self.restore(file);
    }

    /// Put the entries of a saved file into the shadow.
    ///
    /// The peer wrote the file, so it is the peer that decides how much
    /// of it the memory takes: an id past the limit is not remembered,
    /// and each device's entries are capped.
    fn restore(&self, file: shown_store::ShownFile) {
        let now_unix = unix_now();
        let now = Instant::now();
        let mut devices: Vec<String> = Vec::new();
        {
            let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
            for entry in file.entries {
                if entry.expires_unix <= now_unix {
                    // Already forgotten.
                    continue;
                }
                if entry.id.len() > MAX_REMEMBERED_ID_LEN {
                    // The peer controls the id: a longer one is never
                    // remembered.
                    continue;
                }
                // Clamp, so a clock stepped back between save and load
                // keeps the memory and the expiry cannot overflow the
                // monotonic clock.
                let remaining = (entry.expires_unix - now_unix).min(DEDUPE_SHADOW_TTL.as_secs());
                if !devices.contains(&entry.device_id) {
                    devices.push(entry.device_id.clone());
                }
                shadow.insert(
                    (entry.device_id, entry.id),
                    ShadowEntry {
                        signature: entry.signature,
                        // The popup id is deliberately not saved: the file
                        // must never be able to close an arbitrary popup
                        // on the user's notification server.
                        replaces_id: 0,
                        restored: true,
                        expires: now + Duration::from_secs(remaining),
                    },
                );
            }
        }
        // The peer wrote the file: cap what it put in, per device.
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        for device in &devices {
            cap_device(&mut shadow, device);
        }
    }

    /// Persist the memory, so the next start knows what we already showed.
    ///
    /// Only what was on screen is worth remembering: an entry whose post
    /// never landed must be posted again after a restart, not suppressed.
    ///
    /// The file lives in `$XDG_RUNTIME_DIR`, a tmpfs, so the write and
    /// the fsync touch no disk and the call does not stall the runtime
    /// the way disk I/O would.
    pub(super) fn save(&self) -> std::io::Result<()> {
        let Some(path) = self.path() else {
            return Ok(());
        };
        // One writer at a time: the bytes and the rename that publishes
        // them must not interleave with another write's.
        let _guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());

        let now_unix = unix_now();
        let now = Instant::now();
        let mut entries: HashMap<(String, String), shown_store::ShownFileEntry> = HashMap::new();

        // The live map first: on a duplicate key the live entry wins,
        // because it is the one this run actually knows about.
        {
            let live = self.live.read().unwrap_or_else(|e| e.into_inner());
            for ((device_id, id), entry) in live.iter() {
                if entry.replaces_id == 0 && !entry.restored {
                    // Never shown and not restored: nothing to remember.
                    // A restored entry is kept, so it survives a second
                    // restart.
                    continue;
                }
                if id.len() > MAX_REMEMBERED_ID_LEN {
                    // The peer controls the id and the file must stay
                    // bounded: a longer id is not remembered, so it only
                    // pops up again after a restart.
                    continue;
                }
                entries.insert(
                    (device_id.clone(), id.clone()),
                    shown_store::ShownFileEntry {
                        device_id: device_id.clone(),
                        id: id.clone(),
                        signature: entry.signature,
                        expires_unix: now_unix + DEDUPE_SHADOW_TTL.as_secs(),
                    },
                );
            }
        }
        {
            let shadow = self.shadow.read().unwrap_or_else(|e| e.into_inner());
            for ((device_id, id), entry) in shadow.iter() {
                if entry.replaces_id == 0 && !entry.restored {
                    continue;
                }
                if entry.expires <= now {
                    // Already forgotten.
                    continue;
                }
                if id.len() > MAX_REMEMBERED_ID_LEN {
                    // The peer controls the id and the file must stay
                    // bounded: a longer id is not remembered, so it only
                    // pops up again after a restart.
                    continue;
                }
                entries
                    .entry((device_id.clone(), id.clone()))
                    .or_insert_with(|| shown_store::ShownFileEntry {
                        device_id: device_id.clone(),
                        id: id.clone(),
                        signature: entry.signature,
                        expires_unix: now_unix + entry.expires.duration_since(now).as_secs(),
                    });
            }
        }

        let mut entries: Vec<shown_store::ShownFileEntry> = entries.into_values().collect();
        cap_saved(&mut entries);

        let file = shown_store::ShownFile {
            version: shown_store::SHOWN_FILE_VERSION,
            entries,
        };
        shown_store::write_shown_file(&path, &file)
    }
}

/// Drop the entries past the cap, per device, keeping the ones that are
/// forgotten last.
///
/// The file holds the live map and the shadow together, and the peer
/// controls how many ids it sends: the file must stay bounded per
/// device.
fn cap_saved(entries: &mut Vec<shown_store::ShownFileEntry>) {
    // Newest expiry first, so the entries that go are the ones that are
    // forgotten soonest.
    entries.sort_by(|a, b| {
        a.device_id
            .cmp(&b.device_id)
            .then(b.expires_unix.cmp(&a.expires_unix))
    });
    let mut kept: HashMap<String, usize> = HashMap::new();
    entries.retain(|entry| {
        let count = kept.entry(entry.device_id.clone()).or_insert(0);
        *count += 1;
        *count <= SHADOW_CAP_PER_DEVICE
    });
}

/// What to do with an incoming notification, given what the memory says
/// is on screen.
///
/// The same content suppresses only when something is on screen to
/// suppress: a server id, or an entry restored from the saved file.
/// Other content replaces the popup we have, and posts a new one when we
/// have none.
fn action_for(on_screen: u64, replaces_id: u32, restored: bool, signature: u64) -> DesktopAction {
    if on_screen == signature {
        return if replaces_id != 0 || restored {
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
    }
}

/// The live entry a shadow entry describes: the same content, the same
/// server id, the same restored flag.
fn live_entry_of(shadow_entry: &ShadowEntry) -> DedupeEntry {
    DedupeEntry {
        signature: shadow_entry.signature,
        replaces_id: shadow_entry.replaces_id,
        restored: shadow_entry.restored,
    }
}

/// The current unix time in seconds.
fn unix_now() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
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

    /// The saved file must hold the content that was ON SCREEN, not the
    /// content of a replace that failed.
    #[test]
    fn test_the_saved_file_holds_the_content_that_was_on_screen() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let memory = ShownMemory::new();
        memory.set_path(Some(path.clone()));
        memory.track(DEV, "n1", sig("a"));
        memory.record_shown(DEV, "n1", 42, sig("a"));
        // A replace that fails: nothing is recorded.
        assert_eq!(
            memory.track(DEV, "n1", sig("b")),
            DesktopAction::Replace(42),
            "changed content must replace the popup that is on screen"
        );
        memory.save().expect("save");

        let other = ShownMemory::new();
        other.set_path(Some(path));
        other.load();
        assert_eq!(other.shadow_size(), 1, "the shown entry must be remembered");
        {
            let shadow = other.shadow.read().unwrap_or_else(|e| e.into_inner());
            let entry = shadow
                .get(&(DEV.to_string(), "n1".to_string()))
                .expect("the entry must be in the shadow");
            assert_eq!(
                entry.signature,
                sig("a"),
                "the file must hold the content that was on screen"
            );
        }
        assert_eq!(
            other.track(DEV, "n1", sig("b")),
            DesktopAction::Post,
            "the remembered content is the old one, so the changed one posts"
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
                entries: vec![shown_store::ShownFileEntry {
                    device_id: DEV.to_string(),
                    id: "n1".to_string(),
                    signature: sig("a"),
                    expires_unix: unix_now() + 3600,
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

    /// The saved file must stay bounded per device: the live map and
    /// the shadow together must not write more than the cap.
    #[test]
    fn test_the_saved_file_is_bounded_per_device() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let memory = ShownMemory::new();
        memory.set_path(Some(path.clone()));
        for i in 0..SHADOW_CAP_PER_DEVICE {
            let id = format!("shown-{i}");
            memory.track(DEV, &id, sig(&id));
            memory.record_shown(DEV, &id, 42, sig(&id));
        }
        memory.on_disconnected(DEV);
        for i in 0..100 {
            let id = format!("live-{i}");
            memory.track(DEV, &id, sig(&id));
            memory.record_shown(DEV, &id, 42, sig(&id));
        }
        memory.save().expect("save");

        let file = shown_store::read_shown_file(&path)
            .expect("read must not fail")
            .expect("the file must be there");
        assert_eq!(
            file.entries.len(),
            SHADOW_CAP_PER_DEVICE,
            "the file must hold at most the cap for one device"
        );
    }

    /// A file that holds more than the cap must not fill the shadow with
    /// more than the cap: the peer controls the file's size.
    #[test]
    fn test_a_file_with_too_many_entries_is_capped_on_load() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let entries: Vec<shown_store::ShownFileEntry> = (0..SHADOW_CAP_PER_DEVICE + 100)
            .map(|i| {
                let id = format!("n{i}");
                shown_store::ShownFileEntry {
                    device_id: DEV.to_string(),
                    id: id.clone(),
                    signature: sig(&id),
                    expires_unix: unix_now() + 3600,
                }
            })
            .collect();
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                entries,
            },
        )
        .expect("write");

        let memory = ShownMemory::new();
        memory.set_path(Some(path));
        memory.load();
        assert_eq!(
            memory.shadow_size(),
            SHADOW_CAP_PER_DEVICE,
            "the shadow must be capped per device"
        );
    }

    /// An id past the limit is not remembered at all: the peer controls
    /// the id, so a file that names one must not fill the memory with it.
    #[test]
    fn test_a_too_long_id_is_not_loaded() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let too_long = "x".repeat(MAX_REMEMBERED_ID_LEN + 1);
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                entries: vec![shown_store::ShownFileEntry {
                    device_id: DEV.to_string(),
                    id: too_long,
                    signature: sig("a"),
                    expires_unix: unix_now() + 3600,
                }],
            },
        )
        .expect("write");

        let memory = ShownMemory::new();
        memory.set_path(Some(path));
        memory.load();
        assert_eq!(
            memory.shadow_size(),
            0,
            "an id past the limit must not be loaded"
        );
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

    /// The saved file must stay bounded: the peer controls the id, so an
    /// id past the limit is not written. Such an id only pops up again
    /// after a restart.
    #[test]
    fn test_a_too_long_id_is_not_saved() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let memory = ShownMemory::new();
        memory.set_path(Some(path.clone()));

        let too_long = "x".repeat(MAX_REMEMBERED_ID_LEN + 1);
        let at_the_limit = "y".repeat(MAX_REMEMBERED_ID_LEN);
        memory.track(DEV, &too_long, sig("a"));
        memory.record_shown(DEV, &too_long, 42, sig("a"));
        memory.track(DEV, &at_the_limit, sig("a"));
        memory.record_shown(DEV, &at_the_limit, 42, sig("a"));
        memory.save().expect("save");

        let file = shown_store::read_shown_file(&path)
            .expect("read must not fail")
            .expect("the file must be there");
        assert!(
            file.entries
                .iter()
                .all(|entry| entry.id.len() <= MAX_REMEMBERED_ID_LEN),
            "no id past the limit may be saved"
        );
        assert!(
            file.entries.iter().any(|entry| entry.id == at_the_limit),
            "an id at the limit must be saved"
        );
        assert!(
            file.entries.iter().all(|entry| entry.id != too_long),
            "the id past the limit must not be saved"
        );
    }
}
