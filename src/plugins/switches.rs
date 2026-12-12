//! Per-device plugin on/off switches.
//!
//! Single Responsibility: answer "is this plugin on for this device", and
//! keep that answer on disk.
//!
//! A plugin's state for a device resolves in a fixed order:
//!
//! 1. the device's own override, when it has one (`plugin-settings.json`);
//! 2. else the config lists — `[plugins] disable` beats `[plugins] enable`
//!    when a name is in both;
//! 3. else the plugin's default: off for the names in [`DEFAULT_OFF`], on
//!    for every other name.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::Serialize;
use tracing::warn;

use crate::config::settings::PluginsConfig;
use crate::utils::errors::{Error, Result};

/// What a save answers while the settings file sits unreadable in the
/// data directory: it would be written over, and it is someone's settings.
const SAVE_REFUSED: &str =
    "plugin-settings.json could not be read; fix it, then restart the daemon";

/// The plugins that are OFF until something turns them on — the three KDE
/// Connect ships with `"EnabledByDefault": false`. Every other plugin is on
/// by default.
pub const DEFAULT_OFF: &[&str] = &[
    "screensaver-inhibit",
    "sendnotifications",
    "shareinputdevices",
];

// No doc comment on purpose: the type is part of the OpenAPI spec, and a doc
// comment would become its schema description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwitchSource {
    Device,
    Config,
    Default,
}

/// `<device id> -> <plugin name> -> on/off`, the shape of the settings file.
type Overrides = BTreeMap<String, BTreeMap<String, bool>>;

#[derive(Debug, Default)]
struct State {
    overrides: Overrides,
    /// packet type -> the plugins listing it as outgoing, in registration
    /// order.
    outgoing: HashMap<String, Vec<String>>,
}

pub struct PluginSwitches {
    enable: Vec<String>,
    disable: Vec<String>,
    state: RwLock<State>,
    persist_path: Option<PathBuf>,
    save_lock: tokio::sync::Mutex<()>,
    /// Held across one switch change, from the read of the old state to
    /// the device's hooks and the broadcast that follow.
    transitions: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Set at load, never cleared: the settings file could neither be
    /// read nor moved aside, so it is still in place.
    save_blocked: bool,
}

/// Resolve a plugin for a device: its own override, else the config lists
/// (disable first), else the default.
fn resolve(
    overrides: &Overrides,
    enable: &[String],
    disable: &[String],
    plugin: &str,
    device_id: &str,
) -> (SwitchSource, bool) {
    if let Some(&enabled) = overrides
        .get(device_id)
        .and_then(|device| device.get(plugin))
    {
        return (SwitchSource::Device, enabled);
    }
    if disable.iter().any(|name| name == plugin) {
        return (SwitchSource::Config, false);
    }
    if enable.iter().any(|name| name == plugin) {
        return (SwitchSource::Config, true);
    }
    (SwitchSource::Default, !DEFAULT_OFF.contains(&plugin))
}

impl PluginSwitches {
    /// Build the switches from the config lists and the settings file at
    /// `persist_path`. A missing file is empty; a broken one is set aside;
    /// one that cannot be read is left alone and saving is refused until
    /// restart ([`load`]). Either way the switches start empty and the
    /// daemon starts.
    pub fn new(config: &PluginsConfig, persist_path: Option<PathBuf>) -> Self {
        let loaded = match &persist_path {
            Some(path) => load(path),
            None => Loaded {
                overrides: Overrides::default(),
                save_blocked: false,
            },
        };
        Self {
            enable: config.enable.clone(),
            disable: config.disable.clone(),
            state: RwLock::new(State {
                overrides: loaded.overrides,
                outgoing: HashMap::new(),
            }),
            persist_path,
            save_lock: tokio::sync::Mutex::new(()),
            transitions: std::sync::Mutex::new(HashMap::new()),
            save_blocked: loaded.save_blocked,
        }
    }

