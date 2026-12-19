//! Saving and loading the shown-notification memory
//!
//! Single Responsibility: Write the memory to the file and read it
//! back, so a restart does not pop what the user already saw.
//!
//! The file holds a content hash and an expiry per (device, id), never
//! the content itself. It also holds the popup ids with the notification
//! server that handed them out; a restart uses them only once the watch
//! has seen that same server still owning the notification name.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tracing::warn;

use super::{
    cap_device, ShadowEntry, ShownMemory, DEDUPE_SHADOW_TTL, MAX_REMEMBERED_ID_LEN,
    SHADOW_CAP_PER_DEVICE,
};
use crate::plugins::notification::shown_store;

impl ShownMemory {
    /// Load the memory that a previous run saved.
    ///
    /// A file we cannot use is not fatal: the memory starts empty and the
    /// daemon keeps working, with one warning that names the path and the
    /// reason. An entry that expires impossibly far ahead is clamped to
    /// the shadow TTL, not skipped — the clock may have stepped back
    /// between the save and the load, and dropping the memory then would
    /// pop every notification the phone still holds.
    pub(in crate::plugins::notification) fn load(&self) {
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

    /// Persist the memory, so the next start knows what we already showed.
    ///
    /// Only what was on screen is worth remembering: an entry whose post
    /// never landed must be posted again after a restart, not suppressed.
    ///
    /// The file lives in `$XDG_RUNTIME_DIR`, a tmpfs, so the write costs
    /// a syscall or two and never touches a disk. The memory has to
    /// survive the process, not a power loss: a tmpfs is emptied by a
    /// reboot anyway.
    pub(in crate::plugins::notification) fn save(&self) -> std::io::Result<()> {
        let Some(path) = self.path() else {
            return Ok(());
        };
        // One writer at a time: the bytes and the rename that publishes
        // them must not interleave with another write's.
        let _guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());

        let now_unix = unix_now();
        let (mut entries, server) = self.saved_entries(now_unix);
        cap_saved(&mut entries);

        let file = shown_store::ShownFile {
            version: shown_store::SHOWN_FILE_VERSION,
            server,
            entries,
        };
        shown_store::write_shown_file(&path, &file)
    }

    /// Persist the memory, and say so when it did not work.
    ///
    /// The path is in the warning: the file is the only trace the memory
    /// leaves, and an operator who cannot see which file failed cannot
    /// look at it.
    pub(in crate::plugins::notification) fn save_logged(&self) {
        let path = self.path();
        if let Err(error) = self.save() {
            let path = path.unwrap_or_default();
            warn!(
                event = "notification_memory_save_failed",
                path = %path.display(),
                error = %error,
                "Failed to save the shown-notification memory"
            );
        }
    }

    /// The entries to write: the live map and the shadow together.
    ///
    /// The live map comes first: on a duplicate key the live entry wins,
    /// because it is the one this run actually knows about.
    ///
    /// The entries and the server they name are read under the same locks
    /// (live, shadow, pending, server, in that order), so the file never
    /// pairs one server's popup ids with another server's name.
    fn saved_entries(&self, now_unix: u64) -> (Vec<shown_store::ShownFileEntry>, Option<String>) {
        let live = self.live.read().unwrap_or_else(|e| e.into_inner());
        let shadow = self.shadow.read().unwrap_or_else(|e| e.into_inner());
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries: HashMap<(String, String), shown_store::ShownFileEntry> = HashMap::new();
        for entry in live_entries(&live, &pending, now_unix) {
            entries.insert((entry.device_id.clone(), entry.id.clone()), entry);
        }
        for entry in shadow_entries(&shadow, &pending, now_unix) {
            entries
                .entry((entry.device_id.clone(), entry.id.clone()))
                .or_insert(entry);
        }
        (entries.into_values().collect(), server.key.clone())
    }
}

/// The popup ids waiting for the watch, by (device, notification id).
type Pending = HashMap<(String, String), u32>;

/// The live map's entries worth remembering.
///
/// A restored entry is kept, so it survives a second restart.
fn live_entries(
    live: &HashMap<(String, String), super::DedupeEntry>,
    pending: &Pending,
    now_unix: u64,
) -> Vec<shown_store::ShownFileEntry> {
    live.iter()
        .filter(|((_, _), entry)| entry.replaces_id != 0 || entry.restored)
        .filter(|((_, id), _)| id.len() <= MAX_REMEMBERED_ID_LEN)
        .map(|((device_id, id), entry)| shown_store::ShownFileEntry {
            device_id: device_id.clone(),
            id: id.clone(),
            signature: entry.signature,
            expires_unix: now_unix + DEDUPE_SHADOW_TTL.as_secs(),
            popup_id: saved_popup_id(pending, device_id, id, entry.replaces_id),
        })
        .collect()
}

/// The shadow's entries worth remembering, that have not expired.
fn shadow_entries(
    shadow: &HashMap<(String, String), ShadowEntry>,
    pending: &Pending,
    now_unix: u64,
) -> Vec<shown_store::ShownFileEntry> {
    let now = Instant::now();
    shadow
        .iter()
        .filter(|((_, _), entry)| entry.replaces_id != 0 || entry.restored)
        .filter(|((_, id), _)| id.len() <= MAX_REMEMBERED_ID_LEN)
        .filter(|(_, entry)| entry.expires > now)
        .map(|((device_id, id), entry)| shown_store::ShownFileEntry {
            device_id: device_id.clone(),
            id: id.clone(),
            signature: entry.signature,
            expires_unix: now_unix + entry.expires.duration_since(now).as_secs(),
            popup_id: saved_popup_id(pending, device_id, id, entry.replaces_id),
        })
        .collect()
}

