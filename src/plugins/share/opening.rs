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
    let url = crate::utils::file_url::of(file);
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

/// The link a text ends with, as when a page is shared with its title
/// (shareplugin.cpp, isWebUrl).
pub(super) fn link_at_the_end(text: &str) -> Option<&str> {
    let line = text.lines().map(str::trim).rfind(|line| !line.is_empty())?;
    let scheme = super::allowed_url_scheme(line)?;
    let is_link = matches!(scheme.as_str(), "http" | "https" | "mailto");
    (is_link && !line.contains(char::is_whitespace)).then_some(line)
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
        1 => vec![(OPEN, tr!("Open")), (SHOW, tr!("Show in folder"))],
        _ => vec![(SHOW, tr!("Show in folder"))],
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
    fn a_text_may_end_with_a_link() {
        for (text, link) in [
            ("https://kde.org", Some("https://kde.org")),
            ("KDE\n  https://kde.org \n\n", Some("https://kde.org")),
            ("MAILTO:a@kde.org", Some("MAILTO:a@kde.org")),
            ("https://kde.org\nKDE", None),
            ("see https://kde.org", None),
            ("https: is safer", None),
            ("ftp://kde.org", None),
            ("\n", None),
        ] {
            assert_eq!(link_at_the_end(text), link, "{text:?}");
        }
    }
}
