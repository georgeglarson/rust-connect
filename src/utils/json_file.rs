//! Settings kept as a JSON file
//!
//! Single Responsibility: read and write a file of the user's settings
//! without ever losing one that could not be read.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use tracing::warn;

use crate::utils::errors::Result;

/// What loading a settings file left.
#[derive(Default)]
pub(crate) struct Loaded<T> {
    pub value: T,
    /// The file is unreadable and could not be moved aside: it is still
    /// in place, and no change may be saved over it.
    pub save_blocked: bool,
}

impl<T: Default> Loaded<T> {
    fn empty(save_blocked: bool) -> Self {
        Self {
            value: T::default(),
            save_blocked,
        }
    }
}

/// The settings on disk; `what` names them in the log. A missing file is
/// empty. One that does not parse, or is not UTF-8, is set aside, and the
/// settings start empty. One that exists but cannot be read (a permission
/// problem, not a broken file) is left where it is, the settings start
/// empty, and saving is refused until the daemon restarts: what it holds
/// may be fine.
pub(crate) fn load<T: DeserializeOwned + Default>(path: &Path, what: &str) -> Loaded<T> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::empty(false),
        // Not UTF-8: the bytes are there and broken, like a file that
        // does not parse.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return set_aside(path, what, &e),
        Err(e) => {
            warn!(
                path = %path.display(),
                error = %e,
                event = "plugin_settings_unreadable",
                "Could not read the {what}; starting with none, and no change is saved until the daemon restarts"
            );
            return Loaded::empty(true);
        }
    };
    match serde_json::from_str(&text) {
        Ok(value) => Loaded {
            value,
            save_blocked: false,
        },
        Err(e) => set_aside(path, what, &e),
    }
}

/// Keep a settings file that cannot be used, rather than let the next
/// change write over it: it is renamed to `<name>.bad-<unix nanoseconds>`
/// beside itself, and one warning names both files. A file that cannot
/// be moved either stays where it is, and saving is refused until the
/// daemon restarts.
fn set_aside<T: Default>(path: &Path, what: &str, error: impl std::fmt::Display) -> Loaded<T> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut kept_name = path.file_name().unwrap_or_default().to_owned();
    kept_name.push(format!(".bad-{nanos}"));
    let kept = path.with_file_name(kept_name);
    match std::fs::rename(path, &kept) {
        Ok(()) => {
            warn!(
                path = %path.display(),
                moved_to = %kept.display(),
                error = %error,
                event = "plugin_settings_unreadable",
                "Could not read the {what}; starting with none"
            );
            Loaded::empty(false)
        }
        Err(rename_error) => {
            warn!(
                path = %path.display(),
                moved_to = %kept.display(),
                error = %error,
                rename_error = %rename_error,
                event = "plugin_settings_unreadable",
                "Could not read the {what}; starting with none"
            );
            Loaded::empty(true)
        }
    }
}

/// Write the settings to `<path>.tmp`, then rename that over `path`, so a
/// reader never sees a half-written file.
pub(crate) async fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let json = serde_json::to_string_pretty(value)?;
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
