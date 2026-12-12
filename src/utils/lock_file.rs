//! One daemon per data directory
//!
//! Single Responsibility: hold a lock that a second daemon finds taken. Two
//! would be the same device to every phone and write over each other's
//! files. The port no longer stands in for it: one that is taken makes the
//! daemon use the next.

use std::fs::{File, TryLockError};
use std::path::Path;

use crate::utils::errors::{Error, Result};

/// Held until dropped, and given up by the system if the process dies.
#[derive(Debug)]
pub struct LockFile(#[allow(dead_code)] File);

impl LockFile {
    pub fn take(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("lock");
        let file = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| Error::io(e.to_string(), Some(path.display().to_string())))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(Error::ConfigError(format!(
                    "another rust-connect instance is already running with {}",
                    data_dir.display()
                )))
            }
            // A file system without locks is no reason not to run.
            Err(TryLockError::Error(e)) => {
                tracing::warn!(path = %path.display(), error = %e, event = "lock_unavailable", "Cannot tell whether another daemon uses this data directory")
            }
        }
        Ok(Self(file))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn a_data_directory_has_one_daemon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = LockFile::take(dir.path()).expect("nobody else");
        let error = LockFile::take(dir.path()).expect_err("taken");
        assert!(error.to_string().contains("already running"), "{error}");
        drop(first);
        LockFile::take(dir.path()).expect("free again");
    }
}
