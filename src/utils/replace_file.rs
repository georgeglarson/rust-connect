//! Files of the user's that are changed
//!
//! Single Responsibility: a file has its old content or its new one, and
//! stays what else it was.

use std::io;
use std::path::Path;

pub(crate) fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write;
    // It may be a link into someone's collection of settings.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mut new = tempfile::NamedTempFile::new_in(folder)?;
    new.write_all(content.as_bytes())?;
    if let Ok(old) = std::fs::metadata(&path) {
        new.as_file().set_permissions(old.permissions())?;
    }
    new.persist(&path)?;
    Ok(())
}
