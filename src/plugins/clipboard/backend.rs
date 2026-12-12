//! Desktop clipboard backends
//!
//! Single Responsibility: own the session-clipboard surface — the trait
//! the clipboard plugin drives, the Wayland (`wl-copy`/`wl-paste`) and X11
//! (`xclip`/`xsel`) implementations behind it, and the supervised watcher
//! that reports local clipboard changes back to the plugin.
//!
//! The plugin half (`super`) owns the packet shapes, the state and the
//! suppress/send rules; everything that touches the desktop session lives
//! here.

use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};

use crate::utils::errors::{Error, Result};

/// One local copy, as the watcher saw it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Copied {
    pub text: String,
    /// The program it was copied from, a password manager, marked it as
    /// not for showing or keeping.
    pub secret: bool,
}

/// Session clipboard abstraction so unit tests don't need a live Wayland
/// session. `X11Clipboard` below is the second impl (xclip preferred, xsel
/// fallback — Task 1.6 Backend C).
pub trait ClipboardBackend: Send + Sync {
    /// Backend name for logs ("wayland").
    fn name(&self) -> &str;

    /// Write text to the session clipboard.
    fn set(&self, content: &str) -> Result<()>;

    /// Spawn a persistent watcher that pushes each newly observed clipboard
    /// text into `tx`. Returns Err if the watcher cannot be started;
    /// implementations should supervise post-start exits internally (the
    /// Wayland backend restarts with capped backoff).
    fn spawn_watcher(&self, tx: UnboundedSender<Copied>) -> Result<()>;
}

/// Which desktop session type `enable_session_backend` should try, decided
/// from env var PRESENCE only — never binary availability, which is each
/// backend's own `detect()`'s job. Pure so the WAYLAND_DISPLAY-before-
/// DISPLAY priority order (plugins/clipboard/mod.rs module doc: XWayland means DISPLAY is often ALSO
/// set under a native Wayland session) is unit-testable without touching
/// the process environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisplayServer {
    Wayland,
    X11,
    None,
}

impl DisplayServer {
    pub(super) fn from_env_presence(wayland_display_set: bool, display_set: bool) -> Self {
        if wayland_display_set {
            DisplayServer::Wayland
        } else if display_set {
            DisplayServer::X11
        } else {
            DisplayServer::None
        }
    }
}

/// Wayland backend via wl-clipboard (`wl-copy` / `wl-paste`). Needs
/// WAYLAND_DISPLAY + XDG_RUNTIME_DIR in the process environment; the daemon's
/// systemd --user unit (packaging/rust-connect.service) is ordered
/// After=graphical-session.target so both are present in the manager
/// environment when a session exists — the same env-presence gate
/// notification.rs:224-227 uses for desktop popups.
pub struct WaylandClipboard;

impl WaylandClipboard {
    /// Detect a usable Wayland clipboard: session env present and both
    /// wl-clipboard binaries on PATH. Returns None (degrade) otherwise.
    pub fn detect() -> Option<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none()
            || std::env::var_os("XDG_RUNTIME_DIR").is_none()
        {
            return None;
        }
        if !binary_in_path("wl-copy") || !binary_in_path("wl-paste") {
            return None;
        }
        Some(Self)
    }
}

fn binary_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
            && std::fs::metadata(&candidate)
                .map(|m| {
                    use std::os::unix::fs::PermissionsExt;
                    m.permissions().mode() & 0o111 != 0
                })
                .unwrap_or(false)
    })
}

/// Synchronous wl-copy write; invoked via spawn_blocking from the async
/// write path (see write_to_session). wl-copy reads the selection from stdin
/// and forks to serve it, so wait() returns promptly.
fn wl_write(content: &str) -> Result<()> {
    use std::process::{Command, Stdio};

    let child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::io(format!("failed to spawn wl-copy: {e}"), None))?;
    feed_and_wait(child, "wl-copy", content)
}

