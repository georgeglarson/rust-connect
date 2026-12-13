//! What plugins keep of a device while it is away
//!
//! Single Responsibility: one folder per device with small files that only
//! the user can read, written in the background so that nothing waits for
//! the disk. Of two versions of a file the last one given is what stays.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::warn;

/// Cheap to clone; all clones are the same store.
#[derive(Clone)]
pub(crate) struct KeptFiles(Arc<Store>);

struct Store {
    folder: PathBuf,
    waiting: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    /// Their folders go before anything is written.
    forgotten: HashSet<String>,
    /// By device and file; none removes the file.
    files: HashMap<(String, String), Option<Vec<u8>>>,
    /// Somebody is at it, and looks again before they stop.
    being_written: bool,
}

impl KeptFiles {
    pub(crate) fn new(folder: PathBuf) -> Self {
        let waiting = Mutex::default();
        Self(Arc::new(Store { folder, waiting }))
    }

    /// Where a device's files are.
    pub(crate) fn folder_of(&self, device_id: &str) -> PathBuf {
        self.0.folder.join(file_name(device_id))
    }

    /// The files left by the last run: device, file name and content.
    pub(crate) fn load(&self) -> Vec<(String, String, Vec<u8>)> {
        let mut found = Vec::new();
        for (device, folder) in entries(&self.0.folder) {
            for (name, path) in entries(&folder) {
                if name.ends_with(TEMPORARY) || !path.is_file() {
                    continue;
                }
                match std::fs::read(&path) {
                    Ok(content) => found.push((device.clone(), name, content)),
                    Err(e) => say_failed(&path, &e),
                }
            }
        }
        found
    }

    /// Write a file, or remove it when there is no content.
    pub(crate) fn set(&self, device_id: &str, name: &str, content: Option<Vec<u8>>) {
        let key = (file_name(device_id), file_name(name));
        self.0.lock().files.insert(key, content);
        self.write();
    }

    /// Remove everything kept of a device.
    pub(crate) fn forget(&self, device_id: &str) {
        let device = file_name(device_id);
        let mut waiting = self.0.lock();
        waiting.files.retain(|(of, _), _| *of != device);
        waiting.forgotten.insert(device);
        drop(waiting);
        self.write();
    }

    fn write(&self) {
        if std::mem::replace(&mut self.0.lock().being_written, true) {
            return;
        }
        let store = self.0.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(move || store.write_what_waits());
            }
            Err(_) => store.write_what_waits(),
        }
    }
}

const TEMPORARY: &str = ".tmp";

impl Store {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_what_waits(&self) {
        loop {
            let (forgotten, files) = {
                let mut waiting = self.lock();
                if waiting.forgotten.is_empty() && waiting.files.is_empty() {
                    waiting.being_written = false;
                    return;
                }
                (
                    std::mem::take(&mut waiting.forgotten),
                    std::mem::take(&mut waiting.files),
                )
            };
            for device in forgotten {
                let folder = self.folder.join(device);
                gone_or_said(&folder, std::fs::remove_dir_all(&folder));
            }
            for ((device, name), content) in files {
                let path = self.folder.join(device).join(name);
                match content {
                    None => gone_or_said(&path, std::fs::remove_file(&path)),
                    Some(content) => {
                        if let Err(e) = write_private(&path, &content) {
                            say_failed(&path, &e);
                        }
                    }
                }
            }
        }
    }
}

fn gone_or_said(path: &Path, removed: std::io::Result<()>) {
    if let Err(e) = removed {
        if e.kind() != std::io::ErrorKind::NotFound {
            say_failed(path, &e);
        }
    }
}

fn say_failed(path: &Path, error: &std::io::Error) {
    warn!(
        path = %path.display(),
        error = %error,
        event = "kept_file_failed",
        "Could not keep, read or remove a file of a device"
    );
}

