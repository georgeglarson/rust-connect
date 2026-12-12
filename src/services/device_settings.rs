//! Per-device settings changes
//!
//! Single Responsibility: check a change to a device's settings and apply
//! it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::app::AppState;
use crate::device::types::DeviceId;
use crate::plugins::DeviceSettings;
use crate::utils::errors::{Error, Result};

/// A change to a device's settings: what is `None` stays as it is.
#[derive(Debug, Default)]
pub struct DeviceSettingsChange {
    /// An absolute path, or one that starts with `~/`. Empty goes back to
    /// the Downloads folder.
    pub receive_folder: Option<String>,
    pub clipboard_send: Option<bool>,
    pub clipboard_send_passwords: Option<bool>,
}

/// Apply `change` and answer the settings it left. A folder that cannot be
/// written to is refused here, while someone is there to read why.
pub async fn change_device_settings(
    state: &Arc<AppState>,
    device_id: &DeviceId,
    change: DeviceSettingsChange,
) -> Result<DeviceSettings> {
    let folder = match change.receive_folder.as_deref() {
        None => None,
        Some("") => Some(None),
        Some(folder) => Some(Some(usable_folder(folder).await?)),
    };
    // In a task of its own, like a switch change: a client that hangs up
    // does not stop it halfway.
    let state = Arc::clone(state);
    let device_id = device_id.clone();
    tokio::spawn(async move {
        // The lock a removal takes too: a device removed meanwhile gets
        // no settings, which would be back if it were seen again.
        let _transition = state.plugin_switches.begin_transition(&device_id).await;
        state.registry.get(&device_id).await?;
        state
            .device_settings
            .change(&device_id, |settings| {
                if let Some(folder) = folder {
                    settings.receive_folder = folder;
                }
                if let Some(send) = change.clipboard_send {
                    settings.clipboard_send = send;
                }
                if let Some(send) = change.clipboard_send_passwords {
                    settings.clipboard_send_passwords = send;
                }
            })
            .await
    })
    .await
    .map_err(|e| Error::Internal(format!("the settings change stopped: {e}")))?
}

/// `folder` as it is kept, once a file could be written there.
async fn usable_folder(folder: &str) -> Result<String> {
    let path = match folder.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .ok_or_else(|| Error::InvalidRequest("no home directory for ~".to_string()))?
            .join(rest),
        None => PathBuf::from(folder),
    };
    if !path.is_absolute() {
        return Err(Error::InvalidRequest(format!(
            "the folder must be a full path, or start with ~/: {folder:?}"
        )));
    }
    let writable = async {
        tokio::fs::create_dir_all(&path).await?;
        crate::plugins::share::check_writable(&path).await
    };
    writable
        .await
        .map_err(|e| Error::InvalidRequest(not_writable(&path, &e)))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| Error::InvalidRequest("the folder's path is not UTF-8".to_string()))
}

/// Why the folder was refused, and for the packaged service, which may
/// write to few places, how to allow it.
fn not_writable(path: &Path, error: &std::io::Error) -> String {
    let refused = format!("cannot write to {path:?}: {error}");
    if error.kind() == std::io::ErrorKind::ReadOnlyFilesystem {
        format!(
            "{refused}. The rust-connect service may only write in the home directory. To allow this \
             folder, create it, run `systemctl --user edit rust-connect`, add the lines \
             [Service] and ReadWritePaths=\"-{}\", and restart rust-connect",
            systemd_quoted(path)
        )
    } else {
        refused
    }
}

/// `path` as it goes between double quotes in a unit file, where `%`
/// starts a specifier.
fn systemd_quoted(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_folder_is_created_and_kept_in_full() {
        let dir = tempfile::tempdir().expect("tempdir");
        let new = dir.path().join("phones/s21");
        let kept = usable_folder(new.to_str().expect("utf-8"))
            .await
            .expect("usable");
        assert_eq!(Path::new(&kept), new);
        assert_eq!(std::fs::read_dir(&new).expect("created").count(), 0);
    }

    #[tokio::test]
    async fn a_folder_nothing_can_be_written_to_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("file");
        std::fs::write(&file, "x").expect("write");
        for folder in [
            "pictures",
            "../x",
            "~other/x",
            file.to_str().expect("utf-8"),
        ] {
            let refused = usable_folder(folder).await;
            assert!(
                matches!(refused, Err(Error::InvalidRequest(_))),
                "{folder}: {refused:?}"
            );
        }
    }

    #[test]
    fn a_folder_the_service_may_not_write_to_says_how_to_allow_it() {
        let error = std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
        let said = not_writable(Path::new("/data/my 100% phone"), &error);
        assert!(
            said.contains("ReadWritePaths=\"-/data/my 100%% phone\""),
            "{said}"
        );
        assert_eq!(systemd_quoted(Path::new(r#"/a "b" \c"#)), r#"/a \"b\" \\c"#);
    }
}
