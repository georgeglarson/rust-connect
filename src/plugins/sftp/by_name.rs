//! A device's files under its own name
//!
//! Single Responsibility: keep, for each mounted device, a folder named
//! after it that holds the device's storages under their names.
//!
//! The mount point is named after the device's id and shows its file system
//! from the top, which on Android can be neither listed nor recognised.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::SftpConnectionInfo;
use crate::plugins::share::folder::one_name;

/// A folder the device offers, under the name the device gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Folder {
    pub name: String,
    #[schema(value_type = String)]
    pub path: PathBuf,
}

/// What is at `mount_point` once the device's files are mounted there.
pub(super) fn folders(mount_point: &Path, info: &SftpConnectionInfo) -> Vec<Folder> {
    let at = |name: &str, path: &str| Folder {
        name: name.to_string(),
        path: mount_point.join(path.trim_start_matches('/')),
    };
    if info.multi_paths.is_empty() {
        // As kdeconnect-kde (sftpplugin.cpp, receivePacket).
        return vec![at("All files", ""), at("Camera pictures", "DCIM/Camera")];
    }
    let mut folders: Vec<Folder> = Vec::new();
    for (i, path) in info.multi_paths.iter().enumerate() {
        if !stays_inside(path) {
            continue;
        }
        let last = || path.rsplit('/').find(|part| !part.is_empty());
        let name = info.path_names.get(i).map(String::as_str);
        let name = name.filter(|name| !name.trim().is_empty()).or_else(last);
        let name = one_name(name.unwrap_or("All files"));
        let name = free_name(&name, |name| folders.iter().any(|f| f.name == name));
        folders.push(at(&name, path));
    }
    folders
}

/// Whether the path is one on the device, whatever the device says.
fn stays_inside(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains('\0')
        && !Path::new(path)
            .components()
            .any(|part| part == Component::ParentDir)
}

fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    (2u32..)
        .map(|n| format!("{name} ({n})"))
        .find(|name| !taken(name))
        .unwrap_or_default()
}

/// The folders named after the devices, all in one place.
#[derive(Debug)]
pub(super) struct ByName {
    root: PathBuf,
    devices: std::sync::Mutex<BTreeMap<String, Named>>,
}

#[derive(Debug, Clone)]
struct Named {
    path: PathBuf,
    folders: Vec<Folder>,
}

impl ByName {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            devices: Default::default(),
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Make the folder for a device. One with a single storage is that
    /// storage, so that its files are there at once.
    pub(super) fn add(
        &self,
        device_id: &str,
        name: &str,
        folders: Vec<Folder>,
    ) -> std::io::Result<()> {
        let mut devices = self.lock();
        remove_links(devices.remove(device_id));
        std::fs::create_dir_all(&self.root)?;
        let taken = |name: &str| devices.values().any(|d| d.path == self.root.join(name));
        let path = self.root.join(free_name(&one_name(name), taken));
        // Left by a daemon that was killed.
        let _ = std::fs::remove_dir_all(&path);
        use std::os::unix::fs::symlink;
        let folders = match folders.as_slice() {
            [only] => {
                symlink(&only.path, &path)?;
                vec![Folder {
                    name: only.name.clone(),
                    path: path.clone(),
                }]
            }
            several => {
                std::fs::create_dir(&path)?;
                let link = |folder: &Folder| {
                    let link = path.join(&folder.name);
                    symlink(&folder.path, &link)?;
                    Ok(Folder {
                        name: folder.name.clone(),
                        path: link,
                    })
                };
                several
                    .iter()
                    .map(link)
                    .collect::<std::io::Result<Vec<_>>>()?
            }
        };
        devices.insert(device_id.to_string(), Named { path, folders });
        Ok(())
    }

    /// Returns whether there was one.
    pub(super) fn remove(&self, device_id: &str) -> bool {
        remove_links(self.lock().remove(device_id))
    }

