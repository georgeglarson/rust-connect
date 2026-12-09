//! Test-only helpers
//!
//! Single Responsibility: the filesystem tricks the tests need to make a
//! file undeletable, and to notice when the process under test is not
//! subject to the filesystem's permission bits.

use std::path::Path;

/// Set a directory's mode. Used to make the files inside it
/// undeletable, and to put the directory back afterwards.
pub(crate) fn set_dir_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .expect("directory metadata")
        .permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(path, perms).expect("set directory mode");
}

/// True when this process can still write into a directory whose mode
/// forbids it — root ignores the mode, so a test that relies on the
/// mode being enforced has to stand down.
pub(crate) fn bypasses_readonly_dir() -> bool {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().to_path_buf();
    set_dir_mode(&path, 0o500);
    let writable = std::fs::write(path.join("probe"), b"probe").is_ok();
    set_dir_mode(&path, 0o700);
    writable
}
