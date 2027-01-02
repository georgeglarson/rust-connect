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

use std::path::Path;
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};

use super::content::{self, Content, Form};
use crate::utils::file_url;
use crate::utils::wayland;

use crate::utils::errors::{Error, Result};

/// One local copy, as the watcher saw it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Copied {
    pub content: Content,
    /// The program it was copied from, a password manager, marked it as
    /// not for showing or keeping.
    pub secret: bool,
}

/// Session clipboard abstraction so unit tests don't need a live Wayland
/// session. `X11Clipboard` below is the second impl (xclip preferred, xsel
/// fallback — Task 1.6 Backend C).
#[async_trait::async_trait]
pub trait ClipboardBackend: Send + Sync {
    /// Backend name for logs ("wayland").
    fn name(&self) -> &str;

    /// Write text to the session clipboard.
    fn set(&self, content: &str) -> Result<()>;

    /// Put a file on the session clipboard, to paste it in a file manager
    /// or a message.
    fn set_file(&self, path: &Path) -> Result<()>;

    /// What is on the session clipboard now. `None` when nothing is.
    async fn read(&self) -> Result<Option<Copied>>;

    /// Spawn a persistent watcher that pushes each newly observed clipboard
    /// content into `tx`. Returns Err if the watcher cannot be started;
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
pub struct WaylandClipboard {
    /// Whether the desktop tells it of every copy.
    tells: bool,
}

impl WaylandClipboard {
    /// Detect a usable Wayland clipboard: session env present and both
    /// wl-clipboard binaries on PATH. Returns None (degrade) otherwise.
    fn detect(tells: bool) -> Option<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none()
            || std::env::var_os("XDG_RUNTIME_DIR").is_none()
        {
            return None;
        }
        if !binary_in_path("wl-copy") || !binary_in_path("wl-paste") {
            return None;
        }
        Some(Self { tells })
    }
}

/// The clipboard of the session this program runs in.
pub(super) fn of_session(session: DisplayServer) -> Option<Arc<dyn ClipboardBackend>> {
    match session {
        DisplayServer::Wayland => {
            let tells = wayland::socket().is_none_or(|socket| tells_of_copies(&socket));
            on_wayland(
                tells,
                WaylandClipboard::detect(tells),
                X11Clipboard::detect(),
            )
        }
        DisplayServer::X11 => X11Clipboard::detect().map(|x11| Arc::new(x11) as _),
        DisplayServer::None => None,
    }
}

/// GNOME tells no Wayland program in the background what is copied, but
/// keeps the clipboard of X11 the same as its own.
fn on_wayland(
    tells: bool,
    wayland: Option<WaylandClipboard>,
    x11: Option<X11Clipboard>,
) -> Option<Arc<dyn ClipboardBackend>> {
    match x11 {
        Some(x11) if !tells => Some(Arc::new(x11)),
        _ => wayland.map(|wayland| Arc::new(wayland) as _),
    }
}

