//! Clipboard plugin
//!
//! Single Responsibility: Bidirectional clipboard sync between the desktop
//! session clipboard (via wl-copy/wl-paste on Wayland) and paired devices.
//!
//! Wire shapes (upstream-verified, Android is the oracle):
//! - `kdeconnect.clipboard` — `{"content": "<text>"}`, no timestamp. Sent
//!   whenever a device's local clipboard changes (kdeconnect-android
//!   ClipboardPlugin.kt:77-81 `propagateClipboard`, and :151-160 for the body
//!   contract; kdeconnect-kde clipboardplugin.cpp:131-138). Receivers apply it
//!   unconditionally (ClipboardPlugin.kt:43-46, clipboardplugin.cpp:186-187).
//! - `kdeconnect.clipboard.connect` — `{"content": "<text>", "timestamp": <ms
//!   since epoch>}`, sent once on connect with the last-known content and its
//!   update time (ClipboardPlugin.kt:83-98, 101-105, and :162-177 for the
//!   body contract; kdeconnect-kde connected()→sendConnectPacket,
//!   clipboardplugin.cpp:39-42, 141-152). Receivers IGNORE it when the
//!   timestamp is 0 (unknown) or older than their own last update
//!   (ClipboardPlugin.kt:48-52, clipboardplugin.cpp:188-194); a missing
//!   `content` key leaves the clipboard untouched (ClipboardPlugin.kt:53).
//!
//! Echo-loop suppression: writing phone content to the session clipboard
//! re-fires our own watcher. Both upstreams suppress by CONTENT EQUALITY, not
//! tokens: kdeconnect-kde refreshes its cached content BEFORE calling
//! setMimeData so the change signal compares equal and returns early
//! (clipboardlistener.cpp:112-118 feeding :103); GSConnect sets
//! `_localBuffer = _remoteBuffer` before writing so clipboardPush's
//! `_remoteBuffer !== _localBuffer` guard fails
//! (gsconnect src/service/plugins/clipboard.js:163-168 feeding :144). We do
//! the same: state is updated before the wl-copy write, and the watcher drops
//! any change identical to the stored content.
//!
//! Watcher mechanism: a supervised `wl-paste --watch <notifier>` subprocess
//! whose notifier prints one line per clipboard change; each line triggers a
//! fresh read of what is there (timeout-guarded). This is GSConnect's
//! mechanism verbatim
//! (`wl-paste -w dbus-send ...` + on-demand `wl-paste -n`, gsconnect
//! src/wl_clipboard.js:67-74 and :208) with the dbus notifier swapped for
//! stdout lines. The supervisor restarts the watcher with capped exponential
//! backoff after unexpected exits (compositor restart, wl-paste crash);
//! clean shutdown (plugin dropped) does not restart.
//!
//! X11 backend (Task 1.6 Backend C, vk #1010): `xclip` preferred, `xsel`
//! fallback (both probed with `binary_in_path`, same as wl-copy/wl-paste
//! above). DIVERGENCE, documented: upstream (kdeconnect-kde, GSConnect) is
//! event-driven via QClipboard::dataChanged() / GtkClipboard "owner-change",
//! native toolkit signals with no CLI equivalent on X11 the way `wl-paste
//! --watch` gives Wayland one. This backend uses `clipnotify`
//! (github.com/cdown/clipnotify) when present — a one-shot "block until the
//! next XFixes SelectionNotify, then exit" program, looped the same way the
//! classic `while clipnotify; do ...; done` shell idiom does, so it stays
//! genuinely event-driven and needs no dedup (mirrors wl-paste --watch's own
//! shape: one push per real change). Without `clipnotify` — the common case,
//! since it is a niche tool most systems do not ship — it falls back to
//! polling `xclip -o -selection clipboard` (or the xsel equivalent) on a
//! fixed interval with content-checksum dedup, since a poll loop re-reads
//! unconditionally every tick and would otherwise repush the same unchanged
//! content forever. Backend PICK order at plugin init
//! (`enable_session_backend`): `WAYLAND_DISPLAY` set → Wayland; else
//! `DISPLAY` set → X11; neither → degraded, same as today. `WAYLAND_DISPLAY`
//! is checked first because XWayland means `DISPLAY` is very often ALSO set
//! under a native Wayland session — checking it first is what keeps a
//! Wayland session from being picked as X11 by accident.
//!
//! Capability honesty: incoming and outgoing both advertise
//! `kdeconnect.clipboard` + `kdeconnect.clipboard.connect`, matching upstream
//! (kdeconnect-kde kdeconnect_clipboard.json X-KdeConnect-SupportedPacketType
//! / X-KdeConnect-OutgoingPacketType; ClipboardPlugin.kt:111-113; gsconnect
//! clipboard.js:15-22), and `kdeconnect.clipboard.file`, which only
//! kdeconnect-kde has: `{"filename": "<name>"}` with the file, or the copied
//! picture, as its payload (clipboardplugin.cpp:84-128, 156-183).
//!
//! Degradation (mousepad.rs pattern): if no usable session clipboard exists
//! (no Wayland env, wl-clipboard not installed) the plugin logs
//! `clipboard_backend_unavailable`, keeps advertising, and degrades to
//! store-and-event only — it never crashes and never silently pretends to
//! have written the desktop clipboard. The backend is enabled ONLY at the
//! production entry point (bootstrap.rs `create_state`); AppState::new, which
//! the test suite exercises, never touches the real session clipboard.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};

use super::plugin::Plugin;
use super::tool::Tool;

mod backend;
mod content;
mod files;
#[cfg(test)]
mod files_tests;

use backend::DisplayServer;
pub use backend::{ClipboardBackend, Copied, WaylandClipboard, X11Clipboard};
pub use content::{Content, Picture};
use files::Offer;

/// The name `Plugin::name` returns — what the per-device switch is keyed
/// by, and the plugin this one's sends name.
pub const PLUGIN_NAME: &str = "clipboard";

/// More are not copied before the watcher has told of the first.
const KNOWN_CODES: usize = 8;

#[derive(Default)]
struct ClipboardState {
    content: Option<Content>,
    /// The content was copied here and marked as secret, or is a one-time
    /// code.
    secret: bool,
    /// The last one-time codes we wrote to the session clipboard, where they
    /// have no mark. The watcher may be behind: what was copied before it can
    /// come after it.
    codes: std::collections::VecDeque<String>,
    /// ms since epoch of the last accepted change, local or remote.
    timestamp: i64,
    /// Goes up with everything a device puts here: of two on their way to
    /// the session's clipboard, only the last is written.
    turn: u64,
    /// Ends the file that is on its way, once something newer is here.
    arriving: CancellationToken,
    /// The device it comes from.
    arriving_from: String,
    /// The last text each device sent, also one that was not let in.
    received: HashMap<String, String>,
}

impl ClipboardState {
    fn set(&mut self, content: Content, secret: bool, timestamp: i64) {
        self.content = Some(content);
        self.secret = secret;
        self.timestamp = timestamp;
        self.arriving.cancel();
    }