/// The popup id to save for an entry: the one in use, else one waiting
/// for the watch to confirm its server.
fn saved_popup_id(pending: &Pending, device_id: &str, id: &str, replaces_id: u32) -> u32 {
    if replaces_id != 0 {
        return replaces_id;
    }
    pending
        .get(&(device_id.to_string(), id.to_string()))
        .copied()
        .unwrap_or(0)
}

impl ShownMemory {
    /// Put the entries of a saved file into the shadow.
    ///
    /// This daemon wrote the file, into an owner-only folder, but the
    /// ids in it came from the phones: an id past the limit is not
    /// remembered, and each device's entries are capped, as they are
    /// when they first arrive.
    fn restore(&self, file: shown_store::ShownFile) {
        let now_unix = unix_now();
        let now = Instant::now();
        let mut devices: Vec<String> = Vec::new();
        let mut restored_ids: Vec<((String, String), u32)> = Vec::new();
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
                if entry.popup_id != 0 {
                    restored_ids
                        .push(((entry.device_id.clone(), entry.id.clone()), entry.popup_id));
                }
                shadow.insert(
                    (entry.device_id, entry.id),
                    ShadowEntry {
                        signature: entry.signature,
                        // The saved popup id waits in `pending` until the
                        // watch sees the server that handed it out still
                        // owning the name: an id from another server could
                        // close somebody else's popup.
                        replaces_id: 0,
                        restored: true,
                        buttons: None,
                        away: true,
                        expires: now + Duration::from_secs(remaining),
                    },
                );
            }
        }
        // The ids came from the phones: cap them per device.
        let mut shadow = self.shadow.write().unwrap_or_else(|e| e.into_inner());
        for device in &devices {
            cap_device(&mut shadow, device);
        }
        drop(shadow);
        self.restore_pending(file.server, restored_ids);
    }
}

/// The current unix time in seconds.
pub(super) fn unix_now() -> u64 {
    jiff::Timestamp::now().as_second().max(0) as u64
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::super::DesktopAction;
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

    /// The saved file must hold only what the shadow may hold: an
    /// expired entry is forgotten, and an id past the limit is never
    /// remembered. Both rules are also enforced where the entries come
    /// from — `track()` refuses a long id, and a disconnect drops what
    /// was never shown — so this pins the last line of defence.
    #[test]
    fn test_the_saved_file_holds_only_what_the_shadow_may_hold() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let memory = ShownMemory::new();
        memory.set_path(Some(path.clone()));
        {
            let mut shadow = memory.shadow.write().unwrap_or_else(|e| e.into_inner());
            shadow.insert(
                (DEV.to_string(), "expired".to_string()),
                ShadowEntry {
                    signature: sig("a"),
                    replaces_id: 42,
                    restored: false,
                    buttons: None,
                    away: false,
                    expires: Instant::now() - Duration::from_secs(1),
                },
            );
            shadow.insert(
                (DEV.to_string(), "x".repeat(MAX_REMEMBERED_ID_LEN + 1)),
                ShadowEntry {
                    signature: sig("a"),
                    replaces_id: 42,
                    restored: false,
                    buttons: None,
                    away: false,
                    expires: Instant::now() + DEDUPE_SHADOW_TTL,
                },
            );
        }
        memory.save().expect("save");

        let file = shown_store::read_shown_file(&path)
            .expect("read must not fail")
            .expect("the file must be there");
        assert!(
            file.entries.is_empty(),
            "an expired entry and an id past the limit must not be saved: {:?}",
            file.entries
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

    /// What went away on the phone while the daemon was not running.
    #[test]
    fn test_a_popup_from_before_a_restart_is_known_as_not_sent_again() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let before = ShownMemory::new();
        before.set_path(Some(path.clone()));
        before.server.lock().expect("lock").key = Some("server".to_string());
        for (id, popup_id) in [("gone", 41), ("there", 42)] {
            before.track(DEV, id, sig(id));
            before.record_shown(DEV, id, popup_id, sig(id));
        }
        before.save().expect("save");

        let after = ShownMemory::new();
        after.set_path(Some(path));
        after.load();
        after.track(DEV, "there", sig("there"));
        assert!(
            after.take_not_sent_again(DEV).is_empty(),
            "nobody knows yet whose popups they are"
        );
        after.verify_server(Some("server"));
        assert_eq!(after.take_not_sent_again(DEV), [41]);
        assert!(after.take_not_sent_again(DEV).is_empty());
        assert!(after.take_not_sent_again("another").is_empty());
        assert_eq!(after.take_all(DEV), [42]);
    }

    /// Past the history's cap it is shelved, but the phone has it still.
    #[test]
    fn test_a_shelved_one_counts_as_sent_until_the_next_disconnection() {
        let memory = ShownMemory::new();
        memory.track(DEV, "old", sig("old"));
        memory.record_shown(DEV, "old", 41, sig("old"));
        memory.shelve_live_keys(&[(DEV.to_string(), "old".to_string())]);
        assert!(memory.take_not_sent_again(DEV).is_empty());
        memory.on_disconnected("another");
        assert!(memory.take_not_sent_again(DEV).is_empty());
        memory.on_disconnected(DEV);
        assert_eq!(memory.take_not_sent_again(DEV), [41]);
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
                    popup_id: 0,
                }
            })
            .collect();
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                server: None,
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
                server: None,
                entries: vec![shown_store::ShownFileEntry {
                    device_id: DEV.to_string(),
                    id: too_long,
                    signature: sig("a"),
                    expires_unix: unix_now() + 3600,
                    popup_id: 0,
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
}