/// Write `content` to a clipboard tool's stdin, close it, and wait for the
/// tool to exit successfully.
///
/// When the write fails the tool is killed and reaped before the write
/// error is returned: a tool left unwaited stays a zombie, one per failed
/// write, for the daemon's lifetime.
fn feed_and_wait(mut child: std::process::Child, name: &str, content: &str) -> Result<()> {
    use std::io::Write;

    if let Some(mut stdin) = child.stdin.take() {
        if let Err(e) = stdin.write_all(content.as_bytes()) {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::io(format!("failed to write to {name}: {e}"), None));
        }
    }
    let status = child
        .wait()
        .map_err(|e| Error::io(format!("failed to wait on {name}: {e}"), None))?;
    if !status.success() {
        return Err(Error::io(format!("{name} exited with {status}"), None));
    }
    Ok(())
}

impl ClipboardBackend for WaylandClipboard {
    fn name(&self) -> &str {
        "wayland"
    }

    fn set(&self, content: &str) -> Result<()> {
        wl_write(content)
    }

    fn spawn_watcher(&self, tx: UnboundedSender<Copied>) -> Result<()> {
        // The supervised task owns the wl-paste lifecycle: per-run failures
        // (spawn error, wl-paste exit, stdout error) restart with backoff
        // inside supervise_watcher, so desktop-to-phone sync self-heals after
        // a compositor restart or wl-paste crash. Returning Ok here is
        // therefore honest even if the first spawn fails — the supervisor
        // keeps retrying.
        tokio::spawn(supervise_watcher(tx, run_watcher));
        Ok(())
    }
}

/// Which command line `X11Clipboard` uses. xclip is preferred (the trait
/// doc's stated intent names xsel, but xclip is chosen here because its
/// exit-code contract is simpler to act on: non-zero unambiguously means
/// "no selection owner", where xsel exits 0 with empty output for that same
/// case — see `read_clipboard_once`'s unified "no content" check below,
/// which folds both shapes into one branch anyway).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum X11Tool {
    Xclip,
    Xsel,
}

impl X11Tool {
    fn binary_name(self) -> &'static str {
        match self {
            X11Tool::Xclip => "xclip",
            X11Tool::Xsel => "xsel",
        }
    }

    /// Args for a CLIPBOARD-selection write, stdin piped as the content.
    fn write_args(self) -> &'static [&'static str] {
        match self {
            X11Tool::Xclip => &["-i", "-selection", "clipboard"],
            X11Tool::Xsel => &["--clipboard", "--input"],
        }
    }

    /// Args for a CLIPBOARD-selection read.
    fn read_args(self) -> &'static [&'static str] {
        match self {
            X11Tool::Xclip => &["-o", "-selection", "clipboard"],
            X11Tool::Xsel => &["--clipboard", "--output"],
        }
    }

    /// What is on the clipboard now. xsel cannot ask for a type, so with it
    /// no copy is known to be secret.
    async fn read(self) -> Result<Option<Copied>> {
        let hint = || async move {
            match self {
                X11Tool::Xclip => marked_secret("xclip", XCLIP_HINT_ARGS).await,
                X11Tool::Xsel => false,
            }
        };
        read_marked(false, hint, || read_x11_clipboard_once(self)).await
    }

    /// Picks xclip when available, else xsel, else no X11 backend at all.
    /// Pure so the preference order is testable without touching PATH.
    fn choose(xclip_available: bool, xsel_available: bool) -> Option<Self> {
        if xclip_available {
            Some(X11Tool::Xclip)
        } else if xsel_available {
            Some(X11Tool::Xsel)
        } else {
            None
        }
    }
}

/// X11 backend via `xclip` (preferred) or `xsel` (fallback). Needs DISPLAY
/// in the process environment — see plugins/clipboard/mod.rs's backend-pick-order
/// paragraph for why `WAYLAND_DISPLAY` is checked ahead of this at the
/// call site (`ClipboardPlugin::enable_session_backend`).
pub struct X11Clipboard {
    tool: X11Tool,
}

impl X11Clipboard {
    /// Detect a usable X11 clipboard: DISPLAY present, and xclip or xsel on
    /// PATH. Returns None (degrade) otherwise.
    pub fn detect() -> Option<Self> {
        std::env::var_os("DISPLAY")?;
        let tool = X11Tool::choose(binary_in_path("xclip"), binary_in_path("xsel"))?;
        Some(Self { tool })
    }
}