    /// [`Self::set`], from a device. Returns whose turn it is to be written.
    fn set_remote(&mut self, content: Content, secret: bool, timestamp: i64) -> u64 {
        self.set(content, secret, timestamp);
        self.turn += 1;
        self.turn
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The packet for a text: its content only, no timestamp
/// (ClipboardPlugin.kt:77-81).
fn text_packet(text: &str) -> Packet {
    Packet::new(
        "kdeconnect.clipboard".to_string(),
        serde_json::json!({ "content": text }),
    )
}

/// Shared decision core: state + event broadcast + the suppress/send rules.
/// Kept separate from ClipboardPlugin so the watcher task can hold it without
/// holding the whole plugin.
struct ClipboardCore {
    state: RwLock<ClipboardState>,
    /// Held while the session's clipboard is written.
    writing: tokio::sync::Mutex<()>,
    plugin_events: Arc<PluginEventBroadcaster>,
}

impl ClipboardCore {
    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, ClipboardState> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, ClipboardState> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    /// What was copied, marked as secret if it is a one-time code.
    fn knowing_codes(&self, mut copied: Copied) -> Copied {
        let state = self.read_state();
        let is = |code: &String| copied.content.text() == Some(code.as_str());
        copied.secret |= state.codes.iter().any(is);
        drop(state);
        copied
    }

    fn announce(&self, device_id: &str, content: &Content) {
        let device_id = device_id.to_string();
        self.plugin_events.broadcast(match content {
            Content::Text(text) => PluginEvent::ClipboardUpdate {
                device_id,
                content: text.clone(),
            },
            Content::File(_) | Content::Picture(_) => PluginEvent::ClipboardFile {
                device_id,
                filename: content.filename().unwrap_or_default(),
            },
        });
    }

    /// A local clipboard change observed by the watcher. Returns whether it
    /// is one to pass on.
    fn apply_local_change(&self, copied: &Copied) -> bool {
        let Copied { content, secret } = copied;
        // Empty selections are never propagated: GSConnect neither clears the
        // remote nor sends them (gsconnect
        // src/service/plugins/clipboard.js:149-156); kdeconnect-kde ignores
        // empty changes (clipboardlistener.cpp:103).
        if content.text().is_some_and(str::is_empty) {
            return false;
        }

        {
            let mut state = self.write_state();
            // Own-write echo / duplicate suppression by content equality:
            // kdeconnect-kde refreshes its cache before writing so the change
            // signal compares equal (clipboardlistener.cpp:112-118 -> :103);
            // GSConnect's `_remoteBuffer !== _localBuffer` guard
            // (clipboard.js:144) does the same after clipboardPull primed the
            // buffer (:163-168).
            // The same text with the mark gone is a new copy: it was held
            // back from some devices before.
            if state.content.as_ref() == Some(content) && state.secret == *secret {
                return false;
            }
            state.set(content.clone(), *secret, now());
        }
        self.announce("local", content);
        true
    }

    /// Remote `kdeconnect.clipboard` content. Applied unconditionally — the
    /// packet type carries no timestamp (kdeconnect-android
    /// ClipboardPlugin.kt:43-46; kdeconnect-kde clipboardplugin.cpp:186-187).
    /// State is updated BEFORE the caller writes the session clipboard so the
    /// watcher's echo compares equal and is suppressed
    /// (clipboardlistener.cpp:112-118).
    fn apply_remote(&self, device_id: &str, content: String, code: bool) -> u64 {
        let turn = {
            let mut state = self.write_state();
            if code {
                // One of them may still be on its way back from the watcher.
                state.codes.push_back(content.clone());
                if state.codes.len() > KNOWN_CODES {
                    state.codes.pop_front();
                }
            }
            state.set_remote(Content::Text(content.clone()), code, now())
        };
        let content = Content::Text(content);
        self.announce(device_id, &content);
        turn
    }

    /// A file begins to arrive, and takes the place of one that still does.
    fn expect_file(&self, device_id: &str) -> CancellationToken {
        let mut state = self.write_state();
        state.arriving.cancel();
        state.arriving_from = device_id.to_string();
        state.arriving = CancellationToken::new();
        state.arriving.clone()
    }

    /// Nothing more comes from the device.
    fn expect_nothing(&self, device_id: &str) {
        let state = self.read_state();
        if state.arriving_from == device_id {
            state.arriving.cancel();
        }
    }

    /// The file that was `arriving` is here. `None` when something newer is.
    fn apply_remote_file(
        &self,
        device_id: &str,
        path: PathBuf,
        arriving: &CancellationToken,
    ) -> Option<u64> {
        let content = Content::File(path);
        let turn = {
            let mut state = self.write_state();
            if arriving.is_cancelled() {
                return None;
            }
            state.set_remote(content.clone(), false, now())
        };
        self.announce(device_id, &content);
        Some(turn)
    }

    /// Phone→desktop write path, one at a time and not for what a device
    /// has replaced meanwhile. Backends do blocking subprocess I/O
    /// (std::process wl-copy), so the write runs on the blocking thread pool:
    /// a large payload or a stuck wl-copy must not stall a tokio worker on
    /// the async handle_packet path. (The watcher's reads already use
    /// tokio::process; spawn_blocking keeps the backend's writes synchronous
    /// so test mocks stay trivial.)
    /// Returns whether the content is on the clipboard.
    async fn write(
        &self,
        backend: Option<Arc<dyn ClipboardBackend>>,
        turn: u64,
        write: impl FnOnce(&dyn ClipboardBackend) -> Result<()> + Send + 'static,
    ) -> bool {
        let _one_at_a_time = self.writing.lock().await;
        self.read_state().turn == turn && write_with(backend, write).await
    }

    /// Remote `kdeconnect.clipboard.connect` content. Returns its turn when
    /// the content was accepted (caller should write it to the session
    /// clipboard). Timestamp gate: ignore when the packet timestamp is 0
    /// (unknown) or older than our last update — kdeconnect-android
    /// ClipboardPlugin.kt:48-52; kdeconnect-kde clipboardplugin.cpp:188-194.
    fn apply_remote_connect(
        &self,
        device_id: &str,
        content: String,
        timestamp: i64,
    ) -> Option<u64> {
        let turn = {
            let mut state = self.write_state();
            if timestamp == 0 || timestamp < state.timestamp {
                debug!(
                    device_id = %device_id,
                    packet_ts = timestamp,
                    our_ts = state.timestamp,
                    event = "clipboard_connect_stale",
                    "Ignoring clipboard.connect with stale/unknown timestamp"
                );
                return None;
            }
            // A phone may send a timestamp from the future (a skewed
            // clock, or a hostile `i64::MAX`). Storing it verbatim makes
            // every later timestamp-gated write a no-op (`update_content`
            // and the next `clipboard.connect` only accept a timestamp
            // newer than the stored one) until a local copy or a plain
            // clipboard packet replaces it. Clamp to now; the content is
            // still accepted.
            let stored_ts = timestamp.min(now());
            if stored_ts != timestamp {
                debug!(
                    device_id = %device_id,
                    packet_ts = timestamp,
                    stored_ts = stored_ts,
                    event = "clipboard_connect_timestamp_clamped",
                    "Clamped a future clipboard timestamp to now"
                );
            }
            state.set_remote(Content::Text(content.clone()), false, stored_ts)
        };
        self.announce(device_id, &Content::Text(content));
        Some(turn)
    }
}

pub struct ClipboardPlugin {
    core: Arc<ClipboardCore>,
    backend: RwLock<Option<Arc<dyn ClipboardBackend>>>,
    connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    device_settings: Arc<super::DeviceSettingsStore>,
    watcher_started: AtomicBool,
    /// Where received files are kept; without it they are refused.
    files: Option<PathBuf>,
    /// The devices being told that a file of theirs is not wanted.
    refusing: Arc<Mutex<HashSet<String>>>,
}

/// Until it is dropped, the device is being told.
struct Refusing(Arc<Mutex<HashSet<String>>>, String);

impl Drop for Refusing {
    fn drop(&mut self) {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.remove(&self.1);
    }
}

impl ClipboardPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            core: Arc::new(ClipboardCore {
                state: RwLock::default(),
                writing: tokio::sync::Mutex::default(),
                plugin_events,
            }),
            backend: RwLock::new(None),
            connection_manager: None,
            device_settings: Arc::default(),
            watcher_started: AtomicBool::new(false),
            files: None,
            refusing: Arc::default(),
        }
    }

    /// `None` while the device is still being told of one before.
    fn refusing(&self, device_id: &str) -> Option<Refusing> {
        let mut all = self.refusing.lock().unwrap_or_else(|e| e.into_inner());
        let is_first = all.insert(device_id.to_string());
        is_first.then(|| Refusing(self.refusing.clone(), device_id.to_string()))
    }

    /// Keep the files that arrive for the clipboard in `folder`.
    pub fn with_files(mut self, folder: PathBuf) -> Self {
        self.files = Some(folder);
        self
    }

    /// Which devices get what is copied here. Without it, all of them. Wire
    /// it before the connection manager, which can start the watcher.
    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
        self
    }

    /// Wire the daemon's connection manager — the fan-out path for local
    /// clipboard changes, mirroring share.rs's with_connection_manager.
    pub fn with_connection_manager(
        mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        self.connection_manager = Some(connection_manager);
        self.try_start_watcher();
        self
    }

    /// Inject a session clipboard backend (unit tests use a mock).
    pub fn set_backend(&self, backend: Arc<dyn ClipboardBackend>) {
        {
            let mut guard = self.backend.write().unwrap_or_else(|e| e.into_inner());
            *guard = Some(backend);
        }
        self.try_start_watcher();
    }

    /// Detect and enable the real session clipboard backend. Called ONLY from
    /// the production entry point (bootstrap.rs create_state) — never from
    /// AppState::new, which the test suite exercises against the developer's
    /// live session. Degrades with a log event, mousepad-style, when no
    /// backend is available.
    pub fn enable_session_backend(&self) {
        let display_server = DisplayServer::from_env_presence(
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
            std::env::var_os("DISPLAY").is_some(),
        );
        let backend: Option<Arc<dyn ClipboardBackend>> = match display_server {
            DisplayServer::Wayland => {
                WaylandClipboard::detect().map(|b| Arc::new(b) as Arc<dyn ClipboardBackend>)
            }
            DisplayServer::X11 => {
                X11Clipboard::detect().map(|b| Arc::new(b) as Arc<dyn ClipboardBackend>)
            }
            DisplayServer::None => None,
        };
        match backend {
            Some(backend) => {
                info!(
                    event = "clipboard_backend_ready",
                    backend = backend.name(),
                    "Session clipboard backend enabled"
                );
                self.set_backend(backend);
            }
            None => {
                warn!(
                    event = "clipboard_backend_unavailable",
                    display_server = ?display_server,
                    "No usable session clipboard (need WAYLAND_DISPLAY + wl-copy/wl-paste, \
                     or DISPLAY + xclip/xsel). Clipboard sync degraded to store-and-event only."
                );
            }
        }
    }

    fn backend(&self) -> Option<Arc<dyn ClipboardBackend>> {
        self.backend
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Start the wl-paste watcher + fan-out task once both the backend and
    /// the connection manager are present. Idempotent.
    fn try_start_watcher(&self) {
        if self.watcher_started.load(Ordering::SeqCst) {
            return;
        }
        let (Some(cm), Some(backend)) = (self.connection_manager.clone(), self.backend()) else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_err() {
            warn!(
                event = "clipboard_watcher_no_runtime",
                "No tokio runtime in scope; clipboard watcher not started"
            );
            return;
        }
        self.watcher_started.store(true, Ordering::SeqCst);

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Copied>();
        if let Err(e) = backend.spawn_watcher(tx) {
            // Do NOT latch watcher_started on failure: a later
            // set_backend/with_connection_manager must be able to retry, or
            // desktop-to-phone sync stays dead for the process lifetime.
            self.watcher_started.store(false, Ordering::SeqCst);
            warn!(error = %e, event = "clipboard_watcher_unavailable", "Could not start clipboard watcher");
            return;
        }

        let core = self.core.clone();
        let settings = self.device_settings.clone();
        tokio::spawn(async move {
            // Ends the files still on their way once something newer is
            // copied: they would replace it there.
            let mut sending = CancellationToken::new();
            while let Some(copied) = rx.recv().await {
                let copied = core.knowing_codes(copied);
                if !core.apply_local_change(&copied) {
                    continue;
                }
                sending.cancel();
                sending = CancellationToken::new();
                let Copied { content, secret } = copied;
                info!(
                    event = "clipboard_local_change",
                    content = ?content,
                    "Local clipboard changed, syncing to connected devices"
                );
                // Fan out to every connected device the plugin is on for,
                // in the plugin's name: the switch set for it is the one
                // that decides, not who else sends the packet type.
                for device_id in cm.connected_device_ids_with(PLUGIN_NAME).await {
                    let settings = settings.get(&device_id);
                    if !settings.sends_copy(secret) {
                        debug!(
                            device_id = %device_id,
                            secret,
                            event = "clipboard_held_back",
                            "This device's settings hold the copy back"
                        );
                        continue;
                    }
                    if content.text().is_none() {
                        // Android has no clipboard for files.
                        if !cm.peer_takes(&device_id, files::PACKET_TYPE).await {
                            continue;
                        }
                        let (cm, content) = (cm.clone(), content.clone());
                        let cancel = sending.clone();
                        let limit = settings.clipboard_limit();
                        tokio::spawn(async move {
                            let newer = cancel.clone();
                            let sent = files::send(&cm, &device_id, &content, limit, cancel);
                            match sent.await {
                                Err(_) if newer.is_cancelled() => debug!(
                                    device_id = %device_id,
                                    event = "clipboard_send_superseded",
                                    "Something newer was copied than the file being sent"
                                ),
                                Err(e) => warn_not_sent(&device_id, &e),
                                Ok(()) => {}
                            }
                        });
                        continue;
                    }
                    let Some(text) = content.text() else { continue };
                    let packet = text_packet(text);
                    if let Err(e) = cm.send_packet_from(PLUGIN_NAME, &device_id, &packet).await {
                        warn_not_sent(&device_id, &e);
                    }
                }
            }
        });
    }

    /// Send `text`, or else what is on the clipboard here, to one device
    /// because the user says so: neither its settings nor the mark of a
    /// password hold it back (ClipboardPlugin.kt:137-150). Returns when the
    /// device has it.
    ///
    /// The clipboard is read for it: a password manager may have cleared
    /// what we last saw on it.
    pub async fn send_to(&self, device_id: &str, text: Option<&str>) -> Result<()> {
        let connections = self.connection_manager.as_ref();
        let connections = connections
            .ok_or_else(|| Error::ServiceUnavailable("no connections to send over".to_string()))?;
        let content = match text {
            Some(text) => Some(Content::Text(text.to_string())),
            None => match self.backend() {
                Some(backend) => backend.read().await?.map(|copied| copied.content),
                None => self.core.read_state().content.clone(),
            },
        };
        let content =
            content.ok_or_else(|| Error::NotFound("Nothing has been copied yet".to_string()))?;
        if let Some(text) = content.text() {
            let packet = text_packet(text);
            return connections
                .send_packet_from(PLUGIN_NAME, &device_id.to_string(), &packet)
                .await;
        }
        let limit = self.device_settings.get(device_id).clipboard_limit();
        files::send(
            connections,
            device_id,
            &content,
            limit,
            CancellationToken::new(),
        )
        .await
    }

    /// Put the last text the device sent on the clipboard, like GSConnect's
    /// "Clipboard Pull" (clipboard.js:163-170): what its settings kept off
    /// it, or what another copy has replaced. Returns the text and whether
    /// it is there.
    pub async fn take_from(&self, device_id: &str) -> Result<(String, bool)> {
        let text = self.core.read_state().received.get(device_id).cloned();
        let text = text.ok_or_else(|| {
            Error::NotFound(format!("{device_id} has not sent its clipboard yet"))
        })?;
        let written = self.receive_shared_text(device_id, &text).await;
        Ok((text, written))
    }

    /// A device was removed, and with it what it sent.
    pub fn forget_device(&self, device_id: &str) {
        self.core.write_state().received.remove(device_id);
    }

    /// Keep the text for [`Self::take_from`]. Returns whether it may also
    /// go on the clipboard now.
    fn let_in(&self, device_id: &str, text: &str) -> bool {
        let mut state = self.core.write_state();
        state
            .received
            .insert(device_id.to_string(), text.to_string());
        drop(state);
        self.device_settings.get(device_id).clipboard_receive
    }

    /// A file for the clipboard. It arrives on its own.
    async fn receive_file(&self, device_id: &str, offer: Offer) {
        let Some(connections) = self.connection_manager.clone() else {
            return;
        };
        let settings = self.device_settings.get(device_id);
        let wanted = settings.clipboard_receive && offer.fits(settings.clipboard_limit());
        let device_id = device_id.to_string();
        let (Some(folder), true) = (self.files.clone(), wanted) else {
            info!(
                device_id = %device_id,
                event = "clipboard_file_refused",
                "Not taking a file for the clipboard: this device's settings, or its size"
            );
            let Some(refusing) = self.refusing(&device_id) else {
                return;
            };
            tokio::spawn(async move {
                files::refuse(&connections, &device_id, offer).await;
                drop(refusing);
            });
            return;
        };
        let arriving = self.core.expect_file(&device_id);
        let (core, backend) = (self.core.clone(), self.backend());
        let settings = self.device_settings.clone();
        tokio::spawn(async move {
            let cancel = arriving.clone();
            let received = files::receive(&connections, &device_id, offer, &folder, cancel);
            let path = match received.await {
                Ok(path) => path,
                Err(_) if arriving.is_cancelled() => {
                    info!(
                        device_id = %device_id,
                        event = "clipboard_file_superseded",
                        "Something newer is on the clipboard than the file on its way to it"
                    );
                    return;
                }
                Err(e) => {
                    warn!(
                        device_id = %device_id,
                        error = %e,
                        event = "clipboard_file_failed",
                        "A file for the clipboard did not arrive"
                    );
                    return;
                }
            };
            // It may have been turned off since.
            if !settings.get(&device_id).clipboard_receive {
                files::forget(&path).await;
                return;
            }
            let applied = core.apply_remote_file(&device_id, path.clone(), &arriving);
            let Some(turn) = applied else { return };
            let file = path.clone();
            core.write(backend, turn, move |backend| backend.set_file(&file))
                .await;
            files::forget_before(&path).await;
        });
    }

    /// Returns whether the content is on the clipboard.
    async fn write_to_session(&self, content: &str, turn: u64) -> bool {
        let content = content.to_string();
        let write = move |backend: &dyn ClipboardBackend| backend.set(&content);
        self.core.write(self.backend(), turn, write).await
    }

    /// Put text a device shared on the clipboard, like text it copied.
    /// Returns whether it got there.
    pub(crate) async fn receive_shared_text(&self, device_id: &str, text: &str) -> bool {
        let turn = self.core.apply_remote(device_id, text.to_string(), false);
        self.write_to_session(text, turn).await
    }

    /// Put a one-time code of a device's on the clipboard. It goes to
    /// another device only where passwords do. Returns whether it got there.
    pub(crate) async fn receive_code(&self, device_id: &str, code: &str) -> bool {
        let turn = self.core.apply_remote(device_id, code.to_string(), true);
        self.write_to_session(code, turn).await
    }

    /// What is on the clipboard, as last seen.
    pub fn current(&self) -> Option<Content> {
        self.core.read_state().content.clone()
    }

    pub fn get_content(&self) -> Option<String> {
        Some(self.current()?.text()?.to_string())
    }

    /// Local-originated update used by the REST API after it has already
    /// pushed the packet to devices itself
    /// (api/handlers/plugins/clipboard.rs:72-75). Newer timestamps win.
    pub fn update_content(&self, device_id: Option<&str>, content: String, timestamp: Option<i64>) {
        let ts = timestamp.unwrap_or_else(now);

        {
            let mut state = self.core.write_state();
            if ts > state.timestamp || state.content.is_none() {
                state.set(Content::Text(content.clone()), false, ts);
            } else {
                return;
            }
        }

        self.core
            .plugin_events
            .broadcast(PluginEvent::ClipboardUpdate {
                device_id: device_id.unwrap_or("local").to_string(),
                content,
            });
    }
}

