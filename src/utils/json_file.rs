//! Settings kept as JSON
//!
//! Single Responsibility: write them so that a reader never sees a
//! half-written file, and nobody but their owner can read them.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tokio::io::AsyncWriteExt;

use crate::utils::errors::Result;

/// Write `settings` to `<path>.tmp`, then rename that over `path`.
pub(crate) async fn save(path: &Path, settings: &impl Serialize) -> Result<()> {
    let json = serde_json::to_string_pretty(settings)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // Built from the path itself: `display()` is lossy, and a directory
    // whose name is not UTF-8 would get its temp file somewhere else.
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp_path = PathBuf::from(temp);
    let mut temp = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp_path)
        .await?;
    // One left over keeps the mode it has.
    temp.set_permissions(std::fs::Permissions::from_mode(0o600))
        .await?;
    temp.write_all(json.as_bytes()).await?;
    // Or a power cut can leave the renamed file empty.
    temp.sync_all().await?;
    tokio::fs::rename(&temp_path, path).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    #[tokio::test]
    async fn settings_are_their_owners_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("new/settings.json");
        save(&path, &["one"]).await.expect("saved");
        let left_over = dir.path().join("new/settings.json.tmp");
        std::fs::write(&left_over, "half").expect("write");
        std::fs::set_permissions(&left_over, std::fs::Permissions::from_mode(0o644)).expect("mode");
        save(&path, &["two"]).await.expect("saved again");
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&text).expect("json"),
            ["two"]
        );
        let mode = std::fs::metadata(&path)
            .expect("there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