/// Synchronous xclip/xsel write; invoked via spawn_blocking, mirroring
/// `wl_write`. Both tools read the selection from stdin and fork to serve
/// it once stdin closes, so `wait()` returns promptly (live-verified for
/// both in this session, same as the comment on `wl_write` already
/// documents for wl-copy).
fn x11_write(tool: X11Tool, content: &str) -> Result<()> {
    use std::process::{Command, Stdio};

    let child = Command::new(tool.binary_name())
        .args(tool.write_args())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::io(format!("failed to spawn {}: {e}", tool.binary_name()), None))?;
    feed_and_wait(child, tool.binary_name(), content)
}

impl ClipboardBackend for X11Clipboard {
    fn name(&self) -> &str {
        match self.tool {
            X11Tool::Xclip => "x11-xclip",
            X11Tool::Xsel => "x11-xsel",
        }
    }

    fn set(&self, content: &str) -> Result<()> {
        x11_write(self.tool, content)
    }

    fn spawn_watcher(&self, tx: UnboundedSender<Copied>) -> Result<()> {
        let tool = self.tool;
        if binary_in_path("clipnotify") {
            tokio::spawn(supervise_watcher(tx, move |tx| {
                run_x11_clipnotify_watcher(tool, tx)
            }));
        } else {
            tokio::spawn(supervise_watcher(tx, move |tx| {
                run_x11_poll_watcher(tool, tx)
            }));
        }
        Ok(())
    }
}

/// Why one watcher run ended. `Shutdown` (the plugin's receiver is gone) is
/// the only clean exit and must NOT restart; everything else is supervised.
enum WatcherExit {
    Shutdown,
    Failed(String),
}

/// One content-free line per clipboard change; the content itself is re-read
/// per notification (gsconnect src/wl_clipboard.js:67-74, 208).
async fn run_watcher(tx: UnboundedSender<Copied>) -> WatcherExit {
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::Command;

    let mut child = match Command::new("wl-paste")
        .args(["--watch", "sh", "-c", "echo \"$CLIPBOARD_STATE\""])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return WatcherExit::Failed(format!("failed to spawn wl-paste --watch: {e}")),
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return WatcherExit::Failed("wl-paste stdout not piped".to_string());
    };

    let mut lines = BufReader::new(stdout).lines();
    let exit = loop {
        match lines.next_line().await {
            Ok(Some(state)) => {
                // The line is about the copy that was announced; the text may
                // be a newer one's, so the mark is looked up as well. An older
                // wl-paste announces no state at all.
                let announced = state == "sensitive";
                let hint = || marked_secret("wl-paste", WL_PASTE_HINT_ARGS);
                match read_marked(announced, hint, read_clipboard_once).await {
                    Ok(Some(copied)) => {
                        if tx.send(copied).is_err() {
                            break WatcherExit::Shutdown;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!(error = %e, event = "clipboard_read_failed", "wl-paste read failed");
                    }
                }
            }
            // stdout closed: wl-paste exited (compositor restart, crash).
            Ok(None) => break WatcherExit::Failed("wl-paste --watch exited".to_string()),
            Err(e) => break WatcherExit::Failed(format!("watcher stdout read error: {e}")),
        }
    };
    let _ = child.kill().await;
    exit
}

/// The arguments of a one-shot clipboard read. Text only (`text` is
/// wl-paste's name for any text type): KDE Connect's clipboard carries
/// text, and without a type wl-paste hands back whatever was copied, an
/// image's bytes included. With nothing textual on offer wl-paste exits 1,
/// which the read below takes as nothing to send.
const WL_PASTE_READ_ARGS: &[&str] = &["--no-newline", "--type", "text"];

/// The type a password manager offers beside the text, holding `secret`.
/// wl-copy's `--sensitive` offers it too.
const WL_PASTE_HINT_ARGS: &[&str] = &["--no-newline", "--type", "x-kde-passwordManagerHint"];
const XCLIP_HINT_ARGS: &[&str] = &[
    "-o",
    "-selection",
    "clipboard",
    "-t",
    "x-kde-passwordManagerHint",
];

/// Whether what is on the clipboard is marked as secret, read with
/// `program`. A program that fails has no mark to show. One that does not
/// answer, or cannot be run, leaves it open, and then the copy counts as
/// secret: a copy held back by mistake can still be sent, a password that
/// was sent cannot be taken back.
async fn marked_secret(program: &str, args: &[&str]) -> bool {
    let read = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(CLIPBOARD_READ_TIMEOUT, read).await {
        Ok(Ok(out)) => out.status.success() && out.stdout.trim_ascii() == b"secret",
        Ok(Err(_)) | Err(_) => {
            warn!(
                event = "clipboard_hint_unread",
                "Could not read whether the copied text is a password; treating it as one"
            );
            true
        }
    }
}

