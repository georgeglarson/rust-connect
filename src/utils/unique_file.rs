//! Unique destination files
//!
//! Single Responsibility: create a file at a path that is guaranteed NOT
//! to clobber an existing entry — the exclusive-create half of the payload
//! receive path, and the share plugin's staging-file path.

use crate::utils::errors::{Error, Result};

pub(crate) async fn create_destination(path: &std::path::Path) -> Result<tokio::fs::File> {
    tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(|e| {
            Error::io(
                format!("Failed to create destination file: {}", e),
                Some(path.display().to_string()),
            )
        })
}

fn collision_candidate(path: &std::path::Path, copy: usize) -> std::path::PathBuf {
    if copy == 0 {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("shared_file");
    let extension = path.extension().and_then(|value| value.to_str());
    let filename = match extension {
        Some(extension) => format!("{stem} ({copy}).{extension}"),
        None => format!("{stem} ({copy})"),
    };
    path.with_file_name(filename)
}

/// Create `desired_path` exclusively, falling back to `name (1)`, `name (2)`
/// … on collision. Shared with the share plugin's text path, which needs the
/// same never-clobber guarantee for a file it writes directly rather than
/// receiving over a payload socket.
pub(crate) async fn create_unique_destination(
    desired_path: &std::path::Path,
) -> Result<(tokio::fs::File, std::path::PathBuf)> {
    for copy in 0..10_000 {
        let candidate = collision_candidate(desired_path, copy);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
            .await
        {
            Ok(file) => return Ok((file, candidate)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(Error::io(
                    format!("Failed to create destination file: {error}"),
                    Some(format!("{candidate:?}")),
                ));
            }
        }
    }
    Err(Error::io(
        "Failed to choose a unique destination filename".to_string(),
        Some(format!("{desired_path:?}")),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use tempfile::TempDir;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn test_destination_creation_refuses_existing_file() {
        let temp = TempDir::new().expect("tempdir");
        let destination = temp.path().join("report.pdf");
        tokio::fs::write(&destination, b"keep me").await.unwrap();

        assert!(create_destination(&destination).await.is_err());
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"keep me");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_destination_creation_refuses_symlink() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().expect("tempdir");
        let target = temp.path().join("target");
        let destination = temp.path().join("shared-name");
        tokio::fs::write(&target, b"keep me").await.unwrap();
        symlink(&target, &destination).unwrap();

        assert!(create_destination(&destination).await.is_err());
        assert_eq!(tokio::fs::read(&target).await.unwrap(), b"keep me");
    }

    #[tokio::test]
    async fn test_unique_destination_preserves_existing_file() {
        let temp = TempDir::new().expect("tempdir");
        let desired = temp.path().join("report.pdf");
        tokio::fs::write(&desired, b"original").await.unwrap();

        let (mut file, selected) = create_unique_destination(&desired).await.unwrap();
        file.write_all(b"second").await.unwrap();
        file.shutdown().await.unwrap();

        assert_eq!(selected, temp.path().join("report (1).pdf"));
        assert_eq!(tokio::fs::read(&desired).await.unwrap(), b"original");
        assert_eq!(tokio::fs::read(&selected).await.unwrap(), b"second");
    }

    // -- T5 (OpenProject #172): a create failure that is NOT a name
    // collision must not be retried as one.

    /// The name is the phone's: in the error, which is logged, it must not
    /// start a new line.
    #[tokio::test]
    async fn test_a_line_break_in_the_name_is_escaped_in_the_error() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let desired = dir.path().join("a\0\nERROR forged");
        let error = create_unique_destination(&desired)
            .await
            .expect_err("a name with a NUL cannot be created");
        assert!(!error.to_string().contains('\n'), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_unique_destination_permission_failure_is_not_treated_as_collision() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().expect("tempdir");
        let directory = temp.path().join("read-only");
        tokio::fs::create_dir(&directory).await.unwrap();
        tokio::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555))
            .await
            .unwrap();

        // A privileged process ignores the directory's write bit, so the
        // create would succeed and the permission path could not be
        // exercised at all. Probe for that instead of guessing from the uid.
        let probe = directory.join("probe");
        let probe_created = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .await
            .is_ok();
        if probe_created {
            tokio::fs::remove_file(&probe).await.ok();
            tokio::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
            println!(
                "skipping: this process can create files in a read-only directory (privileged)"
            );
            return;
        }

        let desired = directory.join("report.pdf");
        let error = create_unique_destination(&desired)
            .await
            .expect_err("a read-only directory must fail the create");
        let rendered = error.to_string();

        // The create failure is reported as itself, naming the FIRST
        // candidate: it is not a name collision, so it must not be retried
        // against "report (1).pdf".
        assert!(
            rendered.contains("Failed to create destination file"),
            "the underlying create failure must be reported: {rendered}"
        );
        assert!(
            rendered.ends_with(&format!("{desired:?}")),
            "the error must name the first candidate: {rendered}"
        );
        let first_collision = directory.join("report (1).pdf");
        assert!(
            !rendered.contains(&first_collision.display().to_string()),
            "a permission failure must not be retried as a name collision: {rendered}"
        );

        // Restore the write bit so the temp dir can be cleaned up.
        tokio::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_unique_destination_collision_uses_first_candidate() {
        let temp = TempDir::new().expect("tempdir");
        let desired = temp.path().join("report.pdf");
        tokio::fs::write(&desired, b"original").await.unwrap();

        let (mut file, selected) = create_unique_destination(&desired).await.unwrap();
        file.write_all(b"second").await.unwrap();
        file.shutdown().await.unwrap();

        assert_eq!(
            selected,
            temp.path().join("report (1).pdf"),
            "an existing name must fall back to the FIRST collision candidate"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_unique_destination_skips_symlink_without_following_it() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().expect("tempdir");
        let target = temp.path().join("target");
        let desired = temp.path().join("report.pdf");
        tokio::fs::write(&target, b"original").await.unwrap();
        symlink(&target, &desired).unwrap();

        let (mut file, selected) = create_unique_destination(&desired).await.unwrap();
        file.write_all(b"safe copy").await.unwrap();
        file.shutdown().await.unwrap();

        assert_eq!(selected, temp.path().join("report (1).pdf"));
        assert_eq!(tokio::fs::read(&target).await.unwrap(), b"original");
        assert_eq!(tokio::fs::read(&selected).await.unwrap(), b"safe copy");
    }
}
