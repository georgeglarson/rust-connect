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
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::Serialize;
use tracing::warn;

use crate::config::settings::PluginsConfig;
use crate::utils::errors::Result;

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
    transition: tokio::sync::Mutex<()>,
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
    /// `persist_path`. A missing file is empty; one that cannot be read or
    /// parsed is reported and left empty — it never stops the start.
    pub fn new(config: &PluginsConfig, persist_path: Option<PathBuf>) -> Self {
        let overrides = match &persist_path {
            Some(path) => load(path),
            None => Overrides::default(),
        };
        Self {
            enable: config.enable.clone(),
            disable: config.disable.clone(),
            state: RwLock::new(State {
                overrides,
                outgoing: HashMap::new(),
            }),
            persist_path,
            save_lock: tokio::sync::Mutex::new(()),
            transition: tokio::sync::Mutex::new(()),
        }
    }

    /// Hold every other switch change until the guard is dropped. A
    /// change reads the old state, records the new one, and brings the
    /// device in line; two that overlap would both act on the state the
    /// other is replacing, and the hooks would not follow the last switch.
    /// One lock for every device and plugin: a change is rare, and what
    /// it holds up is another change.
    pub async fn begin_transition(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.transition.lock().await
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
    /// that fails changes nothing: the override is not switched on.
    pub async fn set(&self, device_id: &str, plugin: &str, enabled: bool) -> Result<()> {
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
    /// overrides is left as it is — there is nothing to save.
    pub async fn forget_device(&self, device_id: &str) -> Result<()> {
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
    /// The caller holds `save_lock`.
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

/// The overrides on disk. A missing file is empty; one that cannot be read
/// or does not parse is reported and read as empty.
fn load(path: &Path) -> Overrides {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Overrides::default(),
        Err(e) => {
            warn!(
                path = %path.display(),
                error = %e,
                event = "plugin_settings_unreadable",
                "Could not read the per-device plugin switches; starting with none"
            );
            return Overrides::default();
        }
    };
    match serde_json::from_str(&text) {
        Ok(overrides) => overrides,
        Err(e) => {
            warn!(
                path = %path.display(),
                error = %e,
                event = "plugin_settings_unreadable",
                "Could not read the per-device plugin switches; starting with none"
            );
            Overrides::default()
        }
    }
}

/// Write the overrides to `<path>.tmp`, then rename that over `path`, so a
/// reader never sees a half-written file.
async fn save(path: &Path, overrides: &Overrides) -> Result<()> {
    let json = serde_json::to_string_pretty(overrides)?;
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