/// Read the clipboard's text and whether it is marked as secret. The two
/// cannot be read in one go, and a password manager may clear the clipboard
/// (or another copy land on it) in between, so the mark is read on both
/// sides of the text, and either one counts.
async fn read_marked<H, T>(
    known_secret: bool,
    hint: impl Fn() -> H,
    text: impl FnOnce() -> T,
) -> Result<Option<Copied>>
where
    H: std::future::Future<Output = bool>,
    T: std::future::Future<Output = Result<Option<String>>>,
{
    let before = known_secret || hint().await;
    let Some(text) = text().await? else {
        return Ok(None);
    };
    let secret = before || hint().await;
    Ok(Some(Copied { text, secret }))
}

/// A single text-only `wl-paste` read with a hard timeout, so a stuck
/// wl-paste can't hang the watcher loop indefinitely. kill_on_drop makes the
/// timed-out child get reaped instead of leaking.
async fn read_clipboard_once() -> Result<Option<String>> {
    read_clipboard_via("wl-paste").await
}

/// The read itself, with the wl-paste program named, so a test can stand
/// in for it.
async fn read_clipboard_via(program: &str) -> Result<Option<String>> {
    use tokio::process::Command;

    let read = Command::new(program)
        .args(WL_PASTE_READ_ARGS)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(CLIPBOARD_READ_TIMEOUT, read).await {
        Err(_) => Err(Error::io(
            format!(
                "wl-paste read timed out after {}s",
                CLIPBOARD_READ_TIMEOUT.as_secs()
            ),
            None,
        )),
        Ok(Err(e)) => Err(Error::io(format!("failed to spawn wl-paste: {e}"), None)),
        // wl-paste exits non-zero when the selection is empty
        // ("Nothing is copied") — nothing to push.
        Ok(Ok(out)) if !out.status.success() => Ok(None),
        Ok(Ok(out)) => {
            let content = String::from_utf8_lossy(&out.stdout).into_owned();
            Ok(if content.is_empty() {
                None
            } else {
                Some(content)
            })
        }
    }
}

/// A single X11 read (xclip/xsel) with the same hard-timeout shape as
/// `read_clipboard_once`. Unifies both tools' "nothing to report" cases into
/// one branch: xclip exits non-zero with no CLIPBOARD owner
/// ("Error: There is no owner for the CLIPBOARD selection", live-verified
/// this session), xsel instead exits 0 with empty stdout for the same
/// case — either shape, or a genuinely empty clipboard, means `Ok(None)`.
async fn read_x11_clipboard_once(tool: X11Tool) -> Result<Option<String>> {
    use tokio::process::Command;

    let read = Command::new(tool.binary_name())
        .args(tool.read_args())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(CLIPBOARD_READ_TIMEOUT, read).await {
        Err(_) => Err(Error::io(
            format!(
                "{} read timed out after {}s",
                tool.binary_name(),
                CLIPBOARD_READ_TIMEOUT.as_secs()
            ),
            None,
        )),
        Ok(Err(e)) => Err(Error::io(
            format!("failed to spawn {}: {e}", tool.binary_name()),
            None,
        )),
        Ok(Ok(out)) if !out.status.success() => Ok(None),
        Ok(Ok(out)) => {
            let content = String::from_utf8_lossy(&out.stdout).into_owned();
            Ok(if content.is_empty() {
                None
            } else {
                Some(content)
            })
        }
    }
}

/// Event-driven watcher via `clipnotify`: each invocation blocks until ONE
/// clipboard-selection change, then exits — looped like the classic
/// `while clipnotify; do ...; done` shell idiom. No content-checksum dedup
/// needed here (unlike the poll fallback below): a real XFixes event only
/// fires on an actual change, matching `run_watcher`'s own one-push-per-
/// change shape for Wayland.
async fn run_x11_clipnotify_watcher(tool: X11Tool, tx: UnboundedSender<Copied>) -> WatcherExit {
    use tokio::process::Command;

    loop {
        let mut child = match Command::new("clipnotify")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => return WatcherExit::Failed(format!("failed to spawn clipnotify: {e}")),
        };
        match child.wait().await {
            Ok(status) if status.success() => {}
            Ok(status) => return WatcherExit::Failed(format!("clipnotify exited with {status}")),
            Err(e) => return WatcherExit::Failed(format!("clipnotify wait failed: {e}")),
        }
        match tool.read().await {
            Ok(Some(copied)) => {
                if tx.send(copied).is_err() {
                    return WatcherExit::Shutdown;
                }
            }
            Ok(None) => {}
            Err(e) => {
                warn!(error = %e, event = "clipboard_read_failed", "X11 clipboard read failed");
            }
        }
    }
}

