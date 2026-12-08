//! Shown-notification file store
//!
//! Single Responsibility: Read and write the file that remembers which
//! desktop notifications were shown before the last restart.
//!
//! The file holds a hash of what was shown, never the content: no
//! titles, no texts, no popup ids. A notification id and a content hash
//! are enough to answer "did we already pop this up?".

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// The version of the saved file this build writes and understands. A
/// file with another version is ignored — its contents mean something
/// else. Version 1 used `DefaultHasher` for the content signature,
/// which may change between Rust releases, so a version-1 file is
/// ignored like any other version.
pub(super) const SHOWN_FILE_VERSION: u32 = 2;

/// The saved memory: which notifications were shown, and until when we
/// remember them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ShownFile {
    /// The format version.
    pub(super) version: u32,
    /// The remembered notifications.
    pub(super) entries: Vec<ShownFileEntry>,
}

/// One remembered notification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ShownFileEntry {
    /// The device that sent it.
    pub(super) device_id: String,
    /// The phone's notification id.
    pub(super) id: String,
    /// Hash of the visible content — enough to tell "same content" from
    /// "changed content", useless for reconstructing what was said.
    pub(super) signature: u64,
    /// When we stop remembering it (unix seconds).
    pub(super) expires_unix: u64,
}

/// Read the saved memory.
///
/// `Ok(None)` means there is no file yet — that is not an error, it is a
/// daemon that has never saved anything. `Err` means the file is there
/// but we cannot use it (unreadable, corrupt, or written by another
/// version).
pub(super) fn read_shown_file(path: &Path) -> Result<Option<ShownFile>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read failed: {e}")),
    };
    let file: ShownFile =
        serde_json::from_slice(&bytes).map_err(|e| format!("parse failed: {e}"))?;
    if file.version != SHOWN_FILE_VERSION {
        return Err(format!("unsupported file version {}", file.version));
    }
    Ok(Some(file))
}

/// Write the saved memory.
///
/// The write is atomic: the bytes go to a temporary file next to the
/// memory, are flushed to disk, and only then replace it. A crash
/// mid-write leaves the previous file intact.
///
/// Two daemons of the same user each write a whole file under their own
/// temporary name (`<path>.<pid>.<n>.tmp`); the last rename wins.
pub(super) fn write_shown_file(path: &Path, file: &ShownFile) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
        }
    }
    let bytes = serde_json::to_vec(file)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = tmp_path(path);
    // `create_new` never follows a symlink and never truncates a name
    // that is already taken: a planted file is an error, not a target.
    let mut handle = open_private_new(&tmp)?;
    let written = (|| -> std::io::Result<()> {
        handle.write_all(&bytes)?;
        handle.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        drop(handle);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    drop(handle);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Open the temporary file for writing, owner-only, and never following
/// a symlink.
#[cfg(unix)]
fn open_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Open the temporary file for writing, and never following a symlink.
#[cfg(not(unix))]
fn open_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Where the shown-notification memory lives, or `None` when there is
/// nowhere to put it.
///
/// The pure part of the path: an empty runtime directory means there is
/// nowhere to put it.
fn shown_memory_path(runtime_dir: Option<&str>) -> Option<PathBuf> {
    let dir = runtime_dir.filter(|dir| !dir.is_empty())?;
    Some(
        PathBuf::from(dir)
            .join("rust-connect")
            .join("notifications-shown.json"),
    )
}

/// Where the shown-notification memory lives, or `None` when there is
/// nowhere to put it.
pub(crate) fn shown_memory_path_from_env() -> Option<PathBuf> {
    let path = shown_memory_path(std::env::var("XDG_RUNTIME_DIR").ok().as_deref());
    #[cfg(any(test, feature = "test-helpers"))]
    {
        // A test build must never touch the running daemon's file.
        drop(path);
        None
    }
    #[cfg(not(any(test, feature = "test-helpers")))]
    {
        if path.is_none() {
            tracing::warn!(
                event = "notification_memory_unavailable",
                "XDG_RUNTIME_DIR is not set; the shown-notification memory will not survive a restart"
            );
        }
        path
    }
}

/// The temporary file an atomic write goes through.
///
/// `<path>.<pid>.<n>.tmp`: the pid keeps two daemons of the same user
/// apart, the counter keeps two writes of the same daemon apart.
fn tmp_path(path: &Path) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    tmp_path_for(path, n)
}

/// The temporary file the NEXT write would use, without claiming it.
///
/// Only a test needs this: it plants a symlink at the name and checks
/// that the write refuses it.
#[cfg(test)]
fn next_tmp_path(path: &Path) -> PathBuf {
    tmp_path_for(path, TMP_COUNTER.load(Ordering::Relaxed))
}

/// The temporary file name for a given counter value.
fn tmp_path_for(path: &Path, n: u64) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{}.{}.tmp", std::process::id(), n));
    PathBuf::from(name)
}

