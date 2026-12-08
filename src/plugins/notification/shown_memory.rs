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
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Disconnect-surviving dedupe shadow TTL. Finite so a wrong shadow
/// entry self-heals within a day; 24 h specifically to cover overnight
/// suspend without a morning re-dump of unchanged notifications.
/// (Longer: nothing is lost — content-changed still Replace, new still
/// Post, history/SSE re-populate regardless. Shorter: the morning
/// reconnect would re-dump the whole pile.)
pub(super) const DEDUPE_SHADOW_TTL: Duration = Duration::from_secs(24 * 3600);

/// The last desktop post for one (device, notification id).
#[derive(Debug, Clone, Copy)]
pub(super) struct DedupeEntry {
    /// Hash of (app_name, title, text) — what the user would see.
    pub(super) signature: u64,
    /// The notification server's id for our post (0 = not yet shown: the
    /// freedesktop spec treats replaces_id 0 as "new notification").
    pub(super) replaces_id: u32,
}

/// A ghost of a past desktop post that survives `on_disconnected`. No
/// servable content — a content hash and the last server id, with a
/// TTL so a wrong entry self-heals. Populated from the live dedupe map
/// at disconnect, consulted on a live-map miss during reconnect.
#[derive(Debug, Clone, Copy)]
pub(super) struct ShadowEntry {
    /// Same content signature as `DedupeEntry::signature`.
    pub(super) signature: u64,
    /// Server id of our last post (0 = tracked but never shown).
    pub(super) replaces_id: u32,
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
}

impl ShownMemory {
    pub(super) fn new() -> Self {
        Self {
            live: Arc::new(RwLock::new(HashMap::new())),
            shadow: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// The shadow map itself. Only a test needs it: it seeds an
    /// already-expired entry directly, which no public path can produce.
    #[cfg(test)]
    pub(super) fn shadow_map(&self) -> &Arc<RwLock<HashMap<(String, String), ShadowEntry>>> {
        &self.shadow
    }

    /// Decide the desktop action for an incoming (non-cancel) notification
    /// and track it. The map records INTENT (replaces_id 0 until a show
    /// succeeds and fills it in), so a failed or headless show simply keeps
    /// the last decision — consistent, never a double-post.
    ///
    /// On a live-map miss, consult the disconnect-surviving shadow so a
    /// reconnect resync (which Android re-sends as a full list) suppresses
    /// unchanged notifications and replaces changed ones via the saved
    /// server id. Shadow restoration always re-populates the live map so
    /// subsequent re-sends hit the live path; expired entries are pruned
    /// when encountered.
    pub(super) fn track(&self, device_id: &str, id: &str, signature: u64) -> DesktopAction {
        let key = (device_id.to_string(), id.to_string());
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());

        if let Some(entry) = live.get(&key) {
            if entry.signature == signature {
                return DesktopAction::Suppress;
            }
            let replaces_id = entry.replaces_id;
            live.insert(
                key,
                DedupeEntry {
                    signature,
                    replaces_id,
                },
            );
            return DesktopAction::Replace(replaces_id);
        }

        // Live-map miss: consult the shadow. An expired entry is removed
        // when encountered (TTL is the self-heal guarantee).
        let now = Instant::now();
        let shadow_hit = match shadow.get(&key).cloned() {
            Some(entry) if entry.expires <= now => {
                shadow.remove(&key);
                None
            }
            other => other,
        };

        match shadow_hit {
            Some(shadow_entry) if shadow_entry.signature == signature => {
                live.insert(
                    key,
                    DedupeEntry {
                        signature: shadow_entry.signature,
                        replaces_id: shadow_entry.replaces_id,
                    },
                );
                DesktopAction::Suppress
            }
            Some(shadow_entry) if shadow_entry.replaces_id != 0 => {
                let replaces_id = shadow_entry.replaces_id;
                live.insert(
                    key,
                    DedupeEntry {
                        signature,
                        replaces_id,
                    },
                );
                DesktopAction::Replace(replaces_id)
            }
            Some(_) => {
                // Tracked but never shown (headless/failed post): restore
                // and Post so the next show attempt re-establishes a live
                // server id.
                live.insert(
                    key,
                    DedupeEntry {
                        signature,
                        replaces_id: 0,
                    },
                );
                DesktopAction::Post
            }
            None => {
                live.insert(
                    key,
                    DedupeEntry {
                        signature,
                        replaces_id: 0,
                    },
                );
                DesktopAction::Post
            }
        }
    }

    /// Fill in the server id after a successful post/replace.
    pub(super) fn record_shown(&self, device_id: &str, id: &str, replaces_id: u32) {
        let key = (device_id.to_string(), id.to_string());
        if let Some(entry) = self
            .live
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&key)
        {
            entry.replaces_id = replaces_id;
        }
    }

    /// Drop the dedupe entry for a cancelled notification, returning the
    /// server id to close, if any. Also drops the shadow entry: cancel
    /// and dismiss must forget the notification completely across
    /// disconnects (a future identical notification posts fresh).
    pub(super) fn take(&self, device_id: &str, id: &str) -> Option<u32> {
        let key = (device_id.to_string(), id.to_string());
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        let replaces_id = live.remove(&key).map(|entry| entry.replaces_id);
        shadow.remove(&key);
        replaces_id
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
    /// Lock order: live → drop live → shadow (alone). Taking the shadow
    /// inside the live guard would be a fourth nesting level; the
    /// lock-order rule forbids it here.
    pub(super) fn on_disconnected(&self, device_id: &str) {
        let collected: Vec<((String, String), ShadowEntry)> = {
            let mut map = self.live.write().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let entries: Vec<_> = map
                .iter()
                .filter(|((dev, _), _)| dev.as_str() == device_id)
                .map(|(k, v)| {
                    (
                        k.clone(),
                        ShadowEntry {
                            signature: v.signature,
                            replaces_id: v.replaces_id,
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
        }
    }

    /// Drop the live entries whose keys the history evicted. The shadow
    /// is left alone: it is the disconnect-time ghost, and the history cap
    /// says nothing about it.
    pub(super) fn remove_live_keys(&self, keys: &[(String, String)]) {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        for key in keys {
            live.remove(key);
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
}
