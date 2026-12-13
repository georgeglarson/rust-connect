//! Opening what arrived
//!
//! Single Responsibility: hand links, files and folders to the desktop.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tracing::{debug, warn};

/// How a link or a file reaches the desktop. A trait so that the decisions
/// can be tested without starting a program.
#[async_trait::async_trait]
pub trait UrlOpener: Send + Sync {
    /// Hand a link, or the path of a file, to the desktop. Returns whether
    /// the handoff started; a missing opener binary is a degrade, never an
    /// error.
    async fn open(&self, url: &str) -> bool;

    /// Show the file in a file manager.
    async fn show_in_folder(&self, file: &Path) -> bool {
        match file.parent().and_then(Path::to_str) {
            Some(folder) => self.open(folder).await,
            None => false,
        }
    }
}

/// Production opener: `xdg-open`, the freedesktop equivalent of upstream's
/// QDesktopServices::openUrl (shareplugin.cpp:234).
pub struct XdgOpenUrlOpener;

#[async_trait::async_trait]
impl UrlOpener for XdgOpenUrlOpener {
    async fn open(&self, url: &str) -> bool {
        let command = crate::utils::outside::command("xdg-open", &[url.into()]);
        match tokio::process::Command::from(command)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                // xdg-open forks to the real handler and exits; reap it
                // rather than leaving the child for tokio's orphan queue.
                tokio::spawn(async move {
                    match child.wait().await {
                        Ok(status) if status.success() => {}
                        ended => {
                            warn!(
                                ?ended,
                                event = "share_open_failed",
                                "xdg-open could not open it"
                            );
                        }
                    }
                });
                true
            }
            Err(e) => {
                warn!(
                    error = %e,
                    event = "share_url_open_failed",
                    "Failed to spawn xdg-open — surfacing the URL without opening it"
                );
                false
            }
        }
    }

    async fn show_in_folder(&self, file: &Path) -> bool {
        match select_in_file_manager(file).await {
            Ok(()) => true,
            Err(e) => {
                debug!(error = %e, event = "file_manager_unavailable", "No file manager on the bus; opening the folder");
                let folder = file.parent().unwrap_or(file).to_string_lossy();
                self.open(&folder).await
            }
        }
    }
}

/// The freedesktop file manager interface, which most file managers have.
async fn select_in_file_manager(file: &Path) -> zbus::Result<()> {
    let bus = zbus::Connection::session().await?;
    let url = url_of(file);
    bus.call_method(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        Some("org.freedesktop.FileManager1"),
        "ShowItems",
        &(vec![url.as_str()], ""),
    )
    .await
    .map(drop)
}

/// The `file://` URL of an absolute path.
pub(crate) fn url_of(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut url = "file://".to_string();
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                url.push(char::from(byte));
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// Whether the file is of a kind that is only looked at or listened to. No
/// other is opened because the device says so: it might run, or install
/// something. The user may still do it.
pub(super) fn is_only_shown(file: &Path) -> bool {
    const DOCUMENTS: &[&str] = &[
        "csv", "docx", "epub", "ics", "log", "md", "odp", "ods", "odt", "pdf", "pptx", "txt",
        "vcf", "xlsx",
    ];
    let extension = file.extension().map(|e| e.to_string_lossy().to_lowercase());
    // Their player goes to whatever address is in them.
    const PLAYLISTS: &[&str] = &["asx", "m3u", "m3u8", "pls", "ram", "wax", "wmx", "wvx"];
    let is_one_of = |kinds: &[&str]| extension.as_deref().is_some_and(|e| kinds.contains(&e));
    if is_one_of(DOCUMENTS) {
        return true;
    }
    if is_one_of(PLAYLISTS) {
        return false;
    }
    // A drawing may hold a script, which a browser runs.
    let mime = mime_guess::from_path(file).first();
    mime.is_some_and(|mime| match mime.type_().as_str() {
        "image" => mime.essence_str() != "image/svg+xml",
        kind => matches!(kind, "audio" | "video"),
    })
}

/// A file that arrived, and what its popup's buttons do with it.
pub(super) async fn pressed(opener: &dyn UrlOpener, button: &str, files: &[PathBuf]) {
    let Some(file) = files.last() else { return };
    match button {
        OPEN => drop(opener.open(&file.to_string_lossy()).await),
        SHOW => drop(opener.show_in_folder(file).await),
        _ => {}
    }
}

const OPEN: &str = "open";
const SHOW: &str = "show";

pub(super) fn buttons(files: &[PathBuf]) -> Vec<(&'static str, &'static str)> {
    match files.len() {
        0 => vec![],
        1 => vec![(OPEN, "Open"), (SHOW, "Show in folder")],
        _ => vec![(SHOW, "Show in folder")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_opened_unasked_is_known_by_its_name() {
        for name in [
            "a.jpg", "B.HEIC", "a.mp4", "a.ogg", "a.pdf", "a.sh.txt", "a.docx",
        ] {
            assert!(is_only_shown(Path::new(name)), "{name}");
        }
        for name in [
            "a.sh",
            "a.AppImage",
            "x.jpg.desktop",
            "/tmp/B.EXE",
            "a.html",
            "a.svg",
            "a.py",
            "a.docm",
            "a.m3u",
            "a.PLS",
            "a.unknown",
            "pdf",
        ] {
            assert!(!is_only_shown(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn a_path_is_a_url() {
        let url = url_of(Path::new("/home/a b/100% ü#1.txt"));
        assert_eq!(url, "file:///home/a%20b/100%25%20%C3%BC%231.txt");
    }
}
