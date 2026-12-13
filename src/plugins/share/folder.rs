//! Where a device's files go
//!
//! Single Responsibility: turn the folder set for a device into a path, and
//! see that files can be written there.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

/// Stands for the device's name in a folder, as in kdeconnect-kde
/// (shareplugin.cpp, destinationDir).
const DEVICE_NAME: &str = "%1";

/// No file system takes a longer name than 255 bytes.
const MAX_NAME_BYTES: usize = 100;

/// `folder` with the device's name in it. The name comes from the device,
/// so it only ever names one folder, and never a hidden one: programs read
/// and run what is in those.
pub(crate) fn of_device(folder: &str, name: &str) -> PathBuf {
    PathBuf::from(folder.replace(DEVICE_NAME, &one_name(name)))
}

/// `name` as the name of a single file or folder.
pub(crate) fn one_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    let mut end = name.len().min(MAX_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let name = name[..end].trim();
    let name = name.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let name = if name.is_empty() { "device" } else { name };
    name.to_string()
}

/// The part of the folder set for a device that is not named after it.
pub(crate) fn set_up(folder: &str) -> &Path {
    Path::new(folder)
        .ancestors()
        .find(|part| !part.to_string_lossy().contains(DEVICE_NAME))
        .unwrap_or(Path::new("/"))
}

/// See that a file can be written to the folder set for a device, and give
/// its path. Only what is named after the device is created: the rest may be
/// on a drive that is not plugged in, and files written where the drive
/// belongs would be out of sight once it is back.
pub(crate) async fn usable(folder: &str, name: &str) -> Result<PathBuf> {
    let path = of_device(folder, name);
    let set_up = set_up(folder);
    if set_up.is_dir() {
        check_stays_in(set_up, &path).await?;
        tokio::fs::create_dir_all(&path).await?;
    }
    check_writable(&path).await?;
    Ok(path)
}

/// A link that is there already could have any name, and the device
/// chooses its own.
async fn check_stays_in(set_up: &Path, path: &Path) -> Result<()> {
    let set_up = tokio::fs::canonicalize(set_up).await?;
    for part in path.ancestors() {
        match tokio::fs::canonicalize(part).await {
            Ok(real) if real.starts_with(&set_up) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Ok(_) => break,
            Err(e) => return Err(e),
        }
    }
    Err(Error::new(
        ErrorKind::PermissionDenied,
        "a link with the device's name leads to another folder",
    ))
}

async fn check_writable(folder: &Path) -> Result<()> {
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
            (".ssh", "/data/ssh/in"),
            (". .ssh", "/data/ssh/in"),
            (" . ", "/data/device/in"),
            ("", "/data/device/in"),
            ("a\nb\0", "/data/a_b_/in"),
        ] {
            assert_eq!(of_device("/data/%1/in", name), Path::new(expected));
        }
        assert_eq!(of_device("/data/in", "x"), Path::new("/data/in"));
        let long = of_device("/%1", &format!("a{}", "ü".repeat(200)));
        assert_eq!(
            long.to_str().unwrap().len(),
            MAX_NAME_BYTES,
            "cut between characters"
        );
    }

    #[tokio::test]
    async fn no_link_leads_the_files_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for folder in ["in/Phone", "other/in"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        let link = |to: &str, from: &str| std::os::unix::fs::symlink(at(to), at(from)).unwrap();
        link("other", "in/elsewhere");
        link("gone", "in/nowhere");
        link("in/Phone", "in/alias");
        link("in", "set");
        let set = |folder: &str| at(folder).to_str().unwrap().to_string();
        for folder in ["in/%1", "in/%1/in", "in/%1/new"] {
            for name in ["elsewhere", "nowhere"] {
                usable(&set(folder), name).await.unwrap_err();
            }
            usable(&set(folder), "alias").await.unwrap();
        }
        assert!(!at("other/new").exists() && !at("gone").exists());
        // Set by the user, it may be one.
        usable(&set("set/%1"), "Phone").await.unwrap();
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