fn warn_not_sent(device_id: &str, error: &Error) {
    warn!(
        device_id = %device_id,
        error = %error,
        event = "clipboard_send_failed",
        "Failed to send the clipboard"
    );
}

async fn write_with(
    backend: Option<Arc<dyn ClipboardBackend>>,
    write: impl FnOnce(&dyn ClipboardBackend) -> Result<()> + Send + 'static,
) -> bool {
    let Some(backend) = backend else {
        debug!(
            event = "clipboard_no_backend",
            "No session clipboard backend; content stored but not written to desktop"
        );
        return false;
    };
    let backend_name = backend.name().to_string();
    match tokio::task::spawn_blocking(move || write(&*backend)).await {
        Ok(Ok(())) => return true,
        Ok(Err(e)) => {
            warn!(
                error = %e,
                backend = backend_name,
                event = "clipboard_write_failed",
                "Failed to write received content to the session clipboard"
            );
        }
        Err(e) => {
            warn!(
                error = %e,
                backend = backend_name,
                event = "clipboard_write_join_failed",
                "Clipboard backend write task failed to complete"
            );
        }
    }
    false
}

#[async_trait::async_trait]
impl Plugin for ClipboardPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.clipboard".to_string(),
            "kdeconnect.clipboard.connect".to_string(),
            files::PACKET_TYPE.to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // We genuinely send both: kdeconnect.clipboard on local change
        // (watcher fan-out) and kdeconnect.clipboard.connect from
        // on_connected. Matches upstream declarations (kdeconnect-kde
        // kdeconnect_clipboard.json X-KdeConnect-OutgoingPacketType;
        // kdeconnect-android ClipboardPlugin.kt:113; gsconnect
        // clipboard.js:19-22).
        vec![
            "kdeconnect.clipboard".to_string(),
            "kdeconnect.clipboard.connect".to_string(),
            files::PACKET_TYPE.to_string(),
        ]
    }

    /// What it sent stays for [`Self::take_from`]: a phone comes and goes.
    async fn on_disconnected(&self, device_id: &str) {
        self.core.expect_nothing(device_id);
    }

    fn is_backend_available(&self) -> bool {
        self.backend.read().map(|b| b.is_some()).unwrap_or(false)
    }

    fn tools(&self) -> Vec<Tool> {
        // No parameters: clipboard content is a daemon-wide singleton, not
        // a per-device property. `available` is overwritten by the API
        // layer based on `is_backend_available` (mpris / sftp / systemvolume
        // use the same shape) so the catalogue reflects the live state.
        vec![Tool {
            name: "get_clipboard".to_string(),
            description: "Get clipboard content from any connected device".to_string(),
            capability: "kdeconnect.clipboard".to_string(),
            endpoint: "/api/v1/clipboard".to_string(),
            method: "GET".to_string(),
            parameters: vec![],
            available: true,
        }]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        // clipboard.connect is sent on connect with the last-known content and
        // its update timestamp (kdeconnect-kde clipboardplugin.cpp:39-42,
        // 141-152; kdeconnect-android ClipboardPlugin.kt:101-105). Like
        // GSConnect (clipboard.js:78-79) we skip when nothing has been
        // observed yet rather than pushing a fabricated body.
        let state = self.core.read_state();
        if !self.device_settings.get(device_id).sends_copy(state.secret) {
            return vec![];
        }
        match (&state.content, state.timestamp) {
            // Only text: the packet has no place for a file.
            (Some(Content::Text(content)), ts) if !content.is_empty() && ts > 0 => {
                vec![Packet::new(
                    "kdeconnect.clipboard.connect".to_string(),
                    // Wire shape: {"content", "timestamp"} — kdeconnect-android
                    // ClipboardPlugin.kt:93-97 and :162-177.
                    serde_json::json!({ "content": content, "timestamp": ts }),
                )]
            }
            _ => vec![],
        }
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        match packet.packet_type.as_str() {
            "kdeconnect.clipboard" => {
                // The content is written to the clipboard: an unusable one
                // refuses the packet (plugins::peer_value).
                let content = super::peer_value::action(
                    device_id,
                    &packet.body,
                    "content",
                    serde_json::Value::as_str,
                )?;
                let Some(content) = content else {
                    debug!(
                        device_id = %device_id,
                        event = "clipboard_no_content",
                        "kdeconnect.clipboard without content key — ignored"
                    );
                    return Ok(None);
                };

                info!(
                    device_id = %device_id,
                    len = content.len(),
                    event = "clipboard_received",
                    "Received clipboard content"
                );

                if self.let_in(device_id, content) {
                    self.receive_shared_text(device_id, content).await;
                }
            }
            "kdeconnect.clipboard.connect" => {
                // The timestamp gates acceptance; content is optional —
                // Android leaves the clipboard untouched when the key is
                // absent (ClipboardPlugin.kt:53).
                // Both gate a write to the clipboard: an unusable one refuses
                // the packet (plugins::peer_value).
                let timestamp = super::peer_value::action(
                    device_id,
                    &packet.body,
                    "timestamp",
                    // Milliseconds since the epoch: a negative one is unusable.
                    |v| v.as_i64().filter(|t| *t >= 0),
                )?
                .unwrap_or(0);
                let content = super::peer_value::action(
                    device_id,
                    &packet.body,
                    "content",
                    serde_json::Value::as_str,
                )?;
                let Some(content) = content else {
                    debug!(
                        device_id = %device_id,
                        event = "clipboard_connect_no_content",
                        "clipboard.connect without content key — nothing to apply"
                    );
                    return Ok(None);
                };

                info!(
                    device_id = %device_id,
                    len = content.len(),
                    timestamp = timestamp,
                    event = "clipboard_connect",
                    "Received clipboard connect packet"
                );

                if self.let_in(device_id, content) {
                    let content = content.to_string();
                    let core = &self.core;
                    if let Some(turn) =
                        core.apply_remote_connect(device_id, content.clone(), timestamp)
                    {
                        self.write_to_session(&content, turn).await;
                    }
                }
            }
            files::PACKET_TYPE => {
                // Both decide what is dialled and written: an unusable one
                // refuses the packet (plugins::peer_value).
                let filename =
                    super::peer_value::action(device_id, &packet.body, "filename", |v| {
                        super::SharePlugin::sanitize_filename(v.as_str()?)
                    })?;
                let info = packet.payload_transfer_info.map(serde_json::from_value);
                let info = info.transpose().map_err(|_| {
                    let what = "not the expected type or range";
                    super::peer_value::refuse(device_id, "payloadTransferInfo", what)
                })?;
                if let (Some(filename), Some(info)) = (filename, info) {
                    let size = packet.payload_size;
                    let offer = Offer {
                        filename,
                        info,
                        size,
                    };
                    self.receive_file(device_id, offer).await;
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::mpsc::UnboundedSender;

    // -----------------------------------------------------------------
    // Mock session-clipboard backend: records writes, hands the watcher's
    // channel to the test so it can inject "local" clipboard changes.
    // -----------------------------------------------------------------
    pub(super) struct MockClipboard {
        copied: Mutex<Option<Copied>>,
        writes: Mutex<Vec<String>>,
        watcher_tx: Mutex<Option<UnboundedSender<Copied>>>,
        fail_spawns: Mutex<usize>,
    }

    pub(super) fn plain(text: &str) -> Copied {
        Copied {
            content: Content::Text(text.to_string()),
            secret: false,
        }
    }

    impl MockClipboard {
        pub(super) fn new() -> Arc<Self> {
            Arc::new(Self {
                copied: Mutex::new(None),
                writes: Mutex::new(Vec::new()),
                watcher_tx: Mutex::new(None),
                fail_spawns: Mutex::new(0),
            })
        }

        pub(super) fn writes(&self) -> Vec<String> {
            self.writes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        pub(super) fn inject_change(&self, content: &str) {
            self.inject(plain(content));
        }

        /// Nothing is there any more, which the watcher does not tell.
        pub(super) fn clear(&self) {
            *self.copied.lock().unwrap() = None;
        }

        pub(super) fn inject(&self, copied: Copied) {
            *self.copied.lock().unwrap() = Some(copied.clone());
            self.watcher_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .expect("watcher not started")
                .send(copied)
                .expect("watcher channel closed");
        }

        fn fail_next_spawns(&self, n: usize) {
            *self.fail_spawns.lock().unwrap_or_else(|e| e.into_inner()) = n;
        }

        fn watcher_running(&self) -> bool {
            self.watcher_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        }
    }

    #[async_trait::async_trait]
    impl ClipboardBackend for MockClipboard {
        fn name(&self) -> &str {
            "mock"
        }

        fn set(&self, content: &str) -> Result<()> {
            *self.copied.lock().unwrap() = Some(plain(content));
            self.writes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(content.to_string());
            Ok(())
        }

        fn set_file(&self, path: &std::path::Path) -> Result<()> {
            self.set(&crate::utils::file_url::of(path))
        }

        async fn read(&self) -> Result<Option<Copied>> {
            Ok(self.copied.lock().unwrap().clone())
        }

        fn spawn_watcher(&self, tx: UnboundedSender<Copied>) -> Result<()> {
            {
                let mut fails = self.fail_spawns.lock().unwrap_or_else(|e| e.into_inner());
                if *fails > 0 {
                    *fails -= 1;
                    return Err(Error::io("mock spawn failure".to_string(), None));
                }
            }
            *self.watcher_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            Ok(())
        }
    }

    fn make_plugin() -> (ClipboardPlugin, Arc<PluginEventBroadcaster>) {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "test"));
        (ClipboardPlugin::new(broadcaster.clone()), broadcaster)
    }

    fn make_plugin_with_mock() -> (ClipboardPlugin, Arc<MockClipboard>) {
        let (plugin, _) = make_plugin();
        let mock = MockClipboard::new();
        plugin.set_backend(mock.clone());
        (plugin, mock)
    }

    fn clipboard_packet(content: &str) -> Packet {
        Packet::new(
            "kdeconnect.clipboard".to_string(),
            serde_json::json!({ "content": content }),
        )
    }

    #[tokio::test]
    async fn test_clipboard_plugin() {
        let (plugin, _) = make_plugin();
        assert_eq!(plugin.name(), "clipboard");
    }

    #[tokio::test]
    async fn test_initially_empty() {
        let (plugin, _) = make_plugin();
        assert!(plugin.get_content().is_none());
    }

    // -----------------------------------------------------------------
    // Wire shapes (upstream-verified)
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_local_change_packet_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/clipboard/local_change.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read clipboard fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let packet = text_packet("copied text");
        // kdeconnect.clipboard body is exactly {"content": ...} — no
        // timestamp, no extra keys (kdeconnect-android ClipboardPlugin.kt:77-81,
        // :151-160; kdeconnect-kde clipboardplugin.cpp:131-138).
        assert_eq!(packet.packet_type, "kdeconnect.clipboard");
        assert_eq!(packet.body, upstream_body);
    }

    #[tokio::test]
    async fn test_on_connected_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/clipboard/connect.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read clipboard connect fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = make_plugin();
        // Use the fixture's literal content so the produced body matches
        // the upstream-derived shape field-for-field.
        plugin
            .core
            .apply_local_change(&plain(upstream_body["content"].as_str().unwrap()));

        let packets = plugin.on_connected("dev-1");
        assert_eq!(packets.len(), 1);
        // clipboard.connect body is {"content", "timestamp"} — kdeconnect-android
        // ClipboardPlugin.kt:93-97, :162-177; kdeconnect-kde
        // clipboardplugin.cpp:148-151.
        assert_eq!(packets[0].packet_type, "kdeconnect.clipboard.connect");
        // Compare key set + content; timestamp is a current ms (variable).
        assert_eq!(packets[0].body["content"], upstream_body["content"]);
        assert!(packets[0].body["timestamp"].as_i64().unwrap() > 0);
        assert_eq!(packets[0].body.as_object().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn test_on_connected_empty_state_sends_nothing() {
        // GSConnect skips the connect packet until something has been observed
        // (gsconnect src/service/plugins/clipboard.js:78-79).
        let (plugin, _) = make_plugin();
        assert!(plugin.on_connected("dev-1").is_empty());
    }

    #[tokio::test]
    async fn test_capabilities_honest_both_directions() {
        // Every packet type both ways, as kdeconnect-kde
        // (kdeconnect_clipboard.json).
        let (plugin, _) = make_plugin();
        let incoming = plugin.incoming_capabilities();
        let outgoing = plugin.outgoing_capabilities();
        for caps in [&incoming, &outgoing] {
            assert!(caps.contains(&"kdeconnect.clipboard".to_string()));
            assert!(caps.contains(&"kdeconnect.clipboard.connect".to_string()));
            assert!(caps.contains(&"kdeconnect.clipboard.file".to_string()));
        }
    }

    // -----------------------------------------------------------------
    // Phone -> desktop
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_handle_clipboard_writes_session_clipboard() {
        let (plugin, mock) = make_plugin_with_mock();
        plugin
            .handle_packet("phone", clipboard_packet("hello world"))
            .await
            .expect("Value expected to be present");

        assert_eq!(plugin.get_content().as_deref(), Some("hello world"));
        assert_eq!(mock.writes(), vec!["hello world".to_string()]);
    }

    #[tokio::test]
    async fn test_handle_clipboard_connect_newer_timestamp_written() {
        let (plugin, mock) = make_plugin_with_mock();
        let packet = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "content": "synced text", "timestamp": 1_700_000_000_000i64 }),
        );
        plugin
            .handle_packet("phone", packet)
            .await
            .expect("Value expected to be present");

        assert_eq!(plugin.get_content().as_deref(), Some("synced text"));
        assert_eq!(mock.writes(), vec!["synced text".to_string()]);
    }

    /// A phone that sends a far-future timestamp must not freeze the
    /// daemon's clipboard: every later write (the REST API's write path)
    /// is gated on "newer than the stored timestamp", so a stored
    /// `i64::MAX` makes every subsequent update a no-op.
    #[tokio::test]
    async fn test_connect_with_future_timestamp_does_not_freeze_local_writes() {
        let (plugin, _mock) = make_plugin_with_mock();

        let future = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "content": "from phone", "timestamp": i64::MAX }),
        );
        plugin
            .handle_packet("phone", future)
            .await
            .expect("Value expected to be present");
        assert_eq!(plugin.get_content().as_deref(), Some("from phone"));

        // The clamp stored "now", and `update_content` only accepts a
        // strictly newer timestamp: wait for the clock to tick past it
        // so the write below is a genuine later write. The wait is
        // bounded, so a regression that stores an unreachable timestamp
        // fails the assertion below instead of hanging the suite.
        let clamped = plugin.core.read_state().timestamp;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while jiff::Timestamp::now().as_millisecond() <= clamped
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }

        // The later local write must still land.
        plugin.update_content(None, "local".to_string(), None);
        assert_eq!(plugin.get_content().as_deref(), Some("local"));
    }

    /// The clamp must leave an honest past timestamp alone: it is stored
    /// verbatim so the "older than ours" gate keeps working.
    #[tokio::test]
    async fn test_connect_with_past_timestamp_is_stored_unchanged() {
        let (plugin, _mock) = make_plugin_with_mock();

        let honest = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "content": "past", "timestamp": 1_700_000_000_000i64 }),
        );
        plugin
            .handle_packet("phone", honest)
            .await
            .expect("Value expected to be present");

        assert_eq!(plugin.core.read_state().timestamp, 1_700_000_000_000i64);
    }

    #[tokio::test]
    async fn test_handle_clipboard_connect_stale_timestamp_ignored() {
        // Timestamp gate: 0 (unknown) or older than ours is ignored —
        // kdeconnect-android ClipboardPlugin.kt:48-52; kdeconnect-kde
        // clipboardplugin.cpp:188-194.
        let (plugin, mock) = make_plugin_with_mock();

        let fresh = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "content": "fresh", "timestamp": 2000i64 }),
        );
        plugin.handle_packet("phone", fresh).await.unwrap();
        assert_eq!(plugin.get_content().as_deref(), Some("fresh"));

        let stale = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "content": "stale", "timestamp": 1000i64 }),
        );
        plugin.handle_packet("phone", stale).await.unwrap();
        assert_eq!(plugin.get_content().as_deref(), Some("fresh"));

        let unknown = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "content": "unknown-ts", "timestamp": 0i64 }),
        );
        plugin.handle_packet("phone", unknown).await.unwrap();
        assert_eq!(plugin.get_content().as_deref(), Some("fresh"));

        // Only the accepted packet reached the session clipboard.
        assert_eq!(mock.writes(), vec!["fresh".to_string()]);
    }

    #[tokio::test]
    async fn test_handle_clipboard_connect_without_content_ignored() {
        // Android leaves the clipboard untouched when "content" is absent
        // (ClipboardPlugin.kt:53) — this is also the pull-trigger form our own
        // REST API sends ({timestamp: 1}).
        let (plugin, mock) = make_plugin_with_mock();
        let packet = Packet::new(
            "kdeconnect.clipboard.connect".to_string(),
            serde_json::json!({ "timestamp": 1i64 }),
        );
        let result = plugin.handle_packet("phone", packet).await;
        assert!(result.is_ok());
        assert!(plugin.get_content().is_none());
        assert!(mock.writes().is_empty());
    }

    #[tokio::test]
    async fn test_degraded_backend_stores_without_writing() {
        // No backend: content is still stored + evented, nothing crashes
        // (mousepad.rs degradation pattern).
        let (plugin, broadcaster) = make_plugin();
        let mut rx = broadcaster.subscribe();
        plugin
            .handle_packet("phone", clipboard_packet("stored only"))
            .await
            .expect("Value expected to be present");
        assert_eq!(plugin.get_content().as_deref(), Some("stored only"));

        let event = rx.try_recv().expect("event expected");
        match event {
            PluginEvent::ClipboardUpdate { device_id, content } => {
                assert_eq!(device_id, "phone");
                assert_eq!(content, "stored only");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // Desktop -> phone decision logic (echo suppression)
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_own_write_echo_suppressed() {
        // Phone packet -> we write the session clipboard -> the watcher fires
        // with identical content -> must NOT produce a packet back.
        // Suppression is by content equality, state primed before the write:
        // kdeconnect-kde clipboardlistener.cpp:112-118 -> :103; GSConnect
        // clipboard.js:163-168 -> :144.
        let (plugin, _mock) = make_plugin_with_mock();
        plugin
            .handle_packet("phone", clipboard_packet("phone text"))
            .await
            .unwrap();

        assert!(
            !plugin.core.apply_local_change(&plain("phone text")),
            "our own write echoed by the watcher must not be re-sent"
        );
    }

    #[tokio::test]
    async fn test_duplicate_local_change_suppressed() {
        let (plugin, _) = make_plugin();
        assert!(plugin.core.apply_local_change(&plain("a")));
        assert!(!plugin.core.apply_local_change(&plain("a")));
        assert!(plugin.core.apply_local_change(&plain("b")));
    }

    #[tokio::test]
    async fn test_empty_local_change_suppressed() {
        // GSConnect never propagates empty/non-text selections
        // (clipboard.js:149-156); kdeconnect-kde ignores empty changes
        // (clipboardlistener.cpp:103).
        let (plugin, _) = make_plugin();
        assert!(!plugin.core.apply_local_change(&plain("")));
    }

    #[tokio::test]
    async fn test_new_local_content_after_remote_is_sent() {
        let (plugin, _mock) = make_plugin_with_mock();
        plugin
            .handle_packet("phone", clipboard_packet("from phone"))
            .await
            .unwrap();

        assert!(plugin
            .core
            .apply_local_change(&plain("user copied something else")));
    }

    #[tokio::test]
    async fn test_local_change_broadcasts_event() {
        let (plugin, broadcaster) = make_plugin();
        let mut rx = broadcaster.subscribe();
        plugin.core.apply_local_change(&plain("local copy"));
        let event = rx.try_recv().expect("event expected");
        match event {
            PluginEvent::ClipboardUpdate { device_id, content } => {
                assert_eq!(device_id, "local");
                assert_eq!(content, "local copy");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // Legacy API-facing semantics (REST handler pushes packets itself)
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_update_content_ignores_older_timestamp() {
        let (plugin, _) = make_plugin();
        plugin.update_content(None, "new content".to_string(), Some(2000));
        assert_eq!(plugin.get_content().as_deref(), Some("new content"));

        plugin.update_content(None, "old content".to_string(), Some(1000));
        assert_eq!(plugin.get_content().as_deref(), Some("new content"));

        plugin.update_content(None, "newer content".to_string(), Some(3000));
        assert_eq!(plugin.get_content().as_deref(), Some("newer content"));
    }

    // -----------------------------------------------------------------
    // End-to-end over a live in-process link: watcher fan-out + echo
    // suppression through the real connection-manager send path.
    // -----------------------------------------------------------------

    const LINK_OUR_ID: &str = "clip-client-aaaaaaaaaaaaaaaaaa";
    const LINK_PEER_ID: &str = "clip-peer-aaaaaaaaaaaaaaaaaaaa";

    async fn cm_with_live_link() -> (
        Arc<crate::protocol::ConnectionManager>,
        Arc<crate::protocol::ConnectionManager>,
        tokio::task::JoinHandle<()>,
        tempfile::TempDir,
    ) {
        use crate::protocol::{CertificateManager, ConnectionManager};

        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let certs = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
        certs.init().expect("Value expected to be present");
        let server_cm =
            Arc::new(ConnectionManager::new(certs.clone()).expect("Value expected to be present"));
        server_cm.set_device_identity(LINK_OUR_ID, "Us");
        let client_cm =
            Arc::new(ConnectionManager::new(certs).expect("Value expected to be present"));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");

        let server = server_cm.clone();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            server
                .accept_test(LINK_PEER_ID.to_string(), stream)
                .await
                .expect("Value expected to be present");
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });

        client_cm
            .connect(&LINK_PEER_ID.to_string(), addr)
            .await
            .expect("Value expected to be present");
        (client_cm, server_cm, handle, temp)
    }

    #[tokio::test]
    async fn test_watcher_change_fans_out_over_live_link() {
        let (client_cm, server_cm, server, _t) = cm_with_live_link().await;
        let (plugin, _) = make_plugin();
        let plugin = plugin.with_connection_manager(client_cm);
        let mock = MockClipboard::new();
        plugin.set_backend(mock.clone());

        mock.inject_change("live clipboard text");

        let received = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            server_cm.recv_packet(&LINK_PEER_ID.to_string()),
        )
        .await
        .expect("packet expected within timeout")
        .expect("Value expected to be present");

        assert_eq!(received.packet_type, "kdeconnect.clipboard");
        assert_eq!(
            received.body,
            serde_json::json!({ "content": "live clipboard text" })
        );

        server.abort();
    }

    /// A phone the plugin is turned off for is no target. The change
    /// reaches the phone it is on for; the other is not attempted, so a
    /// switch the user set is not logged as a failed send.
    #[tokio::test]
    async fn test_watcher_change_reaches_only_the_devices_the_plugin_is_on_for() {
        use crate::config::settings::PluginsConfig;
        use crate::plugins::PluginSwitches;
        use crate::utils::log_capture::{capture_logs_async, has_event};
        use crate::utils::test_support::link_from;
        const ON_PEER_ID: &str = "clip-on-peer-aaaaaaaaaaaaaaaaaaa";
        let (client_cm, off_phone, server, _t) = cm_with_live_link().await;
        let (on_phone, on_server) = link_from(&client_cm, LINK_OUR_ID, ON_PEER_ID).await;
        // The daemon's index: this plugin is the one that sends the type.
        let switches = Arc::new(PluginSwitches::new(&PluginsConfig::default(), None));
        switches.register_outgoing(
            PLUGIN_NAME,
            &[
                "kdeconnect.clipboard".to_string(),
                "kdeconnect.clipboard.connect".to_string(),
            ],
        );
        switches
            .set(LINK_PEER_ID, PLUGIN_NAME, false)
            .await
            .expect("Value expected to be present");
        client_cm.set_plugin_switches(switches);
        let (plugin, _) = make_plugin();
        let plugin = plugin.with_connection_manager(client_cm);
        let mock = MockClipboard::new();
        plugin.set_backend(mock.clone());

        let lines = capture_logs_async(|| async {
            mock.inject_change("live clipboard text");
            let received = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                on_phone.recv_packet(&ON_PEER_ID.to_string()),
            )
            .await
            .expect("packet expected within timeout")
            .expect("Value expected to be present");
            assert_eq!(
                received.body,
                serde_json::json!({ "content": "live clipboard text" })
            );
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(300),
                    off_phone.recv_packet(&LINK_PEER_ID.to_string()),
                )
                .await
                .is_err(),
                "the phone the plugin is off for gets nothing"
            );
        })
        .await;

        assert!(
            !has_event(&lines, "clipboard_send_failed"),
            "a switch the user set is not a failed send: {lines:?}"
        );
        server.abort();
        on_server.abort();
    }

    /// A device whose settings hold passwords back gets the copies before
    /// and after one, not the password; with sending off it gets nothing.
    #[tokio::test]
    async fn test_a_devices_settings_hold_copies_back() {
        let (client_cm, server_cm, server, _t) = cm_with_live_link().await;
        let settings = Arc::new(crate::plugins::DeviceSettingsStore::default());
        settings
            .change(LINK_PEER_ID, |s| s.clipboard_send_passwords = false)
            .await
            .expect("set");
        let (plugin, _) = make_plugin();
        let plugin = plugin
            .with_device_settings(settings.clone())
            .with_connection_manager(client_cm);
        let mock = MockClipboard::new();
        plugin.set_backend(mock.clone());
        let next = || async {
            let id = LINK_PEER_ID.to_string();
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                server_cm.recv_packet(&id),
            )
            .await
            .expect("packet expected within timeout")
            .expect("packet")
            .body["content"]
                .clone()
        };

        mock.inject_change("before");
        assert_eq!(next().await, "before");
        mock.inject(Copied {
            content: Content::Text("hunter2".to_string()),
            secret: true,
        });
        // Copied again without the mark it is an ordinary text.
        mock.inject_change("after");
        assert_eq!(next().await, "after");
        // A code from another device, seen here after an older copy.
        assert!(plugin.receive_code("other", "123456").await);
        for text in ["older", "123456", "newer"] {
            mock.inject_change(text);
        }
        assert_eq!(next().await, "older");
        assert_eq!(next().await, "newer");

        settings
            .change(LINK_PEER_ID, |s| s.clipboard_send = false)
            .await
            .expect("set");
        mock.inject_change("kept here");
        let silence = std::time::Duration::from_millis(300);
        let id = LINK_PEER_ID.to_string();
        assert!(tokio::time::timeout(silence, server_cm.recv_packet(&id))
            .await
            .is_err());
        server.abort();
    }

    /// The clipboard a device is sent as it connects follows its settings.
    #[tokio::test]
    async fn test_a_password_is_not_sent_on_connect_either() {
        let (plugin, _) = make_plugin();
        let settings = Arc::new(crate::plugins::DeviceSettingsStore::default());
        settings
            .change("phone", |s| s.clipboard_send_passwords = false)
            .await
            .expect("set");
        let plugin = plugin.with_device_settings(settings);
        plugin.core.apply_local_change(&Copied {
            content: Content::Text("hunter2".to_string()),
            secret: true,
        });
        assert!(plugin.on_connected("phone").is_empty());
        assert_eq!(plugin.on_connected("other").len(), 1);
        // What another device sends is not secret any more.
        plugin
            .handle_packet("other", clipboard_packet("hello"))
            .await
            .expect("packet");
        assert_eq!(plugin.on_connected("phone").len(), 1);
    }

    /// A one-time code is held back like a password, also once the watcher
    /// has seen it without a mark.
    #[tokio::test]
    async fn test_a_one_time_code_goes_only_where_passwords_do() {
        let (plugin, _) = make_plugin();
        let settings = Arc::new(crate::plugins::DeviceSettingsStore::default());
        settings
            .change("phone", |s| s.clipboard_send_passwords = false)
            .await
            .expect("set");
        let plugin = plugin.with_device_settings(settings);
        let mock = MockClipboard::new();
        plugin.set_backend(mock.clone());
        let seen = |text: &str| {
            let copied = plugin.core.knowing_codes(plain(text));
            plugin.core.apply_local_change(&copied)
        };
        assert!(plugin.receive_code("other", "123456").await);
        for _ in 0..2 {
            assert!(plugin.on_connected("phone").is_empty());
            assert_eq!(plugin.on_connected("other").len(), 1);
            assert!(!seen("123456"), "our own write");
        }
        // What else is copied is ordinary. The code stays one, also when the
        // watcher tells of it after something older.
        assert!(seen("hello"));
        assert_eq!(plugin.on_connected("phone").len(), 1);
        assert!(seen("123456"));
        assert!(plugin.on_connected("phone").is_empty());
        assert_eq!(plugin.on_connected("other").len(), 1);
        assert!(plugin.receive_code("other", "123456").await);
        plugin
            .handle_packet("other", clipboard_packet("hello"))
            .await
            .expect("packet");
        assert!(seen("123456"));
        assert!(plugin.on_connected("phone").is_empty());
        // Told of only once there is another.
        assert!(plugin.receive_code("other", "654321").await);
        assert!(seen("123456"));
        assert!(plugin.on_connected("phone").is_empty());
    }

    #[tokio::test]
    async fn test_the_daemons_plugin_has_the_device_settings() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let settings = crate::config::settings::AppSettings::new_with_data_dir(temp.path().into());
        let state = crate::app::AppState::new_without_input(settings).expect("state");
        assert!(Arc::ptr_eq(
            &state.plugins.clipboard.device_settings,
            &state.device_settings
        ));
    }

    #[tokio::test]
    async fn test_own_write_not_echoed_over_live_link() {
        let (client_cm, server_cm, server, _t) = cm_with_live_link().await;
        let (plugin, _) = make_plugin();
        let plugin = plugin.with_connection_manager(client_cm);
        let mock = MockClipboard::new();
        plugin.set_backend(mock.clone());

        // Phone pushes content; the plugin "writes" it (mock) and the watcher
        // then reports the same text — the echo of our own write.
        plugin
            .handle_packet("phone", clipboard_packet("echo me not"))
            .await
            .unwrap();
        mock.inject_change("echo me not");

        // Give the fan-out task a beat to (not) fire, then assert the link
        // stays silent.
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            server_cm.recv_packet(&LINK_PEER_ID.to_string()),
        )
        .await;
        assert!(
            result.is_err(),
            "own clipboard write must not be echoed back to the phone"
        );

        server.abort();
    }

    #[tokio::test]
    async fn test_watcher_retry_after_spawn_failure() {
        // A failed spawn_watcher must NOT latch watcher_started: a later
        // retry (e.g. the session backend becomes available after startup)
        // has to be able to start the fan-out. Regression test for the flag
        // being stored before spawn_watcher ran.
        let (client_cm, server_cm, server, _t) = cm_with_live_link().await;
        let (plugin, _) = make_plugin();
        let plugin = plugin.with_connection_manager(client_cm);
        let mock = MockClipboard::new();
        mock.fail_next_spawns(1);
        plugin.set_backend(mock.clone());
        assert!(
            !mock.watcher_running(),
            "failed spawn must not leave a watcher behind"
        );

        plugin.set_backend(mock.clone());
        assert!(
            mock.watcher_running(),
            "retry after a spawn failure must start the watcher"
        );

        mock.inject_change("after retry");
        let received = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            server_cm.recv_packet(&LINK_PEER_ID.to_string()),
        )
        .await
        .expect("packet expected within timeout")
        .expect("Value expected to be present");
        assert_eq!(received.packet_type, "kdeconnect.clipboard");
        assert_eq!(
            received.body,
            serde_json::json!({ "content": "after retry" })
        );

        server.abort();
    }
}
