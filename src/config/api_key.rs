//! API key file
//!
//! Single Responsibility: Read, generate and persist the API key file.

use std::path::Path;

/// Write `key` to `path`, owner-only.
pub(crate) fn persist(path: &Path, key: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::fs::PermissionsExt;
        // Create with the mode up front: write-then-chmod leaves a
        // world-readable window, and a crash mid-way leaves the secret
        // permanently loose.
        // For a pre-existing loose file, .mode() is ignored — tighten
        // BEFORE truncating and writing the new secret.
        if path.is_file() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        } else if path.exists() {
            // A directory, or a pipe that would hand the key to its reader.
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the API key path is not a regular file",
            ));
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(key.as_bytes())?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, key)?;
    }
    Ok(())
}

/// The API key for `data_dir`: the persisted one when the key file holds a
/// valid UUID, otherwise a newly generated one (persisted).
pub(crate) fn load_or_generate(data_dir: &Path) -> String {
    let key_path = data_dir.join("api_key");
    if key_path.exists() {
        match std::fs::read_to_string(&key_path) {
            Ok(key_content) => {
                let key = key_content.trim();
                if uuid::Uuid::parse_str(key).is_ok() {
                    return key.to_string();
                }
                // The file holds something that is not a key: it is
                // about to be replaced, which invalidates every
                // client using the old key. Say so.
                tracing::warn!(
                    path = %key_path.display(),
                    event = "api_key_invalid",
                    "The API key file does not hold a valid key; generating a new key"
                );
            }
            Err(e) => {
                tracing::warn!(
                    path = %key_path.display(),
                    error = %e,
                    event = "api_key_unreadable",
                    "Could not read the API key file; generating a new key"
                );
            }
        }
    }

    let key = uuid::Uuid::new_v4().to_string();
    if let Err(e) = persist(&key_path, &key) {
        tracing::warn!(
            path = %key_path.display(),
            error = %e,
            event = "api_key_persist_failed",
            "Failed to persist API key to disk"
        );
    }
    key
}

/// The API key in `data_dir`'s key file, when it holds a valid UUID.
pub(crate) fn read_valid(data_dir: &Path) -> Option<String> {
    let key_path = data_dir.join("api_key");
    if key_path.exists() {
        if let Ok(key_content) = std::fs::read_to_string(&key_path) {
            let key = key_content.trim();
            if uuid::Uuid::parse_str(key).is_ok() {
                return Some(key.to_string());
            }
        }
    }
    None
}