    /// Hold every other switch change for this device, and its connect
    /// and disconnect hooks, until the guard is dropped. A change reads
    /// the old state, records the new one, and brings the device in line;
    /// a change and a connect or teardown that overlap would each act on
    /// a state the other is replacing, and a plugin could be left running
    /// for a device that is gone, or torn down twice. One lock per device:
    /// a slow teardown on one phone holds up nothing on another.
    ///
    /// Each call first drops the locks no one holds or waits on: a holder's
    /// guard and a waiter's clone each count, so a lock in use always stays
    /// and two changes for one device never get two locks. Without it the
    /// map would keep a lock for every device id the daemon ever saw,
    /// including peers that failed the handshake.
    pub async fn begin_transition(&self, device_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.transitions.lock().unwrap_or_else(|e| e.into_inner());
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            Arc::clone(locks.entry(device_id.to_string()).or_default())
        };
        lock.lock_owned().await
    }

    /// How many holders and waiters a device's lock has. Tests only.
    #[cfg(test)]
    pub(crate) fn transition_lock_users(&self, device_id: &str) -> usize {
        self.transitions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(device_id)
            .map_or(0, |lock| Arc::strong_count(lock) - 1)
    }

    /// How many device locks the map holds. Tests only.
    #[cfg(test)]
    pub(crate) fn transition_lock_count(&self) -> usize {
        self.transitions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn is_enabled(&self, plugin: &str, device_id: &str) -> bool {
        self.resolve(plugin, device_id).1
    }

    pub fn source(&self, plugin: &str, device_id: &str) -> SwitchSource {
        self.resolve(plugin, device_id).0
    }

    /// Whether `plugin` is on for `device_id`, and where that answer comes
    /// from — the two halves of one state, read together: a caller that
    /// compares before with after must see a pair that was true at the
    /// same moment.
    pub fn state(&self, plugin: &str, device_id: &str) -> (bool, SwitchSource) {
        let (source, enabled) = self.resolve(plugin, device_id);
        (enabled, source)
    }

    /// Record the device's own answer for the plugin and save it. A save
    /// that fails changes nothing: the override is not switched on. Run it
    /// in a task its caller cannot drop: dropped mid-save, the file and the
    /// live overrides disagree until a later save writes the old ones back.
    pub async fn set(&self, device_id: &str, plugin: &str, enabled: bool) -> Result<()> {
        self.allow_save()?;
        // One writer at a time, from the snapshot to the publish: two
        // overlapping saves would start from the same snapshot, and the
        // later publish would drop the other's change.
        let _writer = self.save_lock.lock().await;
        let mut next = self.read().overrides.clone();
        next.entry(device_id.to_string())
            .or_default()
            .insert(plugin.to_string(), enabled);
        self.store(next).await
    }

    /// Drop every override the device had and save. A device without
    /// overrides is left as it is — there is nothing to save. Run it in a
    /// task its caller cannot drop, as for `set`.
    pub async fn forget_device(&self, device_id: &str) -> Result<()> {
        // Refused first while saving is blocked: the file this run could
        // not read may hold the device's switches, and they would be back
        // at the next start.
        self.allow_save()?;
        let _writer = self.save_lock.lock().await;
        let mut next = self.read().overrides.clone();
        if next.remove(device_id).is_none() {
            return Ok(());
        }
        self.store(next).await
    }

    /// Index `packet_types` as sent by `plugin`, for [`Self::blocked_outgoing`].
    /// Registering a plugin again replaces what it used to list.
    pub fn register_outgoing(&self, plugin: &str, packet_types: &[String]) {
        let mut state = self.write();
        state.outgoing.retain(|_, owners| {
            owners.retain(|owner| owner != plugin);
            !owners.is_empty()
        });
        for packet_type in packet_types {
            let owners = state.outgoing.entry(packet_type.clone()).or_default();
            if !owners.iter().any(|owner| owner == plugin) {
                owners.push(plugin.to_string());
            }
        }
    }

    /// The plugin to name in a refusal: `Some(plugin)` when EVERY plugin
    /// listing `packet_type` as outgoing is off for this device, `None` when
    /// any owner is on or no plugin lists the type.
    pub fn blocked_outgoing(&self, device_id: &str, packet_type: &str) -> Option<String> {
        let state = self.read();
        let owners = state.outgoing.get(packet_type)?;
        let every_owner_off = owners.iter().all(|owner| {
            !resolve(
                &state.overrides,
                &self.enable,
                &self.disable,
                owner,
                device_id,
            )
            .1
        });
        if every_owner_off {
            Some(owners.first()?.clone())
        } else {
            None
        }
    }

    /// Every `(list, name)` in the config lists whose name `is_known`
    /// rejects, each name once. An unknown name is kept — it only has no
    /// effect.
    pub fn unknown_config_names(
        &self,
        is_known: impl Fn(&str) -> bool,
    ) -> Vec<(&'static str, String)> {
        let mut seen: HashSet<&str> = HashSet::new();
        [("enable", &self.enable), ("disable", &self.disable)]
            .into_iter()
            .flat_map(|(list, names)| names.iter().map(move |name| (list, name.as_str())))
            .filter(|(_, name)| !is_known(name) && seen.insert(name))
            .map(|(list, name)| (list, name.to_string()))
            .collect()
    }

    /// Refuse a change that would be saved while the unreadable file is
    /// still in place.
    fn allow_save(&self) -> Result<()> {
        if self.save_blocked {
            return Err(Error::Internal(SAVE_REFUSED.into()));
        }
        Ok(())
    }

    fn resolve(&self, plugin: &str, device_id: &str) -> (SwitchSource, bool) {
        let state = self.read();
        resolve(
            &state.overrides,
            &self.enable,
            &self.disable,
            plugin,
            device_id,
        )
    }

    /// Save `next` and, once it is on disk, make it the live overrides.
    /// The caller holds `save_lock`. A future dropped between the two
    /// leaves the file ahead of the live map, and the next save writes the
    /// stale map back.
    async fn store(&self, next: Overrides) -> Result<()> {
        if let Some(path) = &self.persist_path {
            save(path, &next).await?;
        }
        self.write().overrides = next;
        Ok(())
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// What loading the settings file left.
struct Loaded {
    overrides: Overrides,
    /// The file is unreadable and could not be moved aside: it is still
    /// in place, and no change may be saved over it.
    save_blocked: bool,
}

/// The overrides on disk. A missing file is empty. One that does not
/// parse, or is not UTF-8, is set aside, and the switches start empty. One that exists but
/// cannot be read (a permission problem, not a broken file) is left where
/// it is, the switches start empty, and saving is refused until the
/// daemon restarts: what it holds may be fine.
fn load(path: &Path) -> Loaded {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Loaded {
                overrides: Overrides::default(),
                save_blocked: false,
            };
        }
        // Not UTF-8: the bytes are there and broken, like a file that
        // does not parse.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return set_aside(path, &e),
        Err(e) => {
            warn!(
                path = %path.display(),
                error = %e,
                event = "plugin_settings_unreadable",
                "Could not read the per-device plugin switches; starting with none, and no change is saved until the daemon restarts"
            );
            return Loaded {
                overrides: Overrides::default(),
                save_blocked: true,
            };
        }
    };
    match serde_json::from_str(&text) {
        Ok(overrides) => Loaded {
            overrides,
            save_blocked: false,
        },
        Err(e) => set_aside(path, &e),
    }
}