/// Whether the compositor has what `wl-paste --watch` needs. One that does
/// not say is taken for one that has.
fn tells_of_copies(socket: &Path) -> bool {
    match wayland::Connection::to(socket) {
        Ok(desktop) => [
            "ext_data_control_manager_v1",
            "zwlr_data_control_manager_v1",
        ]
        .iter()
        .any(|interface| desktop.has(interface)),
        Err(e) => {
            info!(error = %e, event = "compositor_unknown", "Could not ask the desktop about its clipboard");
            true
        }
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
fn wl_write(args: &[&str], content: &str) -> Result<()> {
    use std::process::{Command, Stdio};

    let child = Command::new("wl-copy")
        .args(args)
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

/// The clipboard's form of one file (RFC 2483).
fn uri_list(path: &Path) -> String {
    format!("{}\r\n", file_url::of(path))
}

#[async_trait::async_trait]
impl ClipboardBackend for WaylandClipboard {
    fn name(&self) -> &str {
        "wayland"
    }

    fn set(&self, content: &str) -> Result<()> {
        wl_write(&[], content)
    }

    fn set_file(&self, path: &Path) -> Result<()> {
        wl_write(&["--type", content::FILES], &uri_list(path))
    }

    async fn read(&self) -> Result<Option<Copied>> {
        Source::WL_PASTE.read(false).await
    }

    fn spawn_watcher(&self, tx: UnboundedSender<Copied>) -> Result<()> {
        if !self.tells {
            return Err(Error::ServiceUnavailable(
                "this desktop tells only X11 programs what is copied; what is copied here \
                 reaches the devices once xclip is installed and rust-connect restarted"
                    .to_string(),
            ));
        }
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

    fn source(self) -> Source<'static> {
        match self {
            X11Tool::Xclip => Source::XCLIP,
            X11Tool::Xsel => Source::XSEL,
        }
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
fn x11_write(tool: X11Tool, args: &[&str], content: &str) -> Result<()> {
    use std::process::{Command, Stdio};

    let child = Command::new(tool.binary_name())
        .args(tool.write_args())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::io(format!("failed to spawn {}: {e}", tool.binary_name()), None))?;
    feed_and_wait(child, tool.binary_name(), content)
}

#[async_trait::async_trait]
impl ClipboardBackend for X11Clipboard {
    fn name(&self) -> &str {
        match self.tool {
            X11Tool::Xclip => "x11-xclip",
            X11Tool::Xsel => "x11-xsel",
        }
    }

    fn set(&self, content: &str) -> Result<()> {
        x11_write(self.tool, &[], content)
    }

    fn set_file(&self, path: &Path) -> Result<()> {
        match self.tool {
            X11Tool::Xclip => x11_write(self.tool, &["-t", content::FILES], &uri_list(path)),
            X11Tool::Xsel => Err(Error::ServiceUnavailable(
                "xsel puts only text on the clipboard; files need xclip".to_string(),
            )),
        }
    }

    async fn read(&self) -> Result<Option<Copied>> {
        self.tool.source().read(false).await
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
                // The line is about the copy that was announced; what is read
                // may be a newer one, so the mark is looked up as well. An
                // older wl-paste announces no state at all.
                match Source::WL_PASTE.read(state == "sensitive").await {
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

/// The type a password manager offers beside the text. wl-copy's
/// `--sensitive` offers it too.
const PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

/// What is copied is read into memory, and a larger picture is left out.
const MAX_READ: u64 = 100 * 1024 * 1024;

/// Text that is another one each time it is read is read no more than this
/// many times over.
const LOOKS: usize = 3;

/// How one program reads the clipboard.
#[derive(Clone, Copy)]
struct Source<'a> {
    program: &'a str,
    /// Lists the types on offer, if it can.
    list: Option<&'a [&'a str]>,
    text: &'a [&'a str],
    /// Reads the type named after them.
    typed: &'a [&'a str],
    /// How long the one that owns the clipboard may be silent.
    patience: std::time::Duration,
}

/// What was on offer at one moment.
struct Offered {
    secret: bool,
    forms: Vec<Form>,
}

impl Source<'static> {
    /// `text` is wl-paste's name for any text type. Without a type it hands
    /// back whatever was copied, an image's bytes included; with nothing of
    /// the type on offer it exits 1.
    const WL_PASTE: Self = Source {
        program: "wl-paste",
        list: Some(&["--list-types"]),
        text: &["--no-newline", "--type", "text"],
        typed: &["--no-newline", "--type"],
        patience: PATIENCE,
    };
    const XCLIP: Self = Source {
        program: "xclip",
        list: Some(&["-o", "-selection", "clipboard", "-t", "TARGETS"]),
        text: &["-o", "-selection", "clipboard"],
        typed: &["-o", "-selection", "clipboard", "-t"],
        patience: PATIENCE,
    };
    const XSEL: Self = Source {
        program: "xsel",
        list: None,
        text: &["--clipboard", "--output"],
        typed: &[],
        patience: PATIENCE,
    };
}

impl Source<'_> {
    /// The clipboard's content and whether it is marked as secret. Text that
    /// does not hold still counts as secret: it is not known what was read.
    async fn read(&self, announced_secret: bool) -> Result<Option<Copied>> {
        let mut unsure = None;
        for _ in 0..LOOKS {
            match self.look(announced_secret).await {
                Ok(Some((copied, true))) => return Ok(Some(copied)),
                Ok(Some((copied, false))) => unsure = Some(copied),
                Ok(None) => break,
                // It was read before, and may not be announced again.
                Err(_) if unsure.is_some() => break,
                Err(e) => return Err(e),
            }
        }
        Ok(unsure.map(|copied| Copied {
            secret: true,
            ..copied
        }))
    }

    /// One look at the clipboard, and whether the mark is surely that of the
    /// content. The two cannot be read in one go, and a password manager may
    /// clear the clipboard (or another copy land on it) in between, so the
    /// mark is read on both sides of the content, and either one counts. A
    /// password can also come and go between the two: text without a mark is
    /// read a second time, and has to be the same.
    async fn look(&self, announced_secret: bool) -> Result<Option<(Copied, bool)>> {
        let before = self.offered().await;
        for form in before.forms {
            let Some(content) = self.content(form).await? else {
                continue;
            };
            let secret = announced_secret || before.secret || self.offered().await.secret;
            let is_sure = secret
                || !matches!(content, Content::Text(_))
                || matches!(self.content(form).await, Ok(Some(again)) if again == content);
            return Ok(Some((Copied { content, secret }, is_sure)));
        }
        Ok(None)
    }

    async fn content(&self, form: Form) -> Result<Option<Content>> {
        let bytes = match form {
            Form::Text => self.run(self.text, None).await?,
            Form::Files => self.run(self.typed, Some(content::FILES)).await?,
            Form::Picture { mime, .. } => self.run(self.typed, Some(mime)).await?,
        };
        Ok(bytes.and_then(|bytes| form.content(bytes)))
    }

    /// No list leaves the mark open, and then the copy counts as secret: a
    /// copy held back by mistake can still be sent, a password that was
    /// sent cannot be taken back.
    async fn offered(&self) -> Offered {
        let types = match self.list {
            Some(list) => self.run(list, None).await.ok().flatten(),
            None => None,
        };
        let Some(types) = types else {
            debug!(
                event = "clipboard_hint_unread",
                "Could not read whether what was copied is a password; treating it as one"
            );
            return Offered {
                secret: true,
                forms: vec![Form::Text],
            };
        };
        let types = String::from_utf8_lossy(&types);
        Offered {
            secret: types.lines().any(|offered| offered.trim() == PASSWORD_HINT),
            forms: content::forms(&types),
        }
    }

    /// When the selection was taken, as its owner counts. Not all tell.
    async fn taken_at(&self) -> Option<Vec<u8>> {
        let time = self.run(self.typed, Some("TIMESTAMP")).await;
        time.ok().flatten().filter(|time| !time.is_empty())
    }

    /// The program's output, or `None` when it failed: an empty clipboard,
    /// or nothing of the type on it. The program asks the one that owns the
    /// clipboard, which may never answer.
    async fn run(&self, args: &[&str], mime: Option<&str>) -> Result<Option<Vec<u8>>> {
        use tokio::io::AsyncReadExt;
        let name = self.program;
        let io = |what: &str, e| Error::io(format!("{what} {name}: {e}"), None);
        let late = |_| {
            let limit = self.patience.as_secs();
            Error::io(format!("{name} was silent for {limit}s"), None)
        };
        let mut child = tokio::process::Command::new(name)
            .args(args)
            .args(mime)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| io("failed to spawn", e))?;
        let mut bytes = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let mut stdout = stdout.take(MAX_READ + 1);
            loop {
                let read = stdout.read_buf(&mut bytes);
                let read = tokio::time::timeout(self.patience, read).await;
                if read
                    .map_err(late)?
                    .map_err(|e| io("failed to read from", e))?
                    == 0
                {
                    break;
                }
            }
        }
        if bytes.len() as u64 > MAX_READ {
            info!(
                event = "clipboard_too_large",
                "What was copied is too large to pass on"
            );
            return Ok(None);
        }
        let status = tokio::time::timeout(self.patience, child.wait()).await;
        let status = status
            .map_err(late)?
            .map_err(|e| io("failed to wait on", e))?;
        Ok(status.success().then_some(bytes))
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
        match tool.source().read(false).await {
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
    // Reading a large picture twice a second would keep its program busy.
    let mut picture_from: Option<Vec<u8>> = None;
    loop {
        tokio::time::sleep(X11_POLL_INTERVAL).await;
        // Asking when it was copied takes a program too, so only a picture is
        // asked that. The first time it is not known, and it is read again.
        let taken_at = match (tool, &picture_from) {
            (X11Tool::Xclip, Some(_)) => tool.source().taken_at().await,
            _ => None,
        };
        if taken_at.is_some() && picture_from == taken_at {
            continue;
        }
        picture_from = None;
        match tool.source().read(false).await {
            Ok(Some(copied)) => {
                if matches!(copied.content, Content::Picture(_)) {
                    picture_from = Some(taken_at.unwrap_or_default());
                }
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

const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);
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

    /// GNOME tells only X11 programs of every copy.
    #[test]
    fn copies_are_heard_of_where_the_desktop_tells_of_them() {
        use crate::utils::wayland::fake::compositor;
        for (serves, tells) in [
            (&["wl_seat", "wl_output"][..], false),
            (&["wl_seat", "ext_data_control_manager_v1"], true),
            (&["zwlr_data_control_manager_v1"], true),
        ] {
            let desktop = compositor(serves, |_, _| None, 1, "");
            assert_eq!(tells_of_copies(&desktop.path), tells, "{serves:?}");
        }
        assert!(tells_of_copies(Path::new("/nonexistent")), "not known");

        let name = |tells, wl: bool, x11: bool| {
            let wayland = wl.then_some(WaylandClipboard { tells });
            let x11 = x11.then_some(X11Clipboard {
                tool: X11Tool::Xclip,
            });
            on_wayland(tells, wayland, x11).map(|backend| backend.name().to_string())
        };
        assert_eq!(name(true, true, true).as_deref(), Some("wayland"));
        assert_eq!(name(false, true, true).as_deref(), Some("x11-xclip"));
        assert_eq!(name(false, false, true).as_deref(), Some("x11-xclip"));
        assert_eq!(name(false, true, false).as_deref(), Some("wayland"));
        // The X11 clipboard may not be the desktop's.
        assert_eq!(name(true, false, true), None);
    }

    /// Nothing is started again and again that cannot work.
    #[tokio::test]
    async fn no_watch_is_kept_up_where_it_can_hear_nothing() {
        let (tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let deaf = WaylandClipboard { tells: false };
        let error = deaf.spawn_watcher(tx).expect_err("it is deaf").to_string();
        assert!(error.contains("xclip"), "{error}");
        assert!(heard.recv().await.is_none());
    }

    /// Stands in for wl-paste, with a file per type it offers.
    struct FakePaste {
        dir: tempfile::TempDir,
        program: String,
    }

    impl FakePaste {
        fn new(offers: &[(&str, &[u8])]) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let program = dir.path().join("wl-paste");
            // As wl-paste 2.3.0: `text` is any text type, and a type that is
            // not on offer ends it with 1.
            let script = "#!/bin/sh\ncd \"$(dirname \"$0\")/types\" || exit 2\n\
                case \"$*\" in\n\
                --list-types) echo . >> ../lists; cat ../list-$(wc -l < ../lists) 2>/dev/null || cat ../list;;\n\
                '--no-newline --type text') echo . >> ../reads; cat ../text-$(wc -l < ../reads) 2>/dev/null || cat text_* 2>/dev/null || exit 1;;\n\
                '--no-newline --type '*) cat \"$(echo \"$3\" | tr / _)\" 2>/dev/null || exit 1;;\n\
                *) exit 2;;\nesac\n";
            crate::utils::test_support::write_program(&program, script);
            std::fs::create_dir(dir.path().join("types")).expect("types");
            for (mime, bytes) in offers {
                let file = dir.path().join("types").join(mime.replace('/', "_"));
                std::fs::write(file, bytes).expect("a type");
            }
            let types: Vec<&str> = offers.iter().map(|(mime, _)| *mime).collect();
            let this = Self {
                program: program.to_str().expect("utf-8 path").to_string(),
                dir,
            };
            this.lists("list", &types);
            this
        }

        fn lists(&self, file: &str, types: &[&str]) {
            let list = types.join("\n") + "\n";
            std::fs::write(self.dir.path().join(file), list).expect("list");
        }

        async fn read(&self, announced_secret: bool) -> Option<Copied> {
            let source = Source {
                program: &self.program,
                ..Source::WL_PASTE
            };
            source.read(announced_secret).await.expect("read")
        }

        async fn content(&self) -> Option<Content> {
            self.read(false).await.map(|copied| copied.content)
        }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\xff\xfe";

    #[tokio::test]
    async fn text_a_file_and_a_picture_are_read() {
        let text = FakePaste::new(&[("text/plain", b"copied words")]);
        assert_eq!(
            text.content().await,
            Some(Content::Text("copied words".into()))
        );

        // A 672 KB picture once went out as 1.6 MB of replacement
        // characters (2026-12-10).
        let picture = FakePaste::new(&[("image/png", PNG), ("text/html", b"<img>")]);
        let Some(Content::Picture(read)) = picture.content().await else {
            panic!("a picture");
        };
        assert_eq!((read.extension, &*read.bytes), ("png", PNG));

        let file = FakePaste::new(&[("text/uri-list", b"file:///a.txt\r\n")]);
        assert_eq!(file.content().await, Some(Content::File("/a.txt".into())));

        // Not a file here, but still text.
        let far = FakePaste::new(&[("text/uri-list", b"smb://s/a"), ("text/html", b"")]);
        assert_eq!(far.content().await, Some(Content::Text("smb://s/a".into())));
        assert_eq!(FakePaste::new(&[]).content().await, None);
    }

    /// The mark is one of the types on offer; not knowing counts as secret.
    /// One seen on either side of the text counts: the manager may have
    /// cleared the clipboard since, or put the password there meanwhile.
    #[tokio::test]
    async fn a_password_mark_is_read_on_either_side() {
        let marked = ["text/plain", PASSWORD_HINT];
        let plain = ["text/plain"];
        for (announced, before, after, secret) in [
            (false, &marked[..], &plain[..], true),
            (false, &plain[..], &marked[..], true),
            (true, &plain[..], &plain[..], true),
            (false, &plain[..], &plain[..], false),
        ] {
            let paste = FakePaste::new(&[("text/plain", b"x")]);
            paste.lists("list-1", before);
            paste.lists("list-2", after);
            let copied = paste.read(announced).await.expect("a copy");
            assert_eq!(copied.secret, secret, "{announced} {before:?} {after:?}");
        }
        let paste = FakePaste::new(&[("text/plain", b"x")]);
        std::fs::remove_file(paste.dir.path().join("list")).expect("no list");
        assert!(paste.read(false).await.expect("a copy").secret);
    }

    /// Two ordinary copies with a password between them: no mark is seen on
    /// either side of it.
    #[tokio::test]
    async fn a_password_between_two_copies_is_not_taken_for_one_of_them() {
        let copies = |texts: &[&str]| {
            let paste = FakePaste::new(&[("text/plain", b"after")]);
            for (n, text) in (1..).zip(texts) {
                let file = paste.dir.path().join(format!("text-{n}"));
                std::fs::write(file, text).expect("a text");
            }
            paste
        };
        let read = |paste: FakePaste| async move {
            let copied = paste.read(false).await.expect("a copy");
            let text = copied.content.text().expect("text").to_string();
            (text, copied.secret)
        };
        let ordinary = ("after".to_string(), false);
        assert_eq!(read(copies(&["hunter2"])).await, ordinary);
        assert_eq!(read(copies(&["before", "hunter2"])).await, ordinary);
        // It never holds still, so it is not known what was read.
        let restless: Vec<String> = (0..20).map(|n| n.to_string()).collect();
        let restless: Vec<&str> = restless.iter().map(String::as_str).collect();
        assert!(read(copies(&restless)).await.1);
        // Gone when it is looked at again.
        let once = copies(&["hunter2"]);
        std::fs::remove_file(once.dir.path().join("types/text_plain")).expect("gone");
        assert!(read(once).await.1);
    }

    /// The program that has it answers once and never again.
    #[tokio::test]
    async fn a_copy_that_was_read_is_not_lost_when_it_cannot_be_read_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("wl-paste");
        let script = "#!/bin/sh\ncd \"$(dirname \"$0\")\"\n\
            [ \"$*\" = --list-types ] && { echo text/plain; exit; }\n\
            [ -e read ] && exec sleep 60\n: > read; printf words\n";
        crate::utils::test_support::write_program(&program, script);
        let source = Source {
            program: program.to_str().expect("utf-8 path"),
            patience: std::time::Duration::from_millis(600),
            ..Source::WL_PASTE
        };
        let copied = source.read(false).await.expect("read").expect("a copy");
        assert_eq!(copied.content.text(), Some("words"));
        assert!(copied.secret, "it is not known whose it is");
        source.read(false).await.expect_err("nothing was read");
    }

    /// A picture that keeps coming may take its time; one that stopped is
    /// not waited for.
    #[tokio::test]
    async fn only_silence_ends_a_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("paste");
        let script = "#!/bin/sh\nfor i in 1 2 3 4 5; do echo $i; sleep $1; done\n";
        crate::utils::test_support::write_program(&program, script);
        let source = Source {
            program: program.to_str().expect("utf-8 path"),
            patience: std::time::Duration::from_millis(600),
            ..Source::WL_PASTE
        };
        let read = source.run(&["0.2"], None).await.expect("read");
        assert_eq!(read.as_deref(), Some(&b"1\n2\n3\n4\n5\n"[..]));
        source.run(&["5"], None).await.expect_err("it went silent");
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
        assert_eq!(X11Tool::Xsel.write_args(), &["--clipboard", "--input"]);
        assert_eq!(X11Tool::Xclip.binary_name(), "xclip");
        assert_eq!(X11Tool::Xsel.binary_name(), "xsel");
    }

    #[test]
    fn test_content_hash_distinguishes_content_matches_identical() {
        // Sanity pin for the poll watcher's dedup key: same content, same
        // hash; different content, (almost certainly) different hash.
        let hash = |text: &str, secret| {
            content_hash(&Copied {
                content: Content::Text(text.to_string()),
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