/// Makes every temporary file name of this process unique.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    fn entry(id: &str) -> ShownFileEntry {
        ShownFileEntry {
            device_id: "devabcdef0123456789abcdef0123aaaa".to_string(),
            id: id.to_string(),
            signature: 42,
            expires_unix: 1_700_000_000,
        }
    }

    /// The memory lives in the runtime directory, in a directory of its
    /// own. An empty runtime directory means there is nowhere to put it.
    #[test]
    fn test_the_memory_path_is_inside_the_runtime_directory() {
        assert_eq!(
            shown_memory_path(Some("/run/user/1000")),
            Some(PathBuf::from(
                "/run/user/1000/rust-connect/notifications-shown.json"
            ))
        );
        assert_eq!(shown_memory_path(Some("")), None);
        assert_eq!(shown_memory_path(None), None);
    }

    /// A file that is not there is not a failure: the daemon has simply
    /// never saved anything.
    #[test]
    fn test_read_missing_file_is_not_an_error() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        assert!(
            read_shown_file(&path)
                .expect("a missing file must not fail")
                .is_none(),
            "a missing file must read as nothing saved"
        );
    }

    /// A file we cannot parse is an error, not an empty memory: silently
    /// ignoring it would let every notification pop up again.
    #[test]
    fn test_read_corrupt_file_is_an_error() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        std::fs::write(&path, b"{not json at all").expect("write");
        assert!(
            read_shown_file(&path).is_err(),
            "a corrupt file must be an error, not an empty memory"
        );
    }

    /// A file from another version means something else; we cannot read
    /// it, and we must not pretend it was empty.
    #[test]
    fn test_read_unknown_version_is_an_error() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        write_shown_file(
            &path,
            &ShownFile {
                version: SHOWN_FILE_VERSION + 1,
                entries: vec![],
            },
        )
        .expect("write");
        assert!(
            read_shown_file(&path).is_err(),
            "an unknown version must be an error, not an empty memory"
        );
    }

    /// What we write is what we read back.
    #[test]
    fn test_write_then_read_round_trips() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let file = ShownFile {
            version: SHOWN_FILE_VERSION,
            entries: vec![entry("n1"), entry("n2")],
        };
        write_shown_file(&path, &file).expect("write");

        let read = read_shown_file(&path)
            .expect("read must not fail")
            .expect("the file must be there");
        assert_eq!(read.version, SHOWN_FILE_VERSION);
        assert_eq!(read.entries.len(), 2);
        assert_eq!(read.entries[0].id, "n1");
        assert_eq!(read.entries[1].id, "n2");
        assert_eq!(read.entries[0].signature, 42);
    }

    /// Two writes in a row must both succeed, and neither may leave a
    /// temporary file behind.
    #[test]
    fn test_two_writes_in_a_row_leave_no_temporary_file() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let file = ShownFile {
            version: SHOWN_FILE_VERSION,
            entries: vec![entry("n1")],
        };
        write_shown_file(&path, &file).expect("first write");
        write_shown_file(&path, &file).expect("second write");

        let leftovers: Vec<String> = std::fs::read_dir(temp.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temporary file may be left behind: {leftovers:?}"
        );
    }

    /// A symlink planted at the temporary name must not be written
    /// through: the write fails, and the file the symlink points at is
    /// untouched.
    #[cfg(unix)]
    #[test]
    fn test_a_symlink_at_the_temporary_name_is_not_written_through() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let outside = temp.path().join("outside.json");
        std::fs::write(&outside, b"untouched").expect("write the outside file");

        let file = ShownFile {
            version: SHOWN_FILE_VERSION,
            entries: vec![entry("n1")],
        };

        // The counter is process-wide, so another test's write can take
        // the value we peeked: try again until the write hits our name.
        let mut outcome = Ok(());
        for _ in 0..8 {
            let planted = next_tmp_path(&path);
            // A previous round may have left the name taken.
            let _ = std::fs::remove_file(&planted);
            std::os::unix::fs::symlink(&outside, &planted).expect("plant the symlink");
            outcome = write_shown_file(&path, &file);
            if outcome.is_err() {
                break;
            }
        }

        let error = outcome.expect_err("the write must refuse a symlink at its temporary name");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::AlreadyExists,
            "the write must fail because the name is taken, got {error}"
        );
        assert_eq!(
            std::fs::read(&outside).expect("read"),
            b"untouched",
            "the file the symlink points at must be untouched"
        );
    }

    /// The memory says which notifications were shown — it is not a
    /// secret, but it is also not something other users on the machine
    /// have any business reading.
    #[test]
    fn test_saved_file_is_private_and_its_directory_is_owner_only() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("rust-connect").join("shown.json");
        write_shown_file(
            &path,
            &ShownFile {
                version: SHOWN_FILE_VERSION,
                entries: vec![entry("n1")],
            },
        )
        .expect("write");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&path)
                .expect("stat file")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600, "the saved memory must be owner-only");
            let dir_mode = std::fs::metadata(path.parent().expect("parent"))
                .expect("stat dir")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "the directory must be owner-only");
        }
    }
}
