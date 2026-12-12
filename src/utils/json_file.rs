//! Settings kept as JSON
//!
//! Single Responsibility: write them so that a reader never sees a
//! half-written file.

use std::path::{Path, PathBuf};

use serde::Serialize;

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
    tokio::fs::write(&temp_path, &json).await?;
    tokio::fs::rename(&temp_path, path).await?;
    Ok(())
}
