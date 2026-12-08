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
/// The write is atomic: the bytes go to `<path>.tmp`, are flushed to
/// disk, and only then replace `path`. A crash mid-write leaves the
/// previous file intact.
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
    // A leftover temporary file from an earlier run would keep its old
    // mode; remove it so the one we create is the one we asked for.
    let _ = std::fs::remove_file(&tmp);
    {
        let mut handle = open_private(&tmp)?;
        handle.write_all(&bytes)?;
        handle.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Open the temporary file for writing, owner-only.
#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

/// Open the temporary file for writing.
#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

/// Where the shown-notification memory lives, or `None` when there is
/// nowhere to put it.
pub(crate) fn shown_memory_path_from_env() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        // A test build must never touch the running daemon's file.
        None
    }
    #[cfg(not(any(test, feature = "test-helpers")))]
    {
        let dir = std::env::var("XDG_RUNTIME_DIR").ok()?;
        if dir.is_empty() {
            return None;
        }
        Some(
            PathBuf::from(dir)
                .join("rust-connect")
                .join("notifications-shown.json"),
        )
    }
}

/// The temporary file an atomic write goes through: `<path>.tmp`.
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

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

    /// The file holds a memory of hashes, not of content: the bytes must
    /// not carry the notification's text.
    #[test]
    fn test_saved_bytes_carry_no_content() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        write_shown_file(
            &path,
            &ShownFile {
                version: SHOWN_FILE_VERSION,
                entries: vec![entry("n1")],
            },
        )
        .expect("write");
        let bytes = std::fs::read(&path).expect("read");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("title") && !text.contains("text"),
            "the saved memory must not carry notification content: {text}"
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