/// Whoever reads it finds the old content or the new, never half of it.
pub(crate) fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        make_private_folder(folder)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(TEMPORARY);
    let temporary = PathBuf::from(temporary);
    let mut file = std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(content)?;
    std::fs::rename(&temporary, path)
}

pub(crate) fn make_private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(folder)?;
    // One that was there may be open to others.
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
}

fn entries(folder: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((entry.file_name().into_string().ok()?, entry.path()))
        })
        .collect()
}

/// A name that comes from a device, as the name of one file: what is not a
/// letter, digit, `-`, `_` or a `.` inside it is written as `%XX`, and one
/// too long for a file is cut and told apart by its checksum.
pub(crate) fn file_name(name: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut out = String::new();
    for (i, byte) in name.bytes().enumerate() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => out.push(byte.into()),
            b'.' if i > 0 => out.push('.'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    if out.is_empty() {
        return "%".to_string();
    }
    if out.len() > LONGEST || out.ends_with(TEMPORARY) {
        out.truncate(LONGEST - 65);
        out.push('%');
        for byte in Sha256::digest(name.as_bytes()) {
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

/// Leaves room for an ending; file systems take 255.
const LONGEST: usize = 200;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const A: &str = "device-a";

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn what_is_kept_is_there_for_the_next_run_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("kept");
        let kept = KeptFiles::new(root.clone());
        kept.set(A, "1", Some(b"old".to_vec()));
        kept.set(A, "1", Some(b"new".to_vec()));
        kept.set(A, "../2", Some(b"two".to_vec()));
        kept.set("device-b", "1", Some(b"b".to_vec()));
        kept.set("device-b", "1", None);
        let folder = kept.folder_of(A);
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join("1")), 0o600);
        std::fs::write(folder.join("3.tmp"), "half").unwrap();
        std::fs::create_dir(folder.join("more")).unwrap();

        let mut found = KeptFiles::new(root.clone()).load();
        found.sort();
        let file = |name: &str, content: &str| (A.to_string(), name.into(), content.into());
        assert_eq!(found, [file("%2E.%2F2", "two"), file("1", "new")]);

        kept.forget(A);
        assert!(!folder.exists());
        assert!(KeptFiles::new(root).load().is_empty());
    }

    /// The last word counts, whatever is being written meanwhile.
    #[tokio::test]
    async fn the_last_version_wins_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let kept = KeptFiles::new(dir.path().to_path_buf());
        for i in 0..200 {
            kept.set(A, "1", Some(format!("{i}").into_bytes()));
            if i == 150 {
                kept.set(A, "before", Some(Vec::new()));
                kept.forget(A);
            }
        }
        while kept.0.lock().being_written {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert_eq!(kept.load(), [(A.to_string(), "1".into(), b"199".to_vec())]);
    }

    /// A left-over may be anybody's to read.
    #[test]
    fn a_folder_that_was_open_to_others_is_not_any_more() {
        let dir = tempfile::tempdir().unwrap();
        let open = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(dir.path(), open).unwrap();
        make_private_folder(dir.path()).unwrap();
        assert_eq!(mode(dir.path()), 0o700);
    }

    #[test]
    fn a_left_over_half_file_does_not_lend_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("a.tmp");
        std::fs::write(&left, "half").unwrap();
        std::fs::set_permissions(&left, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&dir.path().join("a"), b"x").unwrap();
        assert_eq!(mode(&dir.path().join("a")), 0o600);
    }

    #[test]
    fn any_name_is_the_name_of_one_file() {
        assert_eq!(file_name("PART_1-2.jpg"), "PART_1-2.jpg");
        assert_eq!(file_name(".."), "%2E.");
        assert_eq!(file_name("a/é"), "a%2F%C3%A9");
        assert_eq!(file_name(""), "%");
        let long = |end: &str| file_name(&format!("{}{end}", "é".repeat(300)));
        assert_eq!(long("a").len(), LONGEST);
        assert_ne!(long("a"), long("b"));
        assert!(!file_name("a.tmp").ends_with(TEMPORARY));
    }
}