/// Keep a settings file that cannot be used, rather than let the next
/// change write over it: it is renamed to `<name>.bad-<unix nanoseconds>`
/// beside itself, and one warning names both files. A file that cannot
/// be moved either stays where it is, and saving is refused until the
/// daemon restarts.
fn set_aside(path: &Path, error: impl std::fmt::Display) -> Loaded {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut kept_name = path.file_name().unwrap_or_default().to_owned();
    kept_name.push(format!(".bad-{nanos}"));
    let kept = path.with_file_name(kept_name);
    match std::fs::rename(path, &kept) {
        Ok(()) => {
            warn!(
                path = %path.display(),
                moved_to = %kept.display(),
                error = %error,
                event = "plugin_settings_unreadable",
                "Could not read the per-device plugin switches; starting with none"
            );
            Loaded {
                overrides: Overrides::default(),
                save_blocked: false,
            }
        }
        Err(rename_error) => {
            warn!(
                path = %path.display(),
                moved_to = %kept.display(),
                error = %error,
                rename_error = %rename_error,
                event = "plugin_settings_unreadable",
                "Could not read the per-device plugin switches; starting with none"
            );
            Loaded {
                overrides: Overrides::default(),
                save_blocked: true,
            }
        }
    }
}

/// Write settings to `<path>.tmp`, then rename that over `path`, so a
/// reader never sees a half-written file.
pub(super) async fn save(path: &Path, settings: &impl Serialize) -> Result<()> {
    let json = serde_json::to_string_pretty(settings)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // Built from the path itself: `display()` is lossy, and a directory
    // whose name is not UTF-8 would get its temp file somewhere else.
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp_path = PathBuf::from(temp);
    tokio::fs::write(&temp_path, &json).await?;
    tokio::fs::rename(&temp_path, path).await?;
    Ok(())
}
