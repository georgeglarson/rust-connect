//! The file in which KDE's settings switch the plugins of a device
//!
//! Single Responsibility: kdeconnect-kde's `pluginsConfigFile`. Its page
//! (models/pluginmodel.cpp) reads the switches from there and writes them
//! there itself. It is a file of its own, as ours are kept in another way.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::extract::Path;

use super::device::{known_as, KINDS};
use super::Of;
use crate::api::extractors::ApiJson;
use crate::api::handlers::{self, DevicePluginSwitchRequest};
use crate::device::types::DeviceId;
use crate::utils::kept_files::write_private;

/// The files that were asked for, and what was last known to be in them.
pub(super) type Given = HashMap<DeviceId, (PathBuf, Switches)>;
type Switches = HashMap<String, bool>;

/// Where it is, with the switches as they are.
pub(super) async fn give(of: &Of) -> crate::Result<PathBuf> {
    take(of).await;
    let switches = KINDS
        .iter()
        .map(|kind| (kind.id(), kind.is_on(&of.state, &of.id)));
    let lines = switches
        .clone()
        .map(|(id, on)| format!("{id}Enabled={on}\n"));
    let text: String = std::iter::once("[Plugins]\n".to_string())
        .chain(lines)
        .collect();
    let folder = of.state.settings.data_dir.join("kde-plugins");
    let file = folder.join(known_as(&of.id));
    let mut given = of.shared.files.lock().await;
    write_private(&file, text.as_bytes())?;
    given.insert(of.id.clone(), (file.clone(), switches.collect()));
    Ok(file)
}

/// Switch what was switched there.
pub(super) async fn take(of: &Of) {
    let mut given = of.shared.files.lock().await;
    let Some((file, known)) = given.get_mut(&of.id) else {
        return;
    };
    let Ok(text) = tokio::fs::read_to_string(file).await else {
        return;
    };
    let now = switches(&text);
    for kind in KINDS {
        let id = kind.id();
        let Some(enabled) = now.get(&id).copied() else {
            continue;
        };
        if known.insert(id, enabled) == Some(enabled) {
            continue;
        }
        let at = Path((of.id.to_string(), kind.ours.to_string()));
        let wanted = ApiJson(DevicePluginSwitchRequest { enabled });
        let state = axum::extract::State(of.state.clone());
        if let Err((_, refused)) = handlers::set_device_plugin_switch(state, at, wanted).await {
            tracing::warn!(
                device_id = %of.id,
                plugin = kind.ours,
                error = %refused.0.error.message,
                event = "kde_switch_refused",
                "A plugin that was switched in KDE's settings is not"
            );
        }
    }
}

fn switches(text: &str) -> Switches {
    let mut is_there = false;
    let mut switches = Switches::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            is_there = line == "[Plugins]";
        } else if let Some((key, value)) = line.split_once('=').filter(|_| is_there) {
            if let Some(id) = key.trim().strip_suffix("Enabled") {
                switches.insert(id.to_string(), value.trim() == "true");
            }
        }
    }
    switches
}