/// X11 has no CLI watch primitive the way `wl-paste --watch` gives Wayland
/// one; without `clipnotify` this polls on a fixed interval instead.
const X11_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// Poll-based watcher (clipnotify unavailable — the common case). Re-reads
/// unconditionally every tick, so content-checksum dedup is load-bearing
/// here specifically: without it, unchanged clipboard content would be
/// repushed once per tick forever, unlike the event-driven paths above.
async fn run_x11_poll_watcher(tool: X11Tool, tx: UnboundedSender<Copied>) -> WatcherExit {
    let mut last_hash: Option<u64> = None;
    loop {
        tokio::time::sleep(X11_POLL_INTERVAL).await;
        match tool.read().await {
            Ok(Some(copied)) => {
                let hash = content_hash(&copied);
                if last_hash != Some(hash) {
                    last_hash = Some(hash);
                    if tx.send(copied).is_err() {
                        return WatcherExit::Shutdown;
                    }
                }
            }
            // A cleared/ownerless selection resets the dedup so the next
            // real content always pushes, even if it happens to match
            // whatever was last pushed before the clear.
            Ok(None) => last_hash = None,
            Err(e) => {
                warn!(error = %e, event = "clipboard_read_failed", "X11 clipboard poll read failed");
            }
        }
    }
}

/// The mark is part of it: a password that reads like the text copied
/// before it is still a new copy.
fn content_hash(copied: &Copied) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    copied.hash(&mut hasher);
    hasher.finish()
}

