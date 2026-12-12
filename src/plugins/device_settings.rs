//! Per-device settings beyond a plugin's on/off switch.
//!
//! Single Responsibility: answer how a device's files and clipboard are to
//! be handled, and keep that answer on disk.
//!
//! They have their own file: `plugin-settings.json` holds only on/off
//! values, and a release that knows no others would set it aside.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::utils::errors::{Error, Result};

/// What a change answers while the file cannot be used: it would be
/// written over, and it is someone's settings.
const SAVE_REFUSED: &str =
    "device-settings.json could not be read; fix or remove it, then restart the daemon";

// No doc comments: the type is part of the OpenAPI spec, and a doc comment
// would become its schema description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct DeviceSettings {
    // Where the device's files go; none is the Downloads folder.
    pub receive_folder: Option<String>,
    // Whether what is copied here is sent to the device.
    pub clipboard_send: bool,
    // Whether that includes what a password manager marked as secret.
    pub clipboard_send_passwords: bool,
}

/// What KDE Connect does out of the box.
impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            receive_folder: None,
            clipboard_send: true,
            clipboard_send_passwords: true,
        }
    }
}

impl DeviceSettings {
    /// Whether a local copy goes to the device.
    pub fn sends_copy(&self, secret: bool) -> bool {
        self.clipboard_send && (!secret || self.clipboard_send_passwords)
    }
}

type Devices = BTreeMap<String, DeviceSettings>;

#[derive(Default)]
pub struct DeviceSettingsStore {
    devices: RwLock<Devices>,
    persist_path: Option<PathBuf>,
    save_lock: tokio::sync::Mutex<()>,
    /// The file is there and cannot be used. It may say that a device gets
    /// no passwords, so until it is fixed no copy is sent to any device,
    /// and no change is saved over it.
    unusable: bool,
}

impl DeviceSettingsStore {
    /// The settings kept at `persist_path`. A missing file is empty.
    pub fn new(persist_path: PathBuf) -> Self {
        let read = match std::fs::read(&persist_path) {
            Ok(bytes) => serde_json::from_slice::<Devices>(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Devices::default()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = &read {
            warn!(
                path = %persist_path.display(),
                error,
                event = "device_settings_unreadable",
                "Could not read the per-device settings; what is copied here is sent to no device until the file is fixed or removed and the daemon restarted"
            );
        }
        Self {
            unusable: read.is_err(),
            devices: RwLock::new(read.unwrap_or_default()),
            persist_path: Some(persist_path),
            save_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn get(&self, device_id: &str) -> DeviceSettings {
        if self.unusable {
            return DeviceSettings {
                clipboard_send: false,
                clipboard_send_passwords: false,
                ..DeviceSettings::default()
            };
        }
        self.devices
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(device_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Change the device's settings and save them. A save that fails
    /// changes nothing. Run it in a task its caller cannot drop: dropped
    /// mid-save, the file and the live settings disagree.
    pub async fn change(
        &self,
        device_id: &str,
        change: impl FnOnce(&mut DeviceSettings),
    ) -> Result<DeviceSettings> {
        let mut changed = DeviceSettings::default();
        self.save_with(|devices| {
            let settings = devices.entry(device_id.to_string()).or_default();
            change(settings);
            changed = settings.clone();
        })
        .await?;
        Ok(changed)
    }

    /// Drop what a removed device had.
    pub async fn forget_device(&self, device_id: &str) -> Result<()> {
        self.save_with(|devices| {
            devices.remove(device_id);
        })
        .await
    }

    async fn save_with(&self, change: impl FnOnce(&mut Devices)) -> Result<()> {
        if self.unusable {
            return Err(Error::Internal(SAVE_REFUSED.into()));
        }
        // One writer at a time, from the snapshot to the publish.
        let _writer = self.save_lock.lock().await;
        let before = self
            .devices
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut next = before.clone();
        change(&mut next);
        // A device on the defaults needs no entry.
        next.retain(|_, settings| *settings != DeviceSettings::default());
        if next == before {
            return Ok(());
        }
        if let Some(path) = &self.persist_path {
            super::switches::save(path, &next).await?;
        }
        *self.devices.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_are_kept_per_device_and_survive_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        let store = DeviceSettingsStore::new(path.clone());
        store
            .change("a", |s| {
                s.receive_folder = Some("/data/a".into());
                s.clipboard_send_passwords = false;
            })
            .await
            .expect("save");

        let again = DeviceSettingsStore::new(path.clone());
        let a = again.get("a");
        assert_eq!(a.receive_folder, Some("/data/a".into()));
        assert!(a.clipboard_send && !a.clipboard_send_passwords);
        assert_eq!(again.get("b"), DeviceSettings::default());

        // Back on the defaults, nothing is left to keep.
        again
            .change("a", |s| *s = DeviceSettings::default())
            .await
            .expect("save");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{}");

        again
            .change("a", |s| s.clipboard_send = false)
            .await
            .expect("save");
        again.forget_device("a").await.expect("forget");
        assert_eq!(
            DeviceSettingsStore::new(path).get("a"),
            DeviceSettings::default()
        );
    }

    #[tokio::test]
    async fn a_failed_save_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        // A directory where the temp file goes makes the write fail.
        std::fs::create_dir(dir.path().join("device-settings.json.tmp")).expect("mkdir");
        let store = DeviceSettingsStore::new(path);
        store
            .change("a", |s| s.clipboard_send = false)
            .await
            .expect_err("the save must fail");
        assert!(store.get("a").clipboard_send);
    }

    /// A file that is there and cannot be used may hold a device's no:
    /// nothing is sent, and the file is left as it was.
    #[tokio::test]
    async fn an_unusable_file_sends_nothing_and_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        std::fs::write(&path, "{ \"a\": ").expect("write");
        let store = DeviceSettingsStore::new(path.clone());
        assert!(!store.get("a").sends_copy(false) && !store.get("a").sends_copy(true));
        store
            .change("a", |s| s.clipboard_send = true)
            .await
            .expect_err("the file must not be written over");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{ \"a\": ");
        // One that cannot be read at all.
        std::fs::remove_file(&path).expect("remove");
        std::fs::create_dir(&path).expect("mkdir");
        assert!(!DeviceSettingsStore::new(path).get("a").clipboard_send);
    }

    #[test]
    fn a_secret_copy_needs_both_settings() {
        let with = |clipboard_send, clipboard_send_passwords| DeviceSettings {
            receive_folder: None,
            clipboard_send,
            clipboard_send_passwords,
        };
        assert!(with(true, true).sends_copy(true) && with(true, true).sends_copy(false));
        assert!(with(true, false).sends_copy(false) && !with(true, false).sends_copy(true));
        assert!(!with(false, true).sends_copy(false) && !with(false, true).sends_copy(true));
    }
}
