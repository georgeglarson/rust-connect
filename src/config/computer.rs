//! What this computer is to other devices: its name, whether they can find
//! it, and where it looks for those that cannot.
//!
//! Single Responsibility: hold it, and keep it on disk. The config file is
//! the person's own and is not written to, so a change made while the daemon
//! runs has a file of its own.

use std::path::PathBuf;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::alerts::Alerts;
use crate::utils::errors::{Error, Result};

/// The longest name KDE Connect shows (kdeconnect-kde deviceinfo.h,
/// `filterName`).
const MAX_NAME: usize = 32;
/// What KDE Connect takes out of a name, same place.
const NOT_IN_A_NAME: &[char] = &[
    '"', '\'', ',', ';', ':', '.', '!', '?', '(', ')', '[', ']', '<', '>',
];

const SAVE_REFUSED: &str =
    "computer.json could not be read; fix or remove it, then restart the daemon";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerSettings {
    /// None is the one from the config file, or else the host name.
    pub name: Option<String>,
    /// Whether devices that are not paired can find this computer.
    pub visible: bool,
    /// Where it announces itself besides its own networks: an IP address or
    /// a host name, and a port if it is not the usual one.
    pub addresses: Vec<String>,
    /// Whether there is an icon in the desktop's tray.
    pub tray: bool,
    /// Whether the desktop is asked for keys for what can be done here.
    pub shortcuts: bool,
    /// Whether devices connect over the network.
    pub lan: bool,
    /// Whether devices also connect over Bluetooth.
    pub bluetooth: bool,
    /// Whether GitHub is asked for a new version of this program.
    pub update_check: bool,
    /// What tells the user of each kind of event.
    pub alerts: Alerts,
}

impl Default for ComputerSettings {
    fn default() -> Self {
        Self {
            name: None,
            visible: true,
            addresses: Vec::new(),
            tray: true,
            shortcuts: false,
            lan: true,
            bluetooth: false,
            update_check: true,
            alerts: Alerts::new(),
        }
    }
}

/// `name` as another device would show it.
pub fn shown_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| !NOT_IN_A_NAME.contains(c) && !c.is_control())
        .take(MAX_NAME)
        .collect();
    name.trim().to_string()
}

/// `name`, if every device shows it as it is.
pub fn usable_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidRequest("a name cannot be empty".into()));
    }
    if name.chars().count() > MAX_NAME {
        return Err(Error::InvalidRequest(format!(
            "a name has at most {MAX_NAME} characters"
        )));
    }
    if shown_name(name) != name {
        return Err(Error::InvalidRequest(
            "KDE Connect does not allow line breaks or these in a name: \" ' , ; : . ! ? ( ) [ ] < >".into(),
        ));
    }
    Ok(name.to_string())
}

pub struct ComputerStore {
    settings: RwLock<ComputerSettings>,
    path: PathBuf,
    save_lock: tokio::sync::Mutex<()>,
    /// The file is there and cannot be used. It may say that nobody is to
    /// find this computer, so until it is fixed only paired devices do, and no change
    /// is saved over it.
    unusable: bool,
}

impl ComputerStore {
    /// The settings kept at `path`. A missing file is the defaults.
    pub fn new(path: PathBuf) -> Self {
        let read = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ComputerSettings::default()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = &read {
            warn!(
                path = %path.display(),
                error,
                event = "computer_settings_unreadable",
                "Could not read what is set for this computer; only paired devices find it until the file is fixed or removed and the daemon restarted"
            );
        }
        Self {
            unusable: read.is_err(),
            settings: RwLock::new(read.unwrap_or_else(|_| ComputerSettings {
                visible: false,
                // It may say no to this, too.
                update_check: false,
                ..ComputerSettings::default()
            })),
            path,
            save_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn get(&self) -> ComputerSettings {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Change the settings and save them, and answer what they were and are.
    /// A save that fails changes nothing. Run it in a task its caller cannot
    /// drop: dropped mid-save, the file and the live settings disagree.
    pub async fn change(
        &self,
        change: impl FnOnce(&mut ComputerSettings),
    ) -> Result<[ComputerSettings; 2]> {
        if self.unusable {
            return Err(Error::Internal(SAVE_REFUSED.into()));
        }
        let _writer = self.save_lock.lock().await;
        let before = self.get();
        let mut next = before.clone();
        change(&mut next);
        if next != before {
            crate::utils::json_file::save(&self.path, &next).await?;
            *self.settings.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        }
        Ok([before, next])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn a_name_is_what_every_device_shows() {
        for good in ["laptop", "Müller-PC 2", "  desk  ", &"x".repeat(32)] {
            assert_eq!(usable_name(good).expect("usable"), good.trim());
        }
        for bad in [
            "",
            "  ",
            "it's",
            "a.b",
            "x<y",
            "(1)",
            "a\nb",
            &"x".repeat(33),
        ] {
            usable_name(bad).expect_err(bad);
        }
        assert_eq!(shown_name("George's box.lan"), "Georges boxlan");
        assert_eq!(shown_name(&"é".repeat(40)), "é".repeat(32));
    }

    #[tokio::test]
    async fn a_change_survives_a_restart_and_a_failed_save_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("computer.json");
        let store = ComputerStore::new(path.clone());
        assert_eq!(store.get(), ComputerSettings::default());
        assert!(store.get().visible);
        let [before, now] = store
            .change(|s| {
                s.name = Some("desk".into());
                s.visible = false;
                s.addresses.push("100.64.0.7".into());
            })
            .await
            .expect("save");
        assert_eq!(before, ComputerSettings::default());
        assert_eq!(ComputerStore::new(path.clone()).get(), now);
        assert!(!now.visible);

        // A directory where the temp file goes makes the write fail.
        std::fs::create_dir(dir.path().join("computer.json.tmp")).expect("mkdir");
        store
            .change(|s| s.visible = true)
            .await
            .expect_err("the save must fail");
        assert_eq!(store.get(), now);
    }

    /// The file may have said "hide me".
    #[tokio::test]
    async fn an_unusable_file_hides_this_computer_and_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("computer.json");
        std::fs::write(&path, "{").expect("write");
        let store = ComputerStore::new(path.clone());
        assert!(!store.get().visible);
        // Or not to ask GitHub.
        assert!(!store.get().update_check);
        store
            .change(|s| s.visible = true)
            .await
            .expect_err("the file must not be written over");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{");
    }
}