const CLIPBOARD_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const WATCHER_INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_millis(500);
const WATCHER_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
/// A run that survived at least this long counts as healthy and resets the
/// backoff, so one bad stretch doesn't permanently slow recovery.
const WATCHER_HEALTHY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// Restart `run_once` after unexpected exits with exponential backoff
/// (500ms doubling to a 30s cap; reset after any healthy run). Clean
/// shutdown — the plugin's receiver dropped — breaks the loop instead.
async fn supervise_watcher<F, Fut>(tx: UnboundedSender<Copied>, mut run_once: F)
where
    F: FnMut(UnboundedSender<Copied>) -> Fut,
    Fut: std::future::Future<Output = WatcherExit>,
{
    let mut backoff = WATCHER_INITIAL_BACKOFF;
    loop {
        let started = std::time::Instant::now();
        match run_once(tx.clone()).await {
            WatcherExit::Shutdown => {
                debug!(
                    event = "clipboard_watcher_shutdown",
                    "Clipboard watcher receiver closed; not restarting"
                );
                break;
            }
            WatcherExit::Failed(reason) => {
                if started.elapsed() >= WATCHER_HEALTHY_AFTER {
                    backoff = WATCHER_INITIAL_BACKOFF;
                }
                warn!(
                    reason = %reason,
                    backoff_ms = backoff.as_millis() as u64,
                    event = "clipboard_watcher_restart",
                    "Clipboard watcher stopped unexpectedly; restarting after backoff"
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(WATCHER_MAX_BACKOFF);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    /// Text on the clipboard is still read, through exactly the text-only
    /// request (the stand-in refuses any other arguments).
    #[tokio::test]
    async fn text_on_the_clipboard_is_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("wl-paste");
        crate::utils::test_support::write_program(
            &fake,
            "#!/bin/sh\n[ \"$*\" = '--no-newline --type text' ] || exit 2\nprintf 'copied words'\n",
        );

        let read = read_clipboard_via(fake.to_str().expect("utf-8 path"))
            .await
            .expect("read");
        assert_eq!(read.as_deref(), Some("copied words"));
    }

    /// Only the exact mark counts as one, and not knowing counts as secret.
    #[tokio::test]
    async fn a_password_mark_is_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("wl-paste");
        let program = fake.to_str().expect("utf-8 path");
        for (script, secret) in [
            ("printf secret", true),
            ("printf 'not at all'", false),
            ("echo 'not available as requested type' >&2; exit 1", false),
        ] {
            crate::utils::test_support::write_program(
                &fake,
                &format!(
                    "#!/bin/sh\n[ \"$*\" = '--no-newline --type x-kde-passwordManagerHint' ] || exit 2\n{script}\n"
                ),
            );
            assert_eq!(
                marked_secret(program, WL_PASTE_HINT_ARGS).await,
                secret,
                "{script}"
            );
        }
        let missing = dir.path().join("missing");
        assert!(marked_secret(missing.to_str().expect("utf-8 path"), &[]).await);
    }

    /// A mark seen on either side of the text counts: the manager may have
    /// cleared the clipboard since, or put the password there meanwhile.
    #[tokio::test]
    async fn a_mark_on_either_side_of_the_text_counts() {
        for (announced, before, after, secret) in [
            (false, true, false, true),
            (false, false, true, true),
            (true, false, false, true),
            (false, false, false, false),
        ] {
            let text_read = std::cell::Cell::new(false);
            let hint = || std::future::ready(if text_read.get() { after } else { before });
            let text = || {
                text_read.set(true);
                std::future::ready(Ok(Some("x".to_string())))
            };
            let copied = read_marked(announced, hint, text).await.expect("read");
            assert_eq!(copied.expect("a copy").secret, secret);
        }
    }

    /// A clipboard holding only an image must send nothing. KDE Connect's
    /// clipboard carries text; an untyped `wl-paste` hands back the image
    /// bytes, which went out as 1.6 MB of replacement characters (2026-12-10,
    /// a 672 KB PNG). The stand-in answers as wl-paste (2.3.0) does with only
    /// image/png offered: the image bytes when no type is asked for, and
    /// exit 1 when text is asked for.
    #[tokio::test]
    async fn an_image_on_the_clipboard_is_not_sent_as_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("wl-paste");
        crate::utils::test_support::write_program(
            &fake,
            "#!/bin/sh\n\
             if [ \"$*\" = '--no-newline --type text' ]; then\n\
               echo 'Clipboard content is not available as requested type' >&2; exit 1\n\
             fi\n\
             printf '\\211PNG\\r\\n\\032\\n\\377\\376'\n",
        );

        let read = read_clipboard_via(fake.to_str().expect("utf-8 path"))
            .await
            .expect("read");
        assert_eq!(read, None, "an image-only clipboard has no text to send");
    }

    // -----------------------------------------------------------------
    // X11 backend selection (Task 1.6 Backend C, vk #1010) — pure
    // decision logic, no live X server needed.
    // -----------------------------------------------------------------

    #[test]
    fn test_display_server_priority_prefers_wayland() {
        // WAYLAND_DISPLAY set → Wayland, REGARDLESS of DISPLAY — XWayland
        // means DISPLAY is very often also set under a native Wayland
        // session (plugins/clipboard/mod.rs module doc), so checking WAYLAND_DISPLAY first is what
        // keeps that session from being picked as X11 by accident.
        assert_eq!(
            DisplayServer::from_env_presence(true, true),
            DisplayServer::Wayland
        );
        assert_eq!(
            DisplayServer::from_env_presence(true, false),
            DisplayServer::Wayland
        );
    }

    #[test]
    fn test_display_server_priority_falls_back_to_x11() {
        assert_eq!(
            DisplayServer::from_env_presence(false, true),
            DisplayServer::X11
        );
    }

    #[test]
    fn test_display_server_priority_neither_is_none() {
        assert_eq!(
            DisplayServer::from_env_presence(false, false),
            DisplayServer::None
        );
    }

    #[test]
    fn test_x11_tool_choose_prefers_xclip() {
        assert_eq!(X11Tool::choose(true, true), Some(X11Tool::Xclip));
        assert_eq!(X11Tool::choose(true, false), Some(X11Tool::Xclip));
    }

    #[test]
    fn test_x11_tool_choose_falls_back_to_xsel() {
        assert_eq!(X11Tool::choose(false, true), Some(X11Tool::Xsel));
    }

    #[test]
    fn test_x11_tool_choose_neither_is_none() {
        assert_eq!(X11Tool::choose(false, false), None);
    }

    #[test]
    fn test_x11_tool_command_shapes_are_pinned() {
        // Regression guard on the exact wire-level command shape
        // (live-verified against real xclip/xsel in this session).
        assert_eq!(
            X11Tool::Xclip.write_args(),
            &["-i", "-selection", "clipboard"]
        );
        assert_eq!(
            X11Tool::Xclip.read_args(),
            &["-o", "-selection", "clipboard"]
        );
        assert_eq!(X11Tool::Xsel.write_args(), &["--clipboard", "--input"]);
        assert_eq!(X11Tool::Xsel.read_args(), &["--clipboard", "--output"]);
        assert_eq!(X11Tool::Xclip.binary_name(), "xclip");
        assert_eq!(X11Tool::Xsel.binary_name(), "xsel");
    }

    #[test]
    fn test_content_hash_distinguishes_content_matches_identical() {
        // Sanity pin for the poll watcher's dedup key: same content, same
        // hash; different content, (almost certainly) different hash.
        let hash = |text: &str, secret| {
            content_hash(&Copied {
                text: text.to_string(),
                secret,
            })
        };
        assert_eq!(hash("hello", false), hash("hello", false));
        assert_ne!(hash("hello", false), hash("world", false));
        assert_ne!(hash("", false), hash("hello", false));
        assert_ne!(hash("hello", false), hash("hello", true));
    }

    // -----------------------------------------------------------------
    // Watcher supervision (restart on unexpected exit, not on shutdown)
    // -----------------------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn test_supervise_restarts_failures_until_shutdown() {
        // Time is paused so the backoff sleeps complete instantly; the
        // assertion is on how many runs the supervisor drove.
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<Copied>();
        let calls_in = calls.clone();
        supervise_watcher(tx, move |_tx| {
            let calls = calls_in.clone();
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) < 3 {
                    WatcherExit::Failed("boom".to_string())
                } else {
                    WatcherExit::Shutdown
                }
            }
        })
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "supervisor must restart after each unexpected exit"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_supervise_does_not_restart_clean_shutdown() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<Copied>();
        let calls_in = calls.clone();
        supervise_watcher(tx, move |_tx| {
            let calls = calls_in.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                WatcherExit::Shutdown
            }
        })
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "clean shutdown must not trigger a restart"
        );
    }

    /// Spawn `sh -c script` with piped stdin and stdout, and wait for the
    /// script's "closed" line: by then its stdin is closed. A program that
    /// another test is starting can hold a copy of the pipe's far end for a
    /// moment, so write [`more_than_a_pipe_holds`]: that waits for the copy
    /// to go and then fails, where a short write would succeed.
    #[cfg(target_os = "linux")]
    fn tool_with_stdin_closed(script: &str) -> (std::process::Child, u32) {
        use std::io::BufRead;
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sh");
        let stdout = child.stdout.take().expect("stdout");
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read the closed line");
        assert_eq!(line.trim(), "closed");
        let pid = child.id();
        // A process that exists shows here; without procfs the reap check
        // below would pass for nothing.
        assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
        (child, pid)
    }

    #[cfg(target_os = "linux")]
    fn more_than_a_pipe_holds() -> String {
        "x".repeat(1024 * 1024)
    }

    /// A tool that exits without reading its stdin fails the write; the
    /// child is still reaped (no zombie) and the write error is returned.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_a_failed_write_leaves_no_zombie() {
        let (child, pid) = tool_with_stdin_closed("exec 0<&-; echo closed");
        let err = feed_and_wait(child, "sh", &more_than_a_pipe_holds()).expect_err("write fails");
        assert!(err.to_string().contains("failed to write to sh"), "{err}");
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "the child was not reaped"
        );
    }

    /// A tool that closed its stdin but keeps running is killed, not waited
    /// out: the call returns well before the tool would have exited.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_a_failed_write_kills_a_tool_that_keeps_running() {
        let (child, pid) = tool_with_stdin_closed("exec 0<&-; echo closed; exec sleep 60");
        let started = std::time::Instant::now();
        let err = feed_and_wait(child, "sh", &more_than_a_pipe_holds()).expect_err("write fails");
        assert!(err.to_string().contains("failed to write to sh"), "{err}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "waited for the tool to exit on its own"
        );
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }
}
