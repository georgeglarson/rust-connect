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

/// Ours are in English here, for programs that ask by name. They are
/// translated where they are shown.
const ALL_FILES: &str = text!("All files");

/// More than any device has.
const MOST_FOLDERS: usize = 64;

/// What is at `mount_point` once the device's files are mounted there.
pub(super) fn folders(mount_point: &Path, info: &SftpConnectionInfo) -> Vec<Folder> {
    let at = |name: &str, path: &str| Folder {
        name: name.to_string(),
        path: mount_point.join(path.trim_start_matches('/')),
    };
    if info.multi_paths.is_empty() {
        // As kdeconnect-kde (sftpplugin.cpp, receivePacket).
        return vec![
            at(ALL_FILES, ""),
            at(text!("Camera pictures"), "DCIM/Camera"),
        ];
    }
    let mut folders: Vec<Folder> = Vec::new();
    for (i, path) in info.multi_paths.iter().enumerate().take(MOST_FOLDERS) {
        if !stays_inside(path) {
            continue;
        }
        let last = || path.rsplit('/').find(|part| !part.is_empty());
        let name = info.path_names.get(i).map(String::as_str);
        let name = name.filter(|name| !name.trim().is_empty()).or_else(last);
        let name = one_name(name.unwrap_or(ALL_FILES));
        let name = free_name(&name, |name| folders.iter().any(|f| f.name == name));
        folders.push(at(&name, path));
    }
    if folders.is_empty() {
        let shown = Some(info.path.as_str()).filter(|path| stays_inside(path));
        folders.push(at(ALL_FILES, shown.unwrap_or_default()));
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
    /// Where the devices are mounted: our links lead there.
    mounts: PathBuf,
    devices: std::sync::Mutex<BTreeMap<String, Named>>,
}

#[derive(Debug, Clone)]
struct Named {
    path: PathBuf,
    folders: Vec<Folder>,
}

impl ByName {
    pub(super) fn new(root: PathBuf, mounts: PathBuf) -> Self {
        Self {
            root,
            mounts,
            devices: Default::default(),
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Make the folder for a device. One with a single storage is that
    /// storage, so that its files are there at once. After an error there is
    /// none for the device.
    pub(super) fn add(
        &self,
        device_id: &str,
        name: &str,
        folders: Vec<Folder>,
    ) -> std::io::Result<()> {
        let mut devices = self.lock();
        if let Some(old) = devices.remove(device_id) {
            self.remove_ours(&old.path);
        }
        std::fs::create_dir_all(&self.root)?;
        let taken = |name: &str| {
            let path = self.root.join(name);
            // It may be left by a daemon that was killed.
            devices.values().any(|d| d.path == path) || !self.remove_ours(&path)
        };
        let path = self.root.join(free_name(&one_name(name), taken));
        let folders = link(&path, folders).inspect_err(|_| {
            self.remove_ours(&path);
        })?;
        devices.insert(device_id.to_string(), Named { path, folders });
        Ok(())
    }

    /// Returns whether there was one.
    pub(super) fn remove(&self, device_id: &str) -> bool {
        let old = self.lock().remove(device_id);
        old.inspect(|old| {
            self.remove_ours(&old.path);
        })
        .is_some()
    }

    /// Remove what a daemon that was killed left.
    pub(super) fn clear(&self) {
        self.lock().clear();
        let left = std::fs::read_dir(&self.root).into_iter().flatten();
        for entry in left.flatten() {
            self.remove_ours(&entry.path());
        }
        let _ = std::fs::remove_dir(&self.root);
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

    /// Remove a link of ours, or a folder with nothing but those in it.
    /// Anything else is someone's, and stays. Returns whether the path is
    /// free.
    fn remove_ours(&self, path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let is_ours =
            |link: &Path| std::fs::read_link(link).is_ok_and(|to| to.starts_with(&self.mounts));
        let Ok(about) = std::fs::symlink_metadata(path) else {
            return true;
        };
        if !about.is_dir() {
            return is_ours(path) && std::fs::remove_file(path).is_ok();
        }
        let links: Vec<PathBuf> = std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_ours(path))
            .collect();
        if !links.is_empty() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        }
        for link in links {
            let _ = std::fs::remove_file(link);
        }
        std::fs::remove_dir(path).is_ok()
    }
}

/// Make `path` lead to the folders. Returns where each is now.
fn link(path: &Path, folders: Vec<Folder>) -> std::io::Result<Vec<Folder>> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    Ok(match folders.as_slice() {
        [only] => {
            symlink(&only.path, path)?;
            vec![Folder {
                name: only.name.clone(),
                path: path.to_path_buf(),
            }]
        }
        several => {
            std::fs::create_dir(path)?;
            let link = |folder: &Folder| {
                let link = path.join(&folder.name);
                symlink(&folder.path, &link)?;
                Ok(Folder {
                    name: folder.name.clone(),
                    path: link,
                })
            };
            let links = several.iter().map(link).collect::<std::io::Result<_>>();
            // A file put beside them would not be on the device.
            let only_read = std::fs::Permissions::from_mode(0o500);
            std::fs::set_permissions(path, only_read)?;
            links?
        }
    })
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
        let none = folders(Path::new("/m"), &offers(&["/../../home"], &[]));
        assert_eq!(named(&none), [("All files", "/m/")]);
        let info = SftpConnectionInfo {
            path: "/sdcard".to_string(),
            ..offers(&["/../../home"], &[])
        };
        let none = folders(Path::new("/m"), &info);
        assert_eq!(named(&none), [("All files", "/m/sdcard")]);
    }

    #[test]
    fn a_device_that_names_none_has_its_files_and_camera() {
        assert_eq!(
            named(&folders(Path::new("/m"), &offers(&[], &[]))),
            [("All files", "/m/"), ("Camera pictures", "/m/DCIM/Camera")]
        );
    }

    #[test]
    fn no_more_folders_than_a_device_can_have() {
        let info = offers(&["/a"; MOST_FOLDERS + 1], &[]);
        assert_eq!(folders(Path::new("/m"), &info).len(), MOST_FOLDERS);
    }

    #[test]
    fn what_someone_put_beside_the_links_stays() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("devices");
        let by_name = ByName::new(root.clone(), temp.path().into());
        let both = || vec![folder("Phone", temp.path()), folder("SD", temp.path())];
        by_name.add("a", "Galaxy", both()).unwrap();
        let file = root.join("Galaxy/mine");
        // root may write everywhere; nobody else can.
        let _ = std::fs::write(&file, "x");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(root.join("Galaxy"))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o777, 0o500);
        let all = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(root.join("Galaxy"), all).unwrap();
        std::fs::write(&file, "x").unwrap();
        assert!(by_name.remove("a"), "it is not listed any more");
        ByName::new(root.clone(), temp.path().into()).clear();
        assert!(file.is_file());
        assert!(!root.join("Galaxy/SD").exists());
        by_name.add("a", "Galaxy", both()).unwrap();
        assert_eq!(by_name.get("a").unwrap().0, root.join("Galaxy (2)"));
        assert!(file.is_file());
    }

    #[test]
    fn only_links_into_the_mounts_are_ours() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let (root, mounts) = (temp.path().join("devices"), temp.path().join("mounts"));
        std::fs::create_dir_all(root.join("Galaxy")).unwrap();
        symlink(temp.path(), root.join("Galaxy/mine")).unwrap();
        symlink(temp.path(), root.join("Phone")).unwrap();
        std::fs::write(root.join("File"), "x").unwrap();
        let mode = std::fs::Permissions::from_mode(0o640);
        std::fs::set_permissions(root.join("File"), mode).unwrap();
        // This one a daemon that was killed left.
        symlink(mounts.join("sftp-a"), root.join("Old")).unwrap();

        let by_name = ByName::new(root.clone(), mounts.clone());
        by_name.clear();
        assert!(!root.join("Old").is_symlink());
        for (name, gets) in [
            ("Galaxy", "Galaxy (2)"),
            ("Phone", "Phone (2)"),
            ("File", "File (2)"),
        ] {
            let all = vec![folder("All", &mounts.join("sftp-a"))];
            by_name.add("a", name, all).unwrap();
            assert_eq!(by_name.get("a").unwrap().0, root.join(gets));
        }
        assert!(root.join("Galaxy/mine").is_symlink() && root.join("Phone").is_symlink());
        let about = std::fs::metadata(root.join("File")).unwrap();
        assert_eq!(about.permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn what_could_not_be_made_leaves_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let by_name = ByName::new(temp.path().join("devices"), temp.path().into());
        let both = vec![folder("Phone", temp.path()), folder("SD", temp.path())];
        by_name.add("a", "Galaxy", both).unwrap();
        let twice = vec![folder("Phone", temp.path()), folder("Phone", temp.path())];
        assert!(by_name.add("a", "Galaxy", twice).is_err());
        assert!(by_name.all().is_empty());
        assert!(!by_name.root().join("Galaxy").exists());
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
        let by_name = ByName::new(temp.path().join("devices"), temp.path().into());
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
        ByName::new(root.clone(), temp.path().into()).clear();
        assert!(!root.exists());
        for storage in [&one, &two] {
            assert!(storage.join("photo").is_file(), "the files stay");
        }
    }
}
