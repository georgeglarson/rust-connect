//! What is mounted
//!
//! Single Responsibility: hold the state of each device's mount, and have
//! the folder named after the device and the file managers' side panels
//! follow it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tracing::warn;

use super::by_name::{folders, ByName, Folder};
use super::{mount_point_for, mount_point_is_live, MountState, SftpConnectionInfo};

pub(super) struct Mounts {
    states: RwLock<HashMap<String, MountState>>,
    data_dir: PathBuf,
    by_name: ByName,
    /// Held while the side panels are brought up to date, so that the
    /// latest list is the last one written.
    side_panel: tokio::sync::Mutex<()>,
}

impl Mounts {
    pub(super) fn new(data_dir: PathBuf, by_name: PathBuf) -> Self {
        let mounts = data_dir.join("mounts");
        let mounts = std::path::absolute(&mounts).unwrap_or(mounts);
        Self {
            states: Default::default(),
            data_dir,
            by_name: ByName::new(by_name, mounts),
            side_panel: Default::default(),
        }
    }

    pub(super) fn state(&self, device_id: &str) -> Option<MountState> {
        let states = self.states.read().unwrap_or_else(|e| e.into_inner());
        states.get(device_id).cloned()
    }

    pub(super) fn devices(&self) -> Vec<String> {
        let states = self.states.read().unwrap_or_else(|e| e.into_inner());
        states.keys().cloned().collect()
    }

    /// Record a state. [`Self::mounted`] is for a mount that was made.
    pub(super) fn set(self: &Arc<Self>, device_id: &str, state: MountState) {
        let gone = match state {
            MountState::Mounted => false,
            MountState::Unmounted => true,
            // Either it was not mounted, or it did not let go.
            MountState::Mounting | MountState::Failed(_) => {
                !mount_point_is_live(&mount_point_for(&self.data_dir, device_id))
            }
        };
        self.write(device_id, state);
        if gone && self.by_name.remove(device_id) {
            self.update_side_panel();
        }
    }

    /// Record a new mount of the device of this name.
    pub(super) fn mounted(
        self: &Arc<Self>,
        device_id: &str,
        name: &str,
        login: &SftpConnectionInfo,
    ) {
        let mount_point = mount_point_for(&self.data_dir, device_id);
        let mount_point = std::path::absolute(&mount_point).unwrap_or(mount_point);
        let folders = folders(&mount_point, login);
        if let Err(e) = self.by_name.add(device_id, name, folders) {
            warn!(
                device_id = %device_id,
                error = %e,
                event = "sftp_folder_by_name_failed",
                "Could not make the folder named after the device; its files are at the mount point only"
            );
        }
        self.update_side_panel();
        self.write(device_id, MountState::Mounted);
    }

    fn write(&self, device_id: &str, state: MountState) {
        let mut states = self.states.write().unwrap_or_else(|e| e.into_inner());
        states.insert(device_id.to_string(), state);
    }

    /// The folder named after the device, and what is in it.
    pub(super) fn folders(&self, device_id: &str) -> Option<(PathBuf, Vec<Folder>)> {
        self.by_name.get(device_id)
    }

    /// Remove what a daemon that was killed left.
    pub(super) async fn forget_old(self: &Arc<Self>) {
        self.by_name.clear();
        self.list_in_side_panel().await;
    }

    fn update_side_panel(self: &Arc<Self>) {
        let mounts = Arc::clone(self);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { mounts.list_in_side_panel().await });
        }
    }

    pub(super) async fn list_in_side_panel(&self) {
        let _one_at_a_time = self.side_panel.lock().await;
        let root: &Path = self.by_name.root();
        super::side_panel::list(root.to_path_buf(), self.by_name.all()).await;
    }
}