    /// Remove what a daemon that was killed left.
    pub(super) fn clear(&self) {
        self.lock().clear();
        // Never follows the links.
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// The folder named after the device, and what is in it.
    pub(super) fn get(&self, device_id: &str) -> Option<(PathBuf, Vec<Folder>)> {
        let named = self.lock().get(device_id).cloned();
        named.map(|named| (named.path, named.folders))
    }

    pub(super) fn all(&self) -> Vec<PathBuf> {
        self.lock().values().map(|d| d.path.clone()).collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Named>> {
        self.devices.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn remove_links(named: Option<Named>) -> bool {
    // Removes links without following them, and the folder that held them.
    named.is_some_and(|named| std::fs::remove_dir_all(&named.path).is_ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn offers(paths: &[&str], names: &[&str]) -> SftpConnectionInfo {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        SftpConnectionInfo {
            multi_paths: owned(paths),
            path_names: owned(names),
            ..Default::default()
        }
    }

    fn named(folders: &[Folder]) -> Vec<(&str, &str)> {
        let pair = folders.iter();
        pair.map(|f| (f.name.as_str(), f.path.to_str().unwrap()))
            .collect()
    }

    #[test]
    fn every_storage_has_the_name_the_device_gives_it() {
        let info = offers(
            &["/storage/emulated/0", "/storage/12-34", "/a/b", "/c"],
            &["Internal storage", "SD/card", "SD/card"],
        );
        assert_eq!(
            named(&folders(Path::new("/m"), &info)),
            [
                ("Internal storage", "/m/storage/emulated/0"),
                ("SD_card", "/m/storage/12-34"),
                ("SD_card (2)", "/m/a/b"),
                ("c", "/m/c"),
            ]
        );
    }

    #[test]
    fn a_path_outside_the_mount_is_left_out() {
        let info = offers(&["/../../home", "etc", "/ok/..", "/a\0", "/ok"], &[]);
        assert_eq!(named(&folders(Path::new("/m"), &info)), [("ok", "/m/ok")]);
    }

    #[test]
    fn a_device_that_names_none_has_its_files_and_camera() {
        assert_eq!(
            named(&folders(Path::new("/m"), &offers(&[], &[]))),
            [("All files", "/m/"), ("Camera pictures", "/m/DCIM/Camera")]
        );
    }

    fn folder(name: &str, path: &Path) -> Folder {
        Folder {
            name: name.to_string(),
            path: path.to_path_buf(),
        }
    }

    #[test]
    fn the_links_lead_to_the_files_and_go_without_them() {
        let temp = tempfile::tempdir().unwrap();
        let (one, two) = (temp.path().join("1"), temp.path().join("2"));
        for storage in [&one, &two] {
            std::fs::create_dir(storage).unwrap();
            std::fs::write(storage.join("photo"), "x").unwrap();
        }
        let by_name = ByName::new(temp.path().join("devices"));
        let root = by_name.root().to_path_buf();
        let both = vec![folder("Phone", &one), folder("SD", &two)];
        by_name.add("a", "Galaxy", both.clone()).unwrap();
        by_name
            .add("b", "Galaxy", vec![folder("All", &one)])
            .unwrap();
        for file in ["Galaxy/Phone/photo", "Galaxy/SD/photo", "Galaxy (2)/photo"] {
            assert!(root.join(file).is_file(), "{file}");
        }
        let (path, folders) = by_name.get("a").unwrap();
        assert_eq!(path, root.join("Galaxy"));
        assert_eq!(folders[1], folder("SD", &root.join("Galaxy/SD")));
        assert_eq!(by_name.get("b").unwrap().1[0].path, root.join("Galaxy (2)"));

        // Another mount of the same device takes the place of the first.
        by_name.add("a", "Renamed", both).unwrap();
        assert!(!root.join("Galaxy").exists());
        assert_eq!(
            by_name.all(),
            [root.join("Renamed"), root.join("Galaxy (2)")]
        );

        assert!(by_name.remove("a"));
        assert!(!by_name.remove("a"));
        assert_eq!(by_name.all(), [root.join("Galaxy (2)")]);
        ByName::new(root.clone()).clear();
        assert!(!root.exists());
        for storage in [&one, &two] {
            assert!(storage.join("photo").is_file(), "the files stay");
        }
    }
}
