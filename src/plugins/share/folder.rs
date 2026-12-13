//! Where a device's files go
//!
//! Single Responsibility: turn the folder set for a device into a path, and
//! see that files can be written there.

use std::io::Result;
use std::path::{Path, PathBuf};

/// Stands for the device's name in a folder, as in kdeconnect-kde
/// (shareplugin.cpp, destinationDir).
const DEVICE_NAME: &str = "%1";

/// No file system takes a longer name than 255 bytes.
const MAX_NAME_BYTES: usize = 100;

/// `folder` with the device's name in it. The name comes from the device,
/// so it only ever names one folder.
pub(crate) fn of_device(folder: &str, name: &str) -> PathBuf {
    if !folder.contains(DEVICE_NAME) {
        return PathBuf::from(folder);
    }
    let name: String = name
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    let mut end = name.len().min(MAX_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let name = name[..end].trim();
    // "..", too, would be another folder.
    let name = if name.trim_matches('.').is_empty() {
        "device"
    } else {
        name
    };
    PathBuf::from(folder.replace(DEVICE_NAME, name))
}

/// See that a file can be written to the folder set for a device, and give
/// its path. Only what is named after the device is created: the rest may be
/// on a drive that is not plugged in, and files written where the drive
/// belongs would be out of sight once it is back.
pub(super) async fn usable(folder: &str, name: &str) -> Result<PathBuf> {
    let path = of_device(folder, name);
    let set_up = Path::new(folder)
        .ancestors()
        .find(|part| !part.to_string_lossy().contains(DEVICE_NAME));
    if set_up.is_some_and(Path::is_dir) {
        tokio::fs::create_dir_all(&path).await?;
    }
    check_writable(&path).await?;
    Ok(path)
}

pub(crate) async fn check_writable(folder: &Path) -> Result<()> {
    let probe = folder.join(format!(".rust-connect-{:016x}", rand::random::<u64>()));
    tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .await?;
    tokio::fs::remove_file(&probe).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_device_names_one_folder_and_no_other() {
        for (name, expected) in [
            ("My phone", "/data/My phone/in"),
            ("a/../../b", "/data/a_.._.._b/in"),
            ("..", "/data/device/in"),
            (" . ", "/data/device/in"),
            ("", "/data/device/in"),
            ("a\nb\0", "/data/a_b_/in"),
        ] {
            assert_eq!(of_device("/data/%1/in", name), Path::new(expected));
        }
        assert_eq!(of_device("/data/in", "x"), Path::new("/data/in"));
        let long = of_device("/%1", &"ü".repeat(200));
        assert_eq!(long.to_str().unwrap().len(), 1 + MAX_NAME_BYTES);
    }

    #[tokio::test]
    async fn only_the_devices_own_folder_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let set = |folder: &str| dir.path().join(folder).to_str().unwrap().to_string();
        let path = usable(&set("%1/in"), "Phone").await.unwrap();
        assert_eq!(path, dir.path().join("Phone/in"));
        assert!(path.is_dir());
        for away in ["drive", "drive/%1"] {
            usable(&set(away), "Phone").await.unwrap_err();
            assert!(!dir.path().join("drive").exists(), "{away}");
        }
    }
}
