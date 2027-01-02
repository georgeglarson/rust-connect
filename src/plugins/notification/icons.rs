//! Notification icon cache
//!
//! Single Responsibility: keep the notification icons a device sent, in a
//! bounded directory per device, and serve the ones that are still there.
//!
//! The cache owns three things: where the icon files live, the per-device
//! LRU that decides which of them survive the cap, and the cap itself.
//! Nothing here transfers a payload — the plugin does that and hands the
//! cache the path it wrote.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;

/// What the name of an icon that is not all here ends with.
pub(super) const PART: &str = ".part";

/// The cached notification icons: the files under `root`, plus the LRU
/// that decides which of them survive the per-device cap. A clone is the
/// same cache.
#[derive(Clone)]
pub(super) struct IconCache {
    root: PathBuf,
    lru: Arc<RwLock<HashMap<String, VecDeque<String>>>>,
    max_per_device: usize,
}

impl IconCache {
    pub(super) fn new(root: PathBuf, max_per_device: usize) -> Self {
        Self {
            root,
            lru: Arc::new(RwLock::new(HashMap::new())),
            max_per_device,
        }
    }

    /// Point the cache at another directory, keeping the LRU state.
    pub(super) fn with_root(mut self, root: PathBuf) -> Self {
        self.root = root;
        self
    }

    /// Change how many icons one device may keep.
    #[cfg(test)]
    pub(super) fn with_max_per_device(mut self, max_per_device: usize) -> Self {
        self.max_per_device = max_per_device;
        self
    }

    pub(super) fn valid_icon_hash(hash: &str) -> bool {
        hash.len() == 32 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    pub(super) fn valid_device_component(device_id: &str) -> bool {
        (32..=38).contains(&device_id.len())
            && device_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }

    pub(super) fn icon_path_unchecked(&self, device_id: &str, hash: &str) -> PathBuf {
        self.root.join(device_id).join(hash.to_ascii_lowercase())
    }

    pub(super) fn is_regular_icon(path: &Path) -> bool {
        std::fs::symlink_metadata(path)
            .map(|metadata| metadata.file_type().is_file())
            .unwrap_or(false)
    }

    /// Resolve a cached icon without trusting URL path components supplied by
    /// the caller. The API handler serves only paths admitted here.
    pub(super) fn icon_path(&self, device_id: &str, hash: &str) -> Option<PathBuf> {
        if !Self::valid_device_component(device_id) || !Self::valid_icon_hash(hash) {
            return None;
        }
        let path = self.icon_path_unchecked(device_id, hash);
        Self::is_regular_icon(&path).then_some(path)
    }

    pub(super) fn record(&self, device_id: &str, hash: &str) {
        let normalized = hash.to_ascii_lowercase();
        let evicted = {
            let mut all = self.lru.write().unwrap_or_else(|e| e.into_inner());
            let queue = all.entry(device_id.to_string()).or_default();
            queue.retain(|entry| entry != &normalized);
            queue.push_back(normalized);
            let mut evicted = Vec::new();
            while queue.len() > self.max_per_device {
                if let Some(oldest) = queue.pop_front() {
                    evicted.push(oldest);
                }
            }
            evicted
        };
        for oldest in evicted {
            let _ = std::fs::remove_file(self.icon_path_unchecked(device_id, &oldest));
        }
    }

    /// Restore and enforce the per-device disk cap at startup. Modification
    /// order is the persisted LRU approximation; symlinks and malformed names
    /// are never admitted or served.
    pub(super) fn load_existing(&self) {
        let Ok(device_dirs) = std::fs::read_dir(&self.root) else {
            return;
        };
        for device_dir in device_dirs.flatten() {
            let device_id = device_dir.file_name().to_string_lossy().into_owned();
            if !Self::valid_device_component(&device_id)
                || !device_dir.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let Ok(files) = std::fs::read_dir(device_dir.path()) else {
                continue;
            };
            let mut icons: Vec<(std::time::SystemTime, String)> = files
                .flatten()
                .filter_map(|entry| {
                    let hash = entry.file_name().to_string_lossy().into_owned();
                    // The last run ended while it was on its way.
                    if hash.ends_with(PART) {
                        let _ = std::fs::remove_file(entry.path());
                        return None;
                    }
                    if !Self::valid_icon_hash(&hash)
                        || !entry.file_type().is_ok_and(|kind| kind.is_file())
                    {
                        return None;
                    }
                    let modified = entry
                        .metadata()
                        .and_then(|metadata| metadata.modified())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    Some((modified, hash.to_ascii_lowercase()))
                })
                .collect();
            icons.sort_by_key(|(modified, _)| *modified);
            while icons.len() > self.max_per_device {
                let (_, oldest) = icons.remove(0);
                let _ = std::fs::remove_file(self.icon_path_unchecked(&device_id, &oldest));
            }
            if !icons.is_empty() {
                self.lru
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(device_id, icons.into_iter().map(|(_, hash)| hash).collect());
            }
        }
    }

    /// Drop every cached icon of one device, on disk and in the LRU.
    pub(super) fn clear_device(&self, device_id: &str) {
        let hashes = self
            .lru
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id)
            .unwrap_or_default();
        for hash in hashes {
            if let Some(path) = self.icon_path(device_id, &hash) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Write an icon file into the cache and put it in the LRU.
    #[cfg(test)]
    pub(super) fn store(&self, device_id: &str, hash: &str, bytes: &[u8]) {
        let path = self.icon_path_unchecked(device_id, hash);
        std::fs::create_dir_all(path.parent().expect("icon parent")).expect("create icon dir");
        std::fs::write(path, bytes).expect("write icon");
        self.record(device_id, hash);
    }
}
