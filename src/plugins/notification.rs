//! Notification plugin
//!
//! Single Responsibility: Handle kdeconnect.notification packets, show desktop
//! notifications, and broadcast notification events.

mod answer;
mod desktop_close;
mod icons;
mod left_behind;
mod popup;
mod shown_memory;
mod shown_store;

pub(crate) use shown_store::shown_memory_path_from_env;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::RwLock;

use tracing::{debug, info, warn};

use crate::config::alerts::Occasion;
use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::types::Packet;
use crate::services::web_page::WebPage;
use crate::utils::errors::Result;

use super::plugin::Plugin;
use super::tool::Tool;

use icons::IconCache;

pub use desktop_close::dismiss_request_packet;
use shown_memory::DesktopAction;
#[cfg(test)]
use shown_memory::ShadowEntry;
use shown_memory::ShownMemory;

/// The name `Plugin::name` returns — what the per-device switch is keyed
/// by, and the plugin this one's sends name.
pub const PLUGIN_NAME: &str = "notification";

const MAX_NOTIFICATION_HISTORY: usize = 100;
const MAX_ICONS_PER_DEVICE: usize = 64;
const MAX_NOTIFICATION_ICON_BYTES: u64 = 512 * 1024;
const ICON_DIR_NAME: &str = "notification-icons";

/// Escape peer-controlled text for the freedesktop notification server, whose
/// body is a limited HTML subset: unescaped title/text would let a paired
/// device inject markup and links into the local notification UI (phishing).
/// GSConnect escapes the same way; kdeconnect-kde renders plain text.
pub(crate) fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationBody {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub app_name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default)]
    pub is_cancel: Option<bool>,
    #[serde(default)]
    pub silent: Option<bool>,
    /// Whether the user can dismiss it on the phone.
    #[serde(default)]
    pub is_clearable: Option<bool>,
    #[serde(default)]
    pub actions: Option<Vec<String>>,
    #[serde(default)]
    pub conversation: Option<serde_json::Value>,
    #[serde(default)]
    pub group_name: Option<String>,
    /// Android's reply handle for a repliable notification. Serialised as
    /// `requestReplyId` (camelCase), matching `NotificationsPlugin.kt:261`
    /// (`np["requestReplyId"] = rn.id`) and the field it reads back on
    /// `kdeconnect.notification.reply` at :534-535. This is a generated handle
    /// keyed into the phone's `pendingIntents` map, NOT the notification id.
    #[serde(default)]
    pub request_reply_id: Option<String>,
    /// MD5 of the PNG icon payload. Android sends this on every notification,
    /// even when it omits a duplicate payload (NotificationsPlugin.kt:232-241).
    #[serde(default)]
    pub payload_hash: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationEntry {
    pub device_id: String,
    pub id: String,
    pub app_name: String,
    pub title: String,
    pub text: String,
    /// All of it in one line, as older phones showed it.
    pub ticker: Option<String>,
    pub is_cancel: bool,
    pub silent: bool,
    /// Whether it can be dismissed. One that stays, like that of a running
    /// timer, cannot.
    pub is_clearable: bool,
    pub actions: Option<Vec<String>>,
    pub conversation: Option<serde_json::Value>,
    pub group_name: Option<String>,
    pub reply_id: Option<String>,
    /// Android's MD5 content key for the PNG icon, if one was announced.
    pub icon_hash: Option<String>,
    /// Authenticated API path serving the cached PNG, once available.
    pub icon_url: Option<String>,
    pub received_at: jiff::Timestamp,
}

pub struct NotificationPlugin {
    plugin_events: Arc<PluginEventBroadcaster>,
    show_desktop: bool,
    history: Arc<RwLock<VecDeque<NotificationEntry>>>,
    /// What we already showed the user, so a re-send of the same
    /// notification does not pop up again. Owns the live dedupe map
    /// (keyed by device, NOT by link — a re-sync after a link replace, the
    /// test phone's 60s redial cadence, or any reconnect re-sends the
    /// phone's full notification list, and without this each re-send
    /// posted a brand-new desktop popup: live ~25 notifications ×12
    /// re-syncs in 5 minutes, 2026-08-03) and the disconnect-surviving
    /// shadow. See `shown_memory`.
    shown: Arc<ShownMemory>,
    /// The cached notification icons of every device (see `icons`).
    icons: IconCache,
    connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    /// Rate limiter for the "desktop notification failed" log line.
    desktop_failures: DesktopFailureLog,
    /// Whether the desktop dismissal watch was started (see
    /// `desktop_close`); it starts at most once.
    desktop_watch_started: AtomicBool,
    /// The connection of that watch. The popups are shown through it: a
    /// server may tell only the one who showed a popup what became of it.
    bus: Bus,
    /// See `left_behind`.
    listing: left_behind::Listing,
    list_takes: std::time::Duration,
    /// The popups whose buttons were pressed just now, and when.
    pressed: std::sync::Mutex<HashMap<u32, std::time::Instant>>,
    /// The web page, unless it is turned off.
    page: Option<Arc<WebPage>>,
    opener: Arc<dyn super::share::UrlOpener>,
    clipboard: Option<Arc<super::ClipboardPlugin>>,
    popups: Arc<super::DesktopPopups>,
}

/// Hash of the user-visible content of a notification.
///
/// FNV-1a 64 over the bytes of the app name, a `0xFF` byte, the title, a
/// `0xFF` byte and the text. `0xFF` never occurs in UTF-8, so the
/// separator is unambiguous: "ab" with an empty title and "a" with the
/// title "b" hash differently.
///
/// The value is saved to disk, and `DefaultHasher` may change between
/// Rust releases, so this program defines the hash itself: a saved file
/// must still mean the same thing after a toolchain upgrade.
fn content_signature(app_name: &str, title: &str, text: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    const SEPARATOR: u8 = 0xFF;

    let mut hash = OFFSET_BASIS;
    let bytes = app_name
        .bytes()
        .chain(std::iter::once(SEPARATOR))
        .chain(title.bytes())
        .chain(std::iter::once(SEPARATOR))
        .chain(text.bytes());
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Whether an incoming notification should be shown on the desktop.
///
/// Issue #91: this used to also require `DISPLAY` or `WAYLAND_DISPLAY`
/// to be set. That gate silenced every desktop notification on a host
/// whose environment did not carry the display variables — a systemd
/// user unit, a Wayland session whose env was not inherited, a
/// container with a session bus but no display. The post goes to the
/// SESSION BUS, not to the display env, so the gate told the truth
/// about nothing: `show_desktop` alone decides, and a suppressed
/// re-send stays suppressed.
///
/// A silent one, like those the phone had already when it connected, only
/// brings a popup that is there up to date (kdeconnect-kde
/// notification.cpp:56-70).
fn should_show(show_desktop: bool, action: DesktopAction, silent: bool) -> bool {
    let wanted = match action {
        DesktopAction::Suppress => false,
        DesktopAction::Post => !silent,
        DesktopAction::Replace(_) => true,
    };
    show_desktop && wanted
}

/// Rate-limits the "desktop notification failed" log line.
///
/// A notification server that is gone must not fill the journal with
/// one WARN per incoming notification. The first failure warns (the
/// operator needs to know the desktop path is broken); the following
/// ones are debug until a post succeeds again, which re-arms the
/// warning for the next outage.
struct DesktopFailureLog {
    /// True once a failure has been reported at WARN since the last
    /// success.
    warned: AtomicBool,
}

impl DesktopFailureLog {
    /// Record a failure and report the level it must be logged at.
    fn on_failure(&self) -> tracing::Level {
        if self.warned.swap(true, Ordering::SeqCst) {
            tracing::Level::DEBUG
        } else {
            tracing::Level::WARN
        }
    }

    /// Record a success: the next failure is a fresh outage and warns.
    fn on_success(&self) {
        self.warned.store(false, Ordering::SeqCst);
    }
}

/// Tell API subscribers that a notification is gone.
fn tell_gone(events: &PluginEventBroadcaster, device_id: &str, notification_id: &str) {
    events.broadcast(PluginEvent::Notification {
        device_id: device_id.to_string(),
        id: notification_id.to_string(),
        // Same defaults the inbound cancel branch lands on: a cancel names a
        // notification, it does not restate its content.
        app_name: "unknown".to_string(),
        title: String::new(),
        text: String::new(),
        ticker: None,
        is_cancel: true,
        silent: false,
        actions: None,
        conversation: None,
        group_name: None,
        reply_id: None,
        icon_hash: None,
        icon_url: None,
    });
}

/// Drop those of a device's notifications that are `gone`, and tell.
fn drop_from_history(
    history: &RwLock<VecDeque<NotificationEntry>>,
    events: &PluginEventBroadcaster,
    device_id: &str,
    gone: impl Fn(&str) -> bool,
) {
    let mut dropped = Vec::new();
    history
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|entry| {
            let keep = entry.device_id != device_id || !gone(&entry.id);
            if !keep {
                dropped.push(entry.id.clone());
            }
            keep
        });
    for id in dropped {
        tell_gone(events, device_id, &id);
    }
}

/// The connection of the desktop watch, while there is one.
type Bus = Arc<std::sync::Mutex<Option<zbus::Connection>>>;

/// The bus the popups go to, and whether it is watched: some servers
/// tell only the client that posted a popup what was pressed on it.
async fn bus_of(bus: &Bus) -> zbus::Result<(zbus::Connection, bool)> {
    let watched = bus.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match watched {
        Some(bus) => Ok((bus, true)),
        // Never the desktop of whoever runs the tests.
        None if cfg!(any(test, feature = "test-helpers")) => {
            Err(zbus::Error::Failure("no test bus".to_string()))
        }
        // Nobody watches yet, or just now: it is shown all the same.
        None => Ok((zbus::Connection::session().await?, false)),
    }
}

async fn close_popup_on(bus: &Bus, popup_id: u32) {
    let closed = match bus_of(bus).await {
        Ok((bus, _)) => popup::close(&bus, popup_id).await,
        Err(e) => Err(e),
    };
    if let Err(e) = closed {
        debug!(error = %e, popup_id, "Failed to close desktop notification");
    }
}

impl NotificationPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        let shown = Arc::new(ShownMemory::new());
        Self {
            plugin_events,
            show_desktop: true,
            history: Arc::new(RwLock::new(VecDeque::with_capacity(
                MAX_NOTIFICATION_HISTORY,
            ))),
            shown: shown.clone(),
            icons: IconCache::new(
                std::env::temp_dir().join("rust-connect-notification-icons"),
                MAX_ICONS_PER_DEVICE,
            ),
            connection_manager: None,
            desktop_watch_started: AtomicBool::new(false),
            desktop_failures: DesktopFailureLog {
                warned: AtomicBool::new(false),
            },
            bus: Bus::default(),
            listing: left_behind::Listing::default(),
            list_takes: left_behind::LIST_TAKES,
            pressed: std::sync::Mutex::default(),
            page: None,
            opener: Arc::new(super::share::XdgOpenUrlOpener),
            clipboard: None,
            popups: Arc::default(),
        }
    }

    async fn close_popup(&self, popup_id: u32) {
        close_popup_on(&self.bus, popup_id).await;
    }

    /// Creates a notification plugin that records and broadcasts notifications
    /// without forwarding them to the desktop notification server.
    pub fn new_without_desktop(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            show_desktop: false,
            ..Self::new(plugin_events)
        }
    }

    /// The web page, where a notification can be answered.
    pub fn with_page(mut self, page: Option<Arc<WebPage>>) -> Self {
        self.page = page;
        self
    }

    /// Where a one-time code is copied.
    pub fn with_clipboard(mut self, clipboard: Arc<super::ClipboardPlugin>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// What tells the user that an answer was not sent.
    pub fn with_popups(mut self, popups: Arc<super::DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }

    /// Production constructor: cache icons under the configured data directory
    /// and receive their payloads over the same pinned TLS channel as shares.
    /// In a test build (`cfg(test)` or the `test-helpers` feature) it posts
    /// nothing to the desktop, like `new_without_desktop`.
    pub fn with_storage(
        plugin_events: Arc<PluginEventBroadcaster>,
        data_dir: PathBuf,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        let mut plugin = Self::new(plugin_events);
        // A test build (the suite builds the whole daemon through here)
        // must never pop the notifications it feeds in on the desktop of
        // whoever runs it. Same cfg as `shown_memory_path_from_env`, which
        // keeps test builds off the running daemon's file. Every other
        // build shows them. With popups off, `enable_session_backend` starts no
        // dismissal watch either.
        plugin.show_desktop = !cfg!(any(test, feature = "test-helpers"));
        plugin.icons = plugin.icons.with_root(data_dir.join(ICON_DIR_NAME));
        plugin.connection_manager = Some(connection_manager);
        plugin.icons.load_existing();
        plugin
    }

    /// Whether the plugin posts phone notifications to the desktop. For
    /// tests, which must not pop anything on the desktop of whoever runs
    /// them.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn shows_desktop(&self) -> bool {
        self.show_desktop
    }

    /// Give the plugin a file to remember what it showed across restarts,
    /// and load what that file holds.
    ///
    /// Android re-sends its whole notification list on every reconnect;
    /// without this memory a daemon restart pops every notification the
    /// phone is still holding. The memory lives in the daemon's runtime
    /// directory, so it dies with the machine — a reboot pops them once
    /// more, which is what the user expects after a reboot.
    pub fn with_shown_memory(self, path: Option<PathBuf>) -> Self {
        self.shown.set_path(path);
        self.shown.load();
        self
    }

    /// Persist the shown-notification memory. Called at shutdown as the
    /// final flush: each popup, cancel, dismiss and disconnect already
    /// saves, and this one writes down anything since (none of the saves
    /// covers for another).
    ///
    /// The write is synchronous on purpose: the memory file lives in the
    /// runtime directory, a tmpfs, so the write touches no disk and
    /// costs nothing but a syscall or two.
    pub fn save_shown_memory(&self) {
        self.shown.save_logged();
    }

    fn icon_api_url(device_id: &str, hash: &str) -> String {
        format!(
            "/api/v1/devices/{device_id}/notification-icons/{}",
            hash.to_ascii_lowercase()
        )
    }

    /// Resolve a cached icon without trusting URL path components supplied by
    /// the caller. The API handler serves only paths admitted here.
    pub fn icon_path(&self, device_id: &str, hash: &str) -> Option<PathBuf> {
        self.icons.icon_path(device_id, hash)
    }

    async fn receive_icon(
        &self,
        device_id: &str,
        payload_hash: &str,
        packet: &Packet,
    ) -> Option<PathBuf> {
        if !IconCache::valid_device_component(device_id)
            || !IconCache::valid_icon_hash(payload_hash)
        {
            debug!(device_id = %device_id, payload_hash = %payload_hash, "Ignoring invalid notification icon key");
            return None;
        }

        let path = self.icons.icon_path_unchecked(device_id, payload_hash);
        if IconCache::is_regular_icon(&path) {
            self.icons.record(device_id, payload_hash);
            return Some(path);
        }

        // Icon transfers don't support the payloadSize=-1 endless-stream
        // sentinel (android's share plugin, which this mirrors, never uses
        // it either) — a stream declines exactly like a missing
        // payloadSize (parity-checklist.md gap 7; out of scope for icons).
        let payload_size = packet
            .payload_size
            .and_then(crate::protocol::types::PayloadSize::known)?;
        if payload_size == 0 || payload_size > MAX_NOTIFICATION_ICON_BYTES {
            debug!(device_id = %device_id, payload_size, "Notification icon payload exceeds the bound");
            return None;
        }
        let announced = packet.payload_transfer_info.clone()?;
        let transfer_info = match crate::protocol::payload_transfer::PayloadTransferInfo::announced(
            announced,
        ) {
            Ok(transfer_info) => transfer_info,
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "notification_payload_info_invalid",
                    "Notification payload transfer info did not parse; showing it without the icon"
                );
                return None;
            }
        };
        let connection_manager = self.connection_manager.as_ref()?;

        if let Some(parent) = path.parent() {
            if tokio::fs::create_dir_all(parent).await.is_err() {
                return None;
            }
        }
        // The link address is read here, just before the dial, so a phone
        // that reconnected from a new address is held to that one.
        let transfer = connection_manager.transfer(device_id).await;
        match transfer
            .receive_file(&transfer_info, payload_size, &path)
            .await
        {
            Ok(_) => {
                self.icons.record(device_id, payload_hash);
                Some(path)
            }
            Err(error) => {
                debug!(device_id = %device_id, error = %error, "Failed to receive notification icon payload");
                None
            }
        }
    }

    #[cfg(test)]
    fn with_test_icon_store(mut self, data_dir: PathBuf, cap: usize) -> Self {
        self.icons = self
            .icons
            .with_root(data_dir.join(ICON_DIR_NAME))
            .with_max_per_device(cap);
        self
    }

    #[cfg(test)]
    fn store_test_icon(&self, device_id: &str, hash: &str, bytes: &[u8]) {
        self.icons.store(device_id, hash, bytes);
    }

    /// Test accessor: number of (device_id, id) keys the desktop dedupe map
    /// currently holds. Used by `dedupe_bound_tests` to assert the map stays
    /// bounded as history evicts. Not part of the public API.
    #[cfg(test)]
    pub fn dedupe_size(&self) -> usize {
        self.shown.size()
    }

    /// Test accessor: number of (device_id, id) keys the disconnect-surviving
    /// shadow currently holds. Mirror of `dedupe_size`; used to assert the
    /// shadow stays bounded. Not part of the public API.
    #[cfg(test)]
    pub fn dedupe_shadow_size(&self) -> usize {
        self.shown.shadow_size()
    }

    /// Decide the desktop action for an incoming (non-cancel) notification
    /// and track it.
    ///
    /// An entry's `signature` describes what is ON SCREEN when
    /// `replaces_id != 0` or `restored` is true. Otherwise it is the
    /// content last tried, and it suppresses nothing: there is no popup
    /// on screen to suppress. `track()` never changes an existing
    /// entry's signature; only `record_shown_since` does, after a post or a
    /// replace succeeds.
    ///
    /// On a live-map miss, consult the disconnect-surviving shadow so a
    /// reconnect resync (which Android re-sends as a full list) suppresses
    /// unchanged notifications and replaces changed ones via the saved
    /// server id. Shadow restoration always re-populates the live map so
    /// subsequent re-sends hit the live path; expired entries are pruned
    /// when encountered.
    fn dedupe_track(&self, device_id: &str, id: &str, signature: u64) -> DesktopAction {
        self.shown.track(device_id, id, signature)
    }

    /// Fill in the server id and the on-screen content after a successful
    /// post/replace.
    ///
    /// The memory is saved at once, so a daemon that dies without a
    /// shutdown (a crash, a SIGKILL) still knows what it showed. The file
    /// is on tmpfs and posts come at human pace, so this is one small
    /// write per popup.
    ///
    /// `epoch` is the memory's popup-id epoch read before the server was
    /// asked (see `ShownMemory::record_shown_since`).
    fn dedupe_record_shown_since(
        &self,
        device_id: &str,
        id: &str,
        replaces_id: u32,
        signature: u64,
        epoch: u64,
    ) {
        self.shown
            .record_shown_since(device_id, id, replaces_id, signature, epoch);
        self.shown.save_logged();
    }

    /// `dedupe_record_shown_since` in the current epoch: for tests that
    /// record a popup without asking a server.
    #[cfg(test)]
    fn dedupe_record_shown(&self, device_id: &str, id: &str, replaces_id: u32, signature: u64) {
        self.dedupe_record_shown_since(device_id, id, replaces_id, signature, self.shown.epoch());
    }

    /// The dismissal watch learned which server owns the notification
    /// name (see `ShownMemory::verify_server`), and save.
    fn verify_popup_server(&self, current: Option<&str>) {
        self.shown.verify_server(current);
        self.shown.save_logged();
    }

    /// The dismissal watch ended (see `ShownMemory::suspend_popups`), and
    /// save.
    fn suspend_popups(&self) {
        self.shown.suspend_popups();
        self.shown.save_logged();
    }

    /// The notification server was replaced (see
    /// `ShownMemory::server_replaced`), and save.
    fn popup_server_replaced(&self, new: Option<&str>) {
        self.shown.server_replaced(new);
        self.shown.save_logged();
    }

    /// A notification server took the free name (see
    /// `ShownMemory::server_appeared`), and save.
    fn popup_server_appeared(&self, new: Option<&str>) {
        self.shown.server_appeared(new);
        self.shown.save_logged();
    }

    /// A popup is not on screen any more (see `ShownMemory::popup_gone`),
    /// and save.
    fn popup_gone(&self, popup_id: u32) {
        if self.shown.popup_gone(popup_id) {
            self.shown.save_logged();
        }
    }

    /// Drop the dedupe entry for a cancelled notification, returning the
    /// server id to close, if any. Also drops the shadow entry: cancel
    /// and dismiss must forget the notification completely across
    /// disconnects (a future identical notification posts fresh).
    ///
    /// A forgotten entry is saved at once, like a recorded popup: a daemon
    /// that dies before the next save must not restore it as shown.
    fn dedupe_take(&self, device_id: &str, id: &str) -> Option<u32> {
        let taken = self.shown.take(device_id, id);
        if taken.is_some() {
            self.shown.save_logged();
        }
        taken
    }

    pub fn get_history(&self, device_id: Option<&str>, limit: usize) -> Vec<NotificationEntry> {
        let history = self.history.read().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<_> = history.iter().cloned().collect();
        if let Some(did) = device_id {
            entries.retain(|e| e.device_id == did);
        }
        entries.truncate(limit);
        entries
    }

    /// A notification the device still has.
    fn entry(&self, device_id: &str, notification_id: &str) -> Option<NotificationEntry> {
        let history = self.history.read().unwrap_or_else(|e| e.into_inner());
        let mut newest_first = history.iter().rev();
        newest_first
            .find(|e| e.device_id == device_id && e.id == notification_id)
            .cloned()
    }

    /// The reply handle for a notification, if the phone marked it repliable.
    ///
    /// Android mints this per repliable notification and keys its `pendingIntents`
    /// map by it (`NotificationsPlugin.kt:261`, `np["requestReplyId"] = rn.id`). It is
    /// NOT the notification id, so a reply must transmit this value or the phone's
    /// lookup misses. `None` means the notification carried no RemoteInput action and
    /// cannot be replied to.
    pub fn reply_handle(&self, device_id: &str, notification_id: &str) -> Option<String> {
        let history = self.history.read().unwrap_or_else(|e| e.into_inner());
        history
            .iter()
            .rev()
            .find(|e| e.device_id == device_id && e.id == notification_id && !e.is_cancel)
            .and_then(|e| e.reply_id.clone())
    }

    /// Whether the current replacement of a notification exposes this action.
    pub fn has_action(&self, device_id: &str, notification_id: &str, action: &str) -> bool {
        let history = self.history.read().unwrap_or_else(|e| e.into_inner());
        history.iter().rev().any(|entry| {
            entry.device_id == device_id
                && entry.id == notification_id
                && entry
                    .actions
                    .as_ref()
                    .is_some_and(|actions| actions.iter().any(|candidate| candidate == action))
        })
    }

    /// Drops a notification from history and announces the dismissal, for a
    /// dismissal from this computer. Returns whether it was actually held.
    ///
    /// The caller sends the `cancel` packet to the phone; this erases our copy
    /// without waiting for confirmation, which is what kdeconnect-kde does and
    /// for the reason it gives: "we won't receive a response if we are out of
    /// sync and this notification no longer exists"
    /// (kdeconnect-kde plugins/notifications/notificationsplugin.cpp:146-150).
    ///
    /// The broadcast is the same `is_cancel: true` event the phone-initiated
    /// path emits (see the `is_cancel` branch of `handle_packet`), so an SSE
    /// consumer removes the row identically whichever side started it.
    ///
    /// Its popup is closed: whoever asked did not close it on the desktop.
    pub async fn dismiss(&self, device_id: &str, notification_id: &str) -> bool {
        let (removed, popup_id) = self.take_out(device_id, notification_id);
        if let Some(popup_id) = popup_id {
            self.close_popup(popup_id).await;
        }
        removed
    }

    /// Take a notification out of what is kept, and tell API subscribers.
    /// Gives whether it was there, and its popup if it has one.
    fn take_out(&self, device_id: &str, notification_id: &str) -> (bool, Option<u32>) {
        let removed = {
            let mut history = self.history.write().unwrap_or_else(|e| e.into_inner());
            let before = history.len();
            history.retain(|e| !(e.device_id == device_id && e.id == notification_id));
            history.len() != before
        };

        // A future identical notification must post fresh, not suppress.
        // Saved at once, so a daemon that dies before the next save does
        // not restore it as shown.
        let popup_id = self.dedupe_take(device_id, notification_id);

        tell_gone(&self.plugin_events, device_id, notification_id);

        (removed, popup_id.filter(|id| *id != 0))
    }
}

#[async_trait::async_trait]
impl Plugin for NotificationPlugin {
    /// B4 (2026-09-02 audit): drop everything the device sent — history,
    /// desktop dedupe keys, cached icons — so nothing stays servable under
    /// its id after a disconnect or an unpair. The plugin had no disconnect
    /// handler before.
    ///
    /// Audit 2026-09-02 §C re-dump finding (2026-09-03): Android re-sends
    /// its full active-notification list on every reconnect; clearing the
    /// live dedupe map made every re-send `Post` a fresh desktop popup.
    /// The handover to the disconnect-surviving shadow lives in
    /// `ShownMemory::on_disconnected` (see there). History, icons, and the
    /// live dedupe clear are unchanged — the shadow holds only a content
    /// hash and a server id, never servable state, so the "nothing stays
    /// servable under its id" guarantee holds.
    async fn on_disconnected(&self, device_id: &str) {
        self.list_over(device_id);
        self.history
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|entry| entry.device_id.as_str() != device_id);

        // Lock order: history → live → drop live → shadow (alone). The
        // history guard is released above, before the shown memory is
        // touched.
        self.shown.on_disconnected(device_id);

        // Persist the memory now: a disconnect is the last moment we know
        // which notifications were on screen.
        self.shown.save_logged();

        self.icons.clear_device(device_id);
    }

    /// Its popups go too: the device will not say any more that one is gone.
    async fn forget(&self, device_id: &str) {
        self.close_all_of(device_id).await;
    }

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    /// Only `kdeconnect.notification`. `kdeconnect.notification.request` is
    /// received by the plugin that SENDS notifications — kdeconnect-kde's
    /// sendnotifications declares it
    /// (plugins/sendnotifications/kdeconnect_sendnotifications.json), its
    /// notifications plugin does not
    /// (plugins/notifications/kdeconnect_notifications.json), and Android splits
    /// the same way (NotificationsPlugin.kt:552-556 vs
    /// ReceiveNotificationsPlugin.kt:98). Ours lives in SendNotificationsPlugin.
    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.notification".to_string()]
    }

    /// Not `kdeconnect.notification`: sending one to the phone is
    /// sendnotifications' job, as in kdeconnect-kde, whose notifications
    /// plugin lists it incoming only.
    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.notification.request".to_string(),
            "kdeconnect.notification.reply".to_string(),
        ]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        self.expect_list(device_id);
        // `request` only — kdeconnect-kde notificationsplugin.cpp:29 and
        // kdeconnect-android ReceiveNotificationsPlugin.kt:39-41 both send this
        // single field. `cancel` on this packet type means "the peer dismissed
        // notification <id>" and carries a string (notificationsplugin.cpp:143);
        // a bool there is not a shape any upstream client emits.
        vec![Packet::new(
            "kdeconnect.notification.request".to_string(),
            serde_json::json!({ "request": true }),
        )]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![Tool {
            name: "get_notifications".to_string(),
            description: "Get notification history".to_string(),
            capability: "kdeconnect.notification".to_string(),
            endpoint: "/api/v1/notifications".to_string(),
            method: "GET".to_string(),
            parameters: vec![],
            available: true,
        }]
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type == "kdeconnect.notification" {
            // `isCancel` picks between posting and closing, `id` picks the
            // entry closed or replaced, and `payloadHash` names the icon file
            // written: those drive an action, and an unusable one refuses the
            // packet. The rest is only shown: an unusable field takes its
            // default (plugins::peer_value).
            {
                use super::peer_value::action;
                use serde_json::Value;
                action(device_id, &packet.body, "isCancel", Value::as_bool)?;
                action(device_id, &packet.body, "id", Value::as_str)?;
                action(device_id, &packet.body, "payloadHash", |v| {
                    v.as_str().filter(|hash| IconCache::valid_icon_hash(hash))
                })?;
            }
            let body: NotificationBody = super::peer_value::display_body(device_id, &packet.body)?;
            let app_name = body.app_name.as_deref().unwrap_or("unknown");
            let title = body.title.as_deref().unwrap_or("");
            let text = body.text.as_deref().unwrap_or("");
            let id = body.id.as_deref().unwrap_or("");
            let ticker = body.ticker.as_deref().unwrap_or("");
            let is_cancel = body.is_cancel.unwrap_or(false);
            self.heard_of(device_id, id);
            let silent = body.silent.unwrap_or(false);
            let actions = body.actions.clone();
            let conversation = body.conversation.clone();
            let group_name = body.group_name.clone();
            let reply_id = body.request_reply_id.clone();
            let icon_hash = body
                .payload_hash
                .as_deref()
                .filter(|hash| IconCache::valid_icon_hash(hash))
                .map(|hash| hash.to_ascii_lowercase());
            let icon_path = match icon_hash.as_deref() {
                Some(hash) => self.receive_icon(device_id, hash, &packet).await,
                None => None,
            };
            let icon_url = icon_path
                .as_ref()
                .and(icon_hash.as_deref())
                .map(|hash| Self::icon_api_url(device_id, hash));

            if is_cancel {
                let removed_from_history = {
                    let mut history = self.history.write().unwrap_or_else(|e| e.into_inner());
                    let before = history.len();
                    history.retain(|entry| !(entry.device_id == device_id && entry.id == id));
                    history.len() != before
                };
                let desktop_id = self.dedupe_take(device_id, id);

                if removed_from_history {
                    info!(
                        device_id = %device_id,
                        notification_id = id,
                        event = "notification_cancelled",
                        "Notification cancelled by device"
                    );
                }

                // Always broadcast the cancel so an SSE consumer with a different
                // view of history still sees the dismissal. The broadcast and
                // the desktop popup close are best-effort; repeating the
                // cancel for an unknown key is harmless upstream shape.
                self.plugin_events.broadcast(PluginEvent::Notification {
                    device_id: device_id.to_string(),
                    id: id.to_string(),
                    app_name: app_name.to_string(),
                    title: title.to_string(),
                    text: text.to_string(),
                    ticker: if ticker.is_empty() {
                        None
                    } else {
                        Some(ticker.to_string())
                    },
                    is_cancel: true,
                    silent,
                    actions: actions.clone(),
                    conversation: conversation.clone(),
                    group_name: group_name.clone(),
                    reply_id: None,
                    icon_hash: None,
                    icon_url: None,
                });
                if let Some(replaces_id) = desktop_id.filter(|id| *id != 0) {
                    self.close_popup(replaces_id).await;
                }
                return Ok(None);
            }

            info!(
                device_id = %device_id,
                app = app_name,
                notification_id = id,
                event = "notification_received",
                "Received notification from device"
            );

            let note = NotificationEntry {
                device_id: device_id.to_string(),
                id: id.to_string(),
                app_name: app_name.to_string(),
                title: title.to_string(),
                text: text.to_string(),
                ticker: (!ticker.is_empty()).then(|| ticker.to_string()),
                is_cancel: false,
                silent,
                // A device that does not say: it can be tried.
                is_clearable: body.is_clearable.unwrap_or(true),
                actions,
                conversation,
                group_name,
                reply_id,
                icon_hash,
                icon_url,
                received_at: jiff::Timestamp::now(),
            };
            let words = popup::Words::of(&note, ticker);

            // Dedupe (see the field docs): an id we've already posted with
            // unchanged content is suppressed; changed content replaces the
            // existing popup via replaces_id; a new id posts fresh. A
            // notification with no id can't be deduped and always posts.
            let signature = content_signature(app_name, &words.title, &words.plain());
            // Read before the action is chosen: a forget after this point
            // (the server changed) marks whatever this post records as
            // having no id, including a replace chosen from an old id.
            let epoch = self.shown.epoch();
            let action = if id.is_empty() {
                DesktopAction::Post
            } else {
                self.dedupe_track(device_id, id, signature)
            };
            // The same words, but the buttons of the popup would not do what
            // they say any more.
            let buttons = popup::buttons_signature(&note);
            let outdated = match action {
                DesktopAction::Suppress => self.shown.other_buttons(device_id, id, buttons),
                _ => None,
            };
            let action = outdated.map_or(action, DesktopAction::Replace);
            if matches!(action, DesktopAction::Suppress) {
                // INFO, not debug: suppression is the observable oracle for
                // the re-dump shadow — the journal must be readable at the
                // unit's default level (2026-09-04 soak-read follow-up).
                info!(
                    device_id = %device_id,
                    notification_id = id,
                    event = "notification_represent_suppressed",
                    "Identical re-send suppressed (already posted)"
                );
            }
            let wanted = should_show(self.show_desktop, action, silent);
            if wanted && !silent && outdated.is_none() {
                self.popups.sound(device_id, Occasion::Notification).await;
            }
            if wanted && self.popups.alert(Occasion::Notification).popup {
                let device = self.popups.device_name(device_id).await;
                let bus = bus_of(&self.bus).await;
                let watched = matches!(bus, Ok((_, true)));
                let popup = popup::Popup {
                    note: &note,
                    words: &words,
                    icon: icon_path.as_ref().and_then(|path| path.to_str()),
                    device: device.as_deref(),
                    replaces: match action {
                        DesktopAction::Replace(popup_id) => popup_id,
                        _ => 0,
                    },
                    page: self.page.is_some(),
                    answerable: watched && !id.is_empty(),
                    quiet: silent || outdated.is_some(),
                };
                let shown = match bus {
                    Ok((bus, _)) => popup.show(&bus).await,
                    Err(e) => Err(e),
                };
                // The popup ids may be forgotten while the server answers
                // (the server changed); the id it hands back is then kept
                // out of the memory (`epoch`, read above).
                match shown {
                    Ok(popup_id) => {
                        self.desktop_failures.on_success();
                        if !id.is_empty() {
                            self.dedupe_record_shown_since(
                                device_id, id, popup_id, signature, epoch,
                            );
                            // Without any, it gets them when it is sent again.
                            if watched {
                                self.shown.record_buttons(device_id, id, popup_id, buttons);
                            }
                        }
                    }
                    Err(e) => {
                        let level = self.desktop_failures.on_failure();
                        if level == tracing::Level::WARN {
                            warn!(
                                error = %e,
                                event = "desktop_notification_failed",
                                "Failed to show desktop notification"
                            );
                        } else {
                            debug!(
                                error = %e,
                                event = "desktop_notification_failed",
                                "Failed to show desktop notification"
                            );
                        }
                    }
                }
            }

            self.plugin_events.broadcast(PluginEvent::Notification {
                device_id: device_id.to_string(),
                id: id.to_string(),
                app_name: app_name.to_string(),
                title: title.to_string(),
                text: text.to_string(),
                ticker: if ticker.is_empty() {
                    None
                } else {
                    Some(ticker.to_string())
                },
                is_cancel: false,
                silent,
                actions: note.actions.clone(),
                conversation: note.conversation.clone(),
                group_name: note.group_name.clone(),
                reply_id: note.reply_id.clone(),
                icon_hash: note.icon_hash.clone(),
                icon_url: note.icon_url.clone(),
            });

            if let Ok(mut history) = self.history.write() {
                // Android's notification key is the stable identity
                // (NotificationsPlugin.kt:220-225,251). Initial sync re-sends
                // the same keys, and updates reuse them, so the desktop state is
                // replace-by-(device,key), not an append-only event log.
                if !id.is_empty() {
                    history.retain(|entry| !(entry.device_id == device_id && entry.id == id));
                }
                history.push_back(note);
                let mut evicted_keys: Vec<(String, String)> = Vec::new();
                while history.len() > MAX_NOTIFICATION_HISTORY {
                    if let Some(evicted) = history.pop_front() {
                        // Empty-id notifications never enter the dedupe map
                        // (`dedupe_track` is gated on `id.is_empty()`), so only
                        // evict the matching key when one could exist.
                        if !evicted.id.is_empty() {
                            evicted_keys.push((evicted.device_id, evicted.id));
                        }
                    }
                }
                // Release the history guard before taking the dedupe guard to
                // avoid nesting write locks across the plugin's other paths
                // (cancel/dismiss acquire history then dedupe, not the other
                // way around). The evicted entries move to the shadow, so an
                // id the phone re-sends still suppresses. The race window —
                // another caller inserting a fresh dedupe entry for an id we
                // just shelved — is benign: it costs one duplicate popup on
                // the next re-send.
                drop(history);
                if !evicted_keys.is_empty() {
                    self.shown.shelve_live_keys(&evicted_keys);
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::log_capture::{capture_logs_async, has_event};

    fn make_plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    /// A red test that awaits an event must fail fast, not hang the whole
    /// suite forever (a 2h-hung red test stalled the Task 1.4 lane on
    /// 2026-08-06). Every SSE await goes through this guard.
    async fn recv_event(
        rx: &mut tokio::sync::broadcast::Receiver<PluginEvent>,
        label: &str,
    ) -> PluginEvent {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("{label}: timed out waiting for the event"))
            .unwrap_or_else(|e| panic!("{label}: broadcast channel closed: {e:?}"))
    }

    /// The icon receive must be handed the link's address: an icon
    /// announced at the phone's own link address is dialled. (Without the
    /// address the receive refuses every dial.)
    #[tokio::test]
    async fn test_icon_receive_dials_the_link_peer_address() {
        let device_id = "0123456789abcdef0123456789abcdef";
        let (cm, _server, _certs) =
            crate::utils::test_support::live_link("notif-daemon-aaaaaaaaaaaaaaaaaaa", device_id)
                .await;
        let transfer_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the transfer port");
        let port = transfer_listener.local_addr().expect("addr").port();
        let icon_dir = tempfile::tempdir().expect("tempdir");
        let mut plugin =
            make_plugin().with_test_icon_store(icon_dir.path().to_path_buf(), MAX_ICONS_PER_DEVICE);
        plugin.connection_manager = Some(cm);
        let plugin = Arc::new(plugin);
        let hash = "fedcba9876543210fedcba9876543210";
        let mut packet = Packet::new("kdeconnect.notification".to_string(), serde_json::json!({}));
        packet.payload_size = Some(crate::protocol::types::PayloadSize::Known(16));
        packet.payload_transfer_info = Some(serde_json::json!({ "port": port }));

        let receive = {
            let plugin = plugin.clone();
            tokio::spawn(async move { plugin.receive_icon(device_id, hash, &packet).await })
        };
        // Bounds one failure mode, a receive that never dials; a dial
        // lands in microseconds.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            transfer_listener.accept(),
        )
        .await
        .expect("the link's own address must be dialled")
        .expect("accept the dial");
        receive.abort();
    }

    /// A payloadTransferInfo the phone sent that does not parse used to
    /// be dropped without a word: the notification was shown without its
    /// icon and nobody could tell why.
    #[tokio::test]
    async fn test_unparseable_payload_transfer_info_is_reported() {
        let icon_dir = tempfile::tempdir().expect("tempdir");
        let plugin =
            make_plugin().with_test_icon_store(icon_dir.path().to_path_buf(), MAX_ICONS_PER_DEVICE);
        let device_id = "0123456789abcdef0123456789abcdef";
        let hash = "fedcba9876543210fedcba9876543210";
        let mut packet = Packet::new("kdeconnect.notification".to_string(), serde_json::json!({}));
        packet.payload_size = Some(crate::protocol::types::PayloadSize::Known(1024));
        // `port` is a u16 on the wire; 99999 does not fit.
        packet.payload_transfer_info = Some(serde_json::json!({ "port": 99_999u64 }));

        let lines = capture_logs_async(move || async move {
            let icon = plugin.receive_icon(device_id, hash, &packet).await;
            assert!(
                icon.is_none(),
                "an unparseable transfer info must not produce an icon"
            );
        })
        .await;
        assert!(
            has_event(&lines, "notification_payload_info_invalid"),
            "an unparseable payload transfer info must be reported: {lines:?}"
        );
    }

    #[test]
    fn test_escape_markup() {
        assert_eq!(escape_markup("<b>hi</b>"), "&lt;b&gt;hi&lt;/b&gt;");
        assert_eq!(escape_markup("a & b"), "a &amp; b");
        assert_eq!(escape_markup("\"quoted\""), "&quot;quoted&quot;");
        // '&' must be escaped first so existing entities are not double-unescaped.
        assert_eq!(escape_markup("&lt;"), "&amp;lt;");
        assert_eq!(escape_markup("plain text"), "plain text");
        assert_eq!(escape_markup(""), "");
    }

    /// The content signature is written to disk and read back after a
    /// restart, so it must not depend on the compiler: `DefaultHasher`
    /// may change between Rust releases. These values are pinned.
    ///
    /// A change to these values must bump `SHOWN_FILE_VERSION`: the
    /// saved file says what was on screen, and a file written by
    /// another version means something else.
    #[test]
    fn test_content_signature_is_pinned() {
        assert_eq!(content_signature("", "", ""), 0x0a99c907b6f64763);
        assert_eq!(
            content_signature("Signal", "Alice", "hi"),
            0x5cc761276b9361ac
        );
        // The separator keeps the fields apart: without it, these two
        // would hash the same bytes.
        assert_eq!(content_signature("ab", "", ""), 0xfdf42483ef9ca070);
        assert_eq!(content_signature("a", "b", ""), 0xd2b371819297f98a);
    }

    /// History and broadcast events keep the raw peer text (they are JSON,
    /// not markup consumers); only the desktop popup escapes.
    #[tokio::test]
    async fn test_markup_kept_raw_in_history_and_events() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "markup-1",
                "appName": "EvilApp",
                "title": "<b>hi</b>",
                "text": "click <a href=\"http://evil.example\">here</a>"
            }),
        );
        assert!(plugin.handle_packet("phone-1", packet).await.is_ok());

        let event = recv_event(&mut rx, "expected notification event").await;
        match event {
            PluginEvent::Notification { title, text, .. } => {
                assert_eq!(title, "<b>hi</b>");
                assert_eq!(text, "click <a href=\"http://evil.example\">here</a>");
            }
            _ => panic!("Wrong event type"),
        }

        let history = plugin.get_history(Some("phone-1"), 10);
        assert_eq!(history[0].title, "<b>hi</b>");
        assert_eq!(
            history[0].text,
            "click <a href=\"http://evil.example\">here</a>"
        );
    }

    #[tokio::test]
    async fn test_notification_plugin_capabilities() {
        let plugin = make_plugin();
        assert_eq!(plugin.name(), "notification");
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.notification".to_string()));
    }

    #[tokio::test]
    async fn test_handle_notification_broadcasts() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "notif-1",
                "appName": "WhatsApp",
                "title": "John",
                "text": "Hey there"
            }),
        );
        assert!(plugin.handle_packet("phone-1", packet).await.is_ok());

        let event = recv_event(&mut rx, "expected notification event").await;
        match event {
            PluginEvent::Notification {
                device_id,
                app_name,
                title,
                text,
                is_cancel,
                silent,
                actions,
                conversation,
                group_name,
                reply_id,
                ..
            } => {
                assert_eq!(device_id, "phone-1");
                assert_eq!(app_name, "WhatsApp");
                assert_eq!(title, "John");
                assert_eq!(text, "Hey there");
                assert!(!is_cancel);
                assert!(!silent);
                assert!(actions.is_none());
                assert!(conversation.is_none());
                assert!(group_name.is_none());
                assert!(reply_id.is_none());
            }
            _ => panic!("Wrong event type"),
        }
    }

    #[tokio::test]
    async fn test_handle_notification_cancel() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "notif-2",
                "appName": "Messages",
                "title": "SMS",
                "text": "",
                "isCancel": true
            }),
        );
        assert!(plugin.handle_packet("phone-2", packet).await.is_ok());

        let event = recv_event(&mut rx, "expected notification event").await;
        match event {
            PluginEvent::Notification {
                device_id,
                is_cancel,
                reply_id,
                ..
            } => {
                assert_eq!(device_id, "phone-2");
                assert!(is_cancel);
                assert!(reply_id.is_none());
            }
            _ => panic!("Wrong event type"),
        }
    }

    /// After the ownership split this plugin no longer claims
    /// `kdeconnect.notification.request`. If the packet reaches it anyway (a
    /// direct call, or a future registry change), it must fall through the
    /// catch-all arm quietly rather than erroring.
    #[tokio::test]
    async fn test_notification_request_is_ignored_here() {
        let plugin = make_plugin();
        let packet = Packet::new(
            "kdeconnect.notification.request".to_string(),
            serde_json::json!({ "cancel": "0|com.sec.android.daemonapp|5|null|10203" }),
        );
        assert!(matches!(
            plugin.handle_packet("test", packet).await,
            Ok(None)
        ));
    }

    #[tokio::test]
    async fn test_handle_notification_defaults() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new("kdeconnect.notification".to_string(), serde_json::json!({}));
        assert!(plugin.handle_packet("test", packet).await.is_ok());

        let event = recv_event(&mut rx, "expected notification event").await;
        match event {
            PluginEvent::Notification {
                id,
                app_name,
                title,
                text,
                ticker,
                is_cancel,
                silent,
                actions,
                conversation,
                group_name,
                reply_id,
                ..
            } => {
                assert_eq!(id, "");
                assert_eq!(app_name, "unknown");
                assert_eq!(title, "");
                assert_eq!(text, "");
                assert!(ticker.is_none());
                assert!(!is_cancel);
                assert!(!silent);
                assert!(actions.is_none());
                assert!(conversation.is_none());
                assert!(group_name.is_none());
                assert!(reply_id.is_none());
            }
            _ => panic!("Wrong event type"),
        }
    }

    // =====================================================================
    // TESTS FROM PROTOCOL REFERENCE (kdeconnect-android NotificationsPlugin.java)
    // These tests verify correct handling of protocol fields
    // =====================================================================

    #[tokio::test]
    async fn test_handle_notification_with_silent_flag() {
        // kdeconnect-android sends "silent" for pre-existing notifications
        // See NotificationsPlugin.java line 261
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "test-1",
                "appName": "TestApp",
                "title": "Test",
                "text": "Body",
                "silent": true
            }),
        );
        assert!(plugin.handle_packet("test", packet).await.is_ok());

        let history = plugin.get_history(None, 10);
        assert_eq!(history.len(), 1);
        assert!(history[0].silent);
    }

    #[tokio::test]
    async fn test_handle_notification_with_actions() {
        // kdeconnect-android sends "actions" for notification action buttons
        // See NotificationsPlugin.java line 255
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let actions_input = vec!["Reply".to_string(), "Dismiss".to_string()];
        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "test-2",
                "appName": "WhatsApp",
                "title": "Message",
                "text": "Reply?",
                "actions": actions_input
            }),
        );
        assert!(plugin.handle_packet("test", packet).await.is_ok());

        let history = plugin.get_history(None, 10);
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].actions,
            Some(vec!["Reply".to_string(), "Dismiss".to_string()])
        );
    }

    #[tokio::test]
    async fn test_handle_notification_cancel_has_id_only() {
        // Android cancellation packets only have the ID, not content
        // See NotificationsPlugin.java lines 165-168
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "0|com.sec.android.daemonapp|5|null|10203",
                "isCancel": true
                // No appName, title, or text - only ID
            }),
        );
        assert!(plugin.handle_packet("test", packet).await.is_ok());

        // Verify cancel event was broadcast with "unknown" defaults
        let event = recv_event(&mut rx, "expected notification event").await;
        match event {
            PluginEvent::Notification {
                id,
                app_name,
                is_cancel,
                reply_id,
                ..
            } => {
                assert_eq!(id, "0|com.sec.android.daemonapp|5|null|10203");
                assert_eq!(app_name, "unknown"); // Default when missing
                assert!(is_cancel);
                assert!(reply_id.is_none());
            }
            _ => panic!("Wrong event type"),
        }
    }

    #[tokio::test]
    async fn test_handle_notification_with_conversation() {
        // kdeconnect-android sends "conversation" for messaging notifications
        // See NotificationsPlugin.java line 279
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let conv_json = serde_json::json!({
            "name": "John Doe",
            "participants": ["John Doe"]
        });
        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "conv-1",
                "appName": "Messages",
                "title": "John Doe",
                "text": "Hey!",
                "conversation": conv_json
            }),
        );
        assert!(plugin.handle_packet("test", packet).await.is_ok());

        let history = plugin.get_history(None, 10);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].conversation, Some(conv_json));
    }

    #[tokio::test]
    async fn test_handle_notification_with_group_name() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "group-1",
                "appName": "Slack",
                "title": "Slack message",
                "text": "New message in #general",
                "groupName": "general"
            }),
        );
        assert!(plugin.handle_packet("test", packet).await.is_ok());

        let history = plugin.get_history(None, 10);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].group_name, Some("general".to_string()));
    }

    #[tokio::test]
    async fn test_history_limit_eviction() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        for i in 0..150 {
            let packet = Packet::new(
                "kdeconnect.notification".to_string(),
                serde_json::json!({
                    "id": format!("notif-{}", i),
                    "appName": "TestApp",
                    "title": format!("Notification {}", i),
                    "text": "Body"
                }),
            );
            plugin
                .handle_packet("device1", packet)
                .await
                .expect("Value expected to be present");
        }

        let history = plugin.get_history(Some("device1"), 200);
        assert_eq!(history.len(), 100);
        assert_eq!(history[0].id, "notif-50");
        assert_eq!(history[99].id, "notif-149");
    }

    #[tokio::test]
    async fn test_get_history_by_device() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());

        for device in &["device1", "device2"] {
            for i in 0..5 {
                let packet = Packet::new(
                    "kdeconnect.notification".to_string(),
                    serde_json::json!({
                        "id": format!("{}-notif-{}", device, i),
                        "appName": "TestApp",
                        "title": format!("From {}", device),
                        "text": "Body"
                    }),
                );
                plugin
                    .handle_packet(device, packet)
                    .await
                    .expect("Value expected to be present");
            }
        }

        let history1 = plugin.get_history(Some("device1"), 10);
        let history2 = plugin.get_history(Some("device2"), 10);
        let all_history = plugin.get_history(None, 100);

        assert_eq!(history1.len(), 5);
        assert_eq!(history2.len(), 5);
        assert_eq!(all_history.len(), 10);
    }

    /// kdeconnect-kde's notifications plugin declares exactly one incoming
    /// packet type: `X-KdeConnect-SupportedPacketType: ["kdeconnect.notification"]`
    /// in plugins/notifications/kdeconnect_notifications.json. Its Android
    /// counterpart agrees — ReceiveNotificationsPlugin.kt:98 is
    /// `arrayOf(PACKET_TYPE_NOTIFICATION)`. `kdeconnect.notification.request`
    /// belongs to the plugin that SENDS notifications, which on our side is
    /// SendNotificationsPlugin. Declaring it here too made the registry fan the
    /// packet out to two plugins, and neither one acted on it.
    #[tokio::test]
    async fn test_request_capability_belongs_to_sendnotifications() {
        let plugin = make_plugin();
        assert_eq!(
            plugin.incoming_capabilities(),
            vec!["kdeconnect.notification".to_string()],
            "this plugin receives notifications, not requests for them"
        );
    }

    /// Sending a notification to the phone is sendnotifications' job, so
    /// only that plugin declares `kdeconnect.notification` outgoing.
    /// kdeconnect-kde's notifications plugin lists it as incoming only
    /// (plugins/notifications/kdeconnect_notifications.json); declared here
    /// too, the packet type had two owners.
    #[tokio::test]
    async fn test_sending_a_notification_belongs_to_sendnotifications() {
        let plugin = make_plugin();
        assert_eq!(
            plugin.outgoing_capabilities(),
            vec![
                "kdeconnect.notification.request".to_string(),
                "kdeconnect.notification.reply".to_string(),
            ],
            "this plugin does not send notifications to the phone"
        );
    }

    /// The on-connect packet carries `request` and nothing else:
    /// kdeconnect-kde notificationsplugin.cpp:29 is
    /// `NetworkPacket np(PACKET_TYPE_NOTIFICATION_REQUEST, {{QStringLiteral("request"), true}})`,
    /// and ReceiveNotificationsPlugin.kt:39-41 sets only `np["request"] = true`.
    /// We also sent `"cancel": false`, a boolean under the key the peer reads
    /// with `getString` (NotificationsPlugin.kt:529).
    /// Fixture: tests/fixtures/upstream-wire/notification/request_packet.json
    ///   kdeconnect-kde@f5ed3ed8 plugins/notifications/notificationsplugin.cpp:29
    #[tokio::test]
    async fn test_on_connected_matches_upstream_request_packet() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/notification/request_packet.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read notification request fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = make_plugin();
        let packets = plugin.on_connected("devabcdef0123456789abcdef01234567");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.notification.request");
        assert_eq!(packets[0].body, upstream_body);
        assert!(
            packets[0].body.get("cancel").is_none(),
            "`cancel` carries a notification-id string when present; a bool here is not a wire shape upstream produces"
        );
    }
}

#[cfg(test)]
mod reply_handle_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn make_plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    /// Android sends the reply handle as `requestReplyId` — NotificationsPlugin.kt:261,
    /// `np["requestReplyId"] = rn.id`, where `rn.id` is a generated handle keyed into
    /// `pendingIntents`, NOT the notification id. Reading any other field name means the
    /// handle is never captured and reply can never work.
    #[tokio::test]
    async fn test_request_reply_id_captured_from_wire() {
        let plugin = make_plugin();
        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "0|com.google.android.apps.messaging|42|null|10123",
                "appName": "Messages",
                "title": "Camille",
                "text": "on my way",
                "requestReplyId": "b3f1c2d4-5e6a-7b8c-9d0e-1f2a3b4c5d6e",
            }),
        );
        plugin
            .handle_packet("devabcdef0123456789abcdef01234567", packet)
            .await
            .unwrap();

        let entry = plugin
            .get_history(Some("devabcdef0123456789abcdef01234567"), usize::MAX)
            .into_iter()
            .next()
            .expect("notification stored");
        assert_eq!(
            entry.reply_id.as_deref(),
            Some("b3f1c2d4-5e6a-7b8c-9d0e-1f2a3b4c5d6e"),
            "reply handle must come from requestReplyId"
        );
    }

    /// The reply API must transmit the stored handle, not the notification id. Looking it
    /// up is the plugin's job; the handler asks by notification id.
    #[tokio::test]
    async fn test_reply_handle_lookup_by_notification_id() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "notif-id-1",
                "appName": "Messages",
                "title": "t",
                "text": "x",
                "requestReplyId": "handle-9999",
            }),
        );
        plugin.handle_packet(dev, packet).await.unwrap();

        assert_eq!(
            plugin.reply_handle(dev, "notif-id-1").as_deref(),
            Some("handle-9999"),
            "must return the wire handle, never the notification id"
        );
        assert_eq!(
            plugin.reply_handle(dev, "no-such-notification"),
            None,
            "unknown notification has no handle"
        );
    }

    /// A notification with no RemoteInput action carries no requestReplyId. Replying to it
    /// is not possible, and the plugin must say so rather than inventing a handle.
    #[tokio::test]
    async fn test_non_repliable_notification_has_no_handle() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "notif-id-2",
                "appName": "radio.net",
                "title": "Knock, knock...",
                "text": "In good mood with Radio Swiss Classic.",
            }),
        );
        plugin.handle_packet(dev, packet).await.unwrap();
        assert_eq!(plugin.reply_handle(dev, "notif-id-2"), None);
    }
}

#[cfg(test)]
mod cancel_semantics_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn make_plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    /// Red tests that await an event must fail fast, not hang the suite
    /// (see the identical guard in `mod tests`).
    async fn recv_event(
        rx: &mut tokio::sync::broadcast::Receiver<PluginEvent>,
        label: &str,
    ) -> PluginEvent {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("{label}: timed out waiting for the event"))
            .unwrap_or_else(|e| panic!("{label}: broadcast channel closed: {e:?}"))
    }

    async fn post(plugin: &NotificationPlugin, dev: &str, id: &str, cancel: bool) {
        let mut body =
            serde_json::json!({ "id": id, "appName": "Signal", "title": "t", "text": "x" });
        if cancel {
            body = serde_json::json!({ "id": id, "isCancel": true });
        }
        plugin
            .handle_packet(
                dev,
                Packet::new("kdeconnect.notification".to_string(), body),
            )
            .await
            .unwrap();
    }

    /// A cancel means the phone dismissed the notification. History is what
    /// /api/v1/notifications renders, so a cancel must remove the notification it
    /// names rather than append a second, content-free row. Observed live
    /// 2026-07-30: 12 of 36 entries were blank cancels, one id appeared four
    /// times, and dismissed notifications still showed as present.
    #[tokio::test]
    async fn test_cancel_removes_the_notification_it_names() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";

        post(&plugin, dev, "notif-a", false).await;
        post(&plugin, dev, "notif-b", false).await;
        assert_eq!(plugin.get_history(Some(dev), usize::MAX).len(), 2);

        post(&plugin, dev, "notif-a", true).await;

        let history = plugin.get_history(Some(dev), usize::MAX);
        assert_eq!(history.len(), 1, "cancel must remove, not append");
        assert_eq!(history[0].id, "notif-b");
        assert!(
            !history.iter().any(|e| e.is_cancel),
            "no content-free cancel rows may remain in history"
        );
    }

    /// Repeat cancels for the same id must not accumulate. The live capture had
    /// one id cancelled four times, each one adding a row.
    #[tokio::test]
    async fn test_repeat_cancels_do_not_accumulate() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";

        post(&plugin, dev, "notif-a", false).await;
        for _ in 0..4 {
            post(&plugin, dev, "notif-a", true).await;
        }

        assert!(
            plugin.get_history(Some(dev), usize::MAX).is_empty(),
            "four cancels of one notification must leave nothing behind"
        );
    }

    /// A cancel for a notification we never held still surfaces as an SSE
    /// event (consumers may have a divergent history view) but must not
    /// error. Mirrors the lenient-cancel decision already on the wire.
    #[tokio::test]
    async fn test_cancel_for_unknown_id_is_accepted() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());
        let dev = "devabcdef0123456789abcdef01234567";

        post(&plugin, dev, "never-seen", true).await;

        match recv_event(&mut rx, "the cancel event must still reach SSE").await {
            PluginEvent::Notification {
                device_id,
                is_cancel,
                ..
            } => {
                assert_eq!(device_id, dev);
                assert!(is_cancel);
            }
            _ => panic!("Wrong event type"),
        }
        assert!(plugin.get_history(Some(dev), usize::MAX).is_empty());
    }

    /// A cancel names one notification on one device. It must not disturb the
    /// same id on a different device.
    #[tokio::test]
    async fn test_cancel_is_scoped_to_its_device() {
        let plugin = make_plugin();
        let a = "devabcdef0123456789abcdef0123aaaa";
        let b = "devabcdef0123456789abcdef0123bbbb";

        post(&plugin, a, "shared-id", false).await;
        post(&plugin, b, "shared-id", false).await;
        post(&plugin, a, "shared-id", true).await;

        assert!(plugin.get_history(Some(a), usize::MAX).is_empty());
        assert_eq!(plugin.get_history(Some(b), usize::MAX).len(), 1);
    }

    /// The desktop can dismiss a phone notification. kdeconnect-kde's
    /// `dismissRequested` sends the cancel and then erases the local copy
    /// without waiting for the phone: "we won't receive a response if we are out
    /// of sync and this notification no longer exists"
    /// (plugins/notifications/notificationsplugin.cpp:140-151). This method is
    /// the local half of that.
    #[tokio::test]
    async fn test_dismiss_removes_from_history() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";

        post(&plugin, dev, "notif-a", false).await;
        post(&plugin, dev, "notif-b", false).await;

        assert!(
            plugin.dismiss(dev, "notif-a").await,
            "notif-a was in history"
        );

        let history = plugin.get_history(Some(dev), usize::MAX);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].id, "notif-b");
    }

    /// A desktop-initiated dismiss must produce the same event an inbound
    /// `isCancel` produces, so an SSE consumer drops the row the same way
    /// whichever side started it.
    #[tokio::test]
    async fn test_dismiss_broadcasts_a_cancel_event() {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = broadcaster.subscribe();
        let plugin = NotificationPlugin::new_without_desktop(broadcaster.clone());
        let dev = "devabcdef0123456789abcdef01234567";

        plugin
            .handle_packet(
                dev,
                Packet::new(
                    "kdeconnect.notification".to_string(),
                    serde_json::json!({ "id": "notif-x", "appName": "Signal", "title": "t", "text": "x" }),
                ),
            )
            .await
            .unwrap();
        let _posted = recv_event(&mut rx, "the posted notification event").await;

        plugin.dismiss(dev, "notif-x").await;

        match recv_event(&mut rx, "the dismiss event").await {
            PluginEvent::Notification {
                device_id,
                id,
                is_cancel,
                ..
            } => {
                assert_eq!(device_id, dev);
                assert_eq!(id, "notif-x");
                assert!(is_cancel);
            }
            _ => panic!("Wrong event type"),
        }
    }

    /// Out-of-sync is the normal case upstream calls out, so dismissing an id we
    /// no longer hold is not an error. It reports that nothing was removed and
    /// still announces the dismissal.
    #[tokio::test]
    async fn test_dismiss_unknown_id_reports_false() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        assert!(!plugin.dismiss(dev, "never-seen").await);
    }

    /// A dismiss names one notification on one device.
    #[tokio::test]
    async fn test_dismiss_is_scoped_to_its_device() {
        let plugin = make_plugin();
        let a = "devabcdef0123456789abcdef0123aaaa";
        let b = "devabcdef0123456789abcdef0123bbbb";

        post(&plugin, a, "shared-id", false).await;
        post(&plugin, b, "shared-id", false).await;

        assert!(plugin.dismiss(a, "shared-id").await);
        assert!(plugin.get_history(Some(a), usize::MAX).is_empty());
        assert_eq!(plugin.get_history(Some(b), usize::MAX).len(), 1);
    }

    // Desktop dedupe (the swaync duplicate storm, 2026-08-03): a re-synced
    // notification list must not re-post every popup.

    /// Unseen id → Post. An identical re-send suppresses only what is
    /// actually on screen; changed content replaces the popup we have.
    #[test]
    fn test_dedupe_track_post_suppress_replace() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig1 = content_signature("Signal", "Alice", "hi");
        let sig2 = content_signature("Signal", "Alice", "hi again");

        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig1),
            DesktopAction::Post,
            "first sight of an id must post"
        );
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig1),
            DesktopAction::Post,
            "an identical re-send of a notification that never appeared must post"
        );
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig2),
            DesktopAction::Post,
            "changed content must post when there is no server id to replace"
        );

        // Once a show lands, later replaces carry the real server id.
        plugin.dedupe_record_shown(dev, "n1", 42, sig2);
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig1),
            DesktopAction::Replace(42),
            "the replace must carry the posted notification's server id"
        );
        // The replace did not land: the content on screen is still sig2,
        // so the next identical re-send replaces again instead of
        // suppressing a popup the user never saw change.
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig1),
            DesktopAction::Replace(42),
            "a replace that did not land must be repeated, not suppressed"
        );
        // The replace landed: the new content is on screen.
        plugin.dedupe_record_shown(dev, "n1", 42, sig1);
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig1),
            DesktopAction::Suppress,
            "an identical re-send of a shown notification must suppress"
        );
    }

    /// The map is keyed per DEVICE, not per link: a re-sync after a link
    /// replace (same device, new connection) still suppresses, and a second
    /// device with the same notification id is independent.
    #[test]
    fn test_dedupe_is_per_device_and_link_agnostic() {
        let plugin = make_plugin();
        let dev_a = "devabcdef0123456789abcdef0123aaaa";
        let dev_b = "devabcdef0123456789abcdef0123bbbb";
        let sig = content_signature("Signal", "Alice", "hi");

        // First link: post. Second link (the replace): the plugin instance
        // and its map persist, so the re-send suppresses.
        assert_eq!(plugin.dedupe_track(dev_a, "n1", sig), DesktopAction::Post);
        plugin.dedupe_record_shown(dev_a, "n1", 42, sig);
        assert_eq!(
            plugin.dedupe_track(dev_a, "n1", sig),
            DesktopAction::Suppress,
            "a re-sync on a replacement link must still suppress"
        );
        assert_eq!(
            plugin.dedupe_track(dev_b, "n1", sig),
            DesktopAction::Post,
            "another device with the same notification id is independent"
        );
    }

    /// A phone-initiated cancel drops the dedupe entry (and asks for the
    /// popup to close), so a later identical notification posts fresh.
    #[tokio::test]
    async fn test_cancel_drops_dedupe_entry() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig = content_signature("Signal", "t", "x");

        post(&plugin, dev, "n1", false).await;
        assert_eq!(
            plugin.dedupe_size(),
            1,
            "the posted notification must be tracked"
        );

        post(&plugin, dev, "n1", true).await;
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig),
            DesktopAction::Post,
            "after a cancel the entry is gone: identical content posts fresh"
        );
    }

    /// A desktop-initiated dismiss drops the dedupe entry too.
    #[tokio::test]
    async fn test_dismiss_drops_dedupe_entry() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig = content_signature("Signal", "t", "x");

        post(&plugin, dev, "n1", false).await;
        assert!(plugin.dismiss(dev, "n1").await);
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig),
            DesktopAction::Post,
            "after a dismiss the entry is gone: identical content posts fresh"
        );
    }

    // =====================================================================
    // Reconnect dedupe shadow (audit 2026-09-02 §C re-dump finding).
    // Android re-sends its full active-notification list on every reconnect.
    // B4's `on_disconnected` empties the live dedupe map; without the
    // shadow, every re-send would `Post` and ~130 desktop popups would
    // fire per sleep/wake cycle (live: 720 pile by evening, 2026-09-03).
    // =====================================================================

    /// R1 — A re-send of the same notification after a disconnect must NOT
    /// post a new desktop popup. The live dedupe map is dropped at
    /// disconnect, but a shadow of recently-seen ids survives; the resync
    /// that follows must find them there. Pre-fix: `Post` (the defect).
    #[tokio::test]
    async fn test_reconnect_resend_suppressed_by_shadow() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig = content_signature("Signal", "Alice", "hi");

        assert_eq!(plugin.dedupe_track(dev, "n1", sig), DesktopAction::Post);
        // The popup was on screen, so the server gave us an id.
        plugin.dedupe_record_shown(dev, "n1", 42, sig);
        plugin.on_disconnected(dev).await;
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig),
            DesktopAction::Suppress,
            "a re-send after disconnect must be suppressed by the shadow"
        );
    }

    /// R2 — A disconnect-then-resend with CHANGED content must carry the
    /// saved server id from before the disconnect, so the freedesktop
    /// server replaces the existing popup rather than posting a duplicate.
    /// Pre-fix: `Post` (the live map is empty after disconnect).
    #[tokio::test]
    async fn test_reconnect_content_change_replaces_with_saved_server_id() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig1 = content_signature("Signal", "Alice", "hi");
        let sig2 = content_signature("Signal", "Alice", "hi again");

        assert_eq!(plugin.dedupe_track(dev, "n1", sig1), DesktopAction::Post);
        plugin.dedupe_record_shown(dev, "n1", 42, sig1);
        plugin.on_disconnected(dev).await;
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig2),
            DesktopAction::Replace(42),
            "content-changed re-send after disconnect must replace the saved popup"
        );
    }

    /// R3 — The shadow is per-device. A second device with the same
    /// notification id is independent; the shadow only suppresses the
    /// device that disconnected.
    #[tokio::test]
    async fn test_shadow_is_per_device() {
        let plugin = make_plugin();
        let dev_a = "devabcdef0123456789abcdef0123aaaa";
        let dev_b = "devabcdef0123456789abcdef0123bbbb";
        let sig = content_signature("Signal", "Alice", "hi");

        assert_eq!(plugin.dedupe_track(dev_a, "n1", sig), DesktopAction::Post);
        plugin.dedupe_record_shown(dev_a, "n1", 42, sig);
        plugin.on_disconnected(dev_a).await;

        // B's id is independent of A's shadow.
        assert_eq!(
            plugin.dedupe_track(dev_b, "n1", sig),
            DesktopAction::Post,
            "a different device's notification is independent"
        );
        // A's re-send still suppresses via A's shadow.
        assert_eq!(
            plugin.dedupe_track(dev_a, "n1", sig),
            DesktopAction::Suppress,
            "A's shadow still suppresses A's re-send"
        );
    }

    /// Companion — TTL is the self-heal guarantee. An expired shadow
    /// entry must NOT suppress; it must be removed when encountered.
    #[tokio::test]
    async fn test_shadow_entry_expires_after_ttl() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig = content_signature("Signal", "t", "x");

        assert_eq!(plugin.dedupe_track(dev, "n1", sig), DesktopAction::Post);
        plugin.on_disconnected(dev).await;

        // Seed an already-expired shadow entry directly.
        {
            let mut shadow = plugin
                .shown
                .shadow_map()
                .write()
                .unwrap_or_else(|e| e.into_inner());
            shadow.insert(
                (dev.to_string(), "n1".to_string()),
                ShadowEntry {
                    signature: sig,
                    replaces_id: 0,
                    restored: false,
                    buttons: None,
                    expires: std::time::Instant::now()
                        .checked_sub(std::time::Duration::from_secs(1))
                        .expect("monotonic now is well past 1s after epoch"),
                },
            );
        }

        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig),
            DesktopAction::Post,
            "expired shadow entries must not suppress"
        );
        assert_eq!(
            plugin.dedupe_shadow_size(),
            0,
            "the expired entry must be removed when encountered"
        );

        // An unexpired entry, by contrast, persists across a missed lookup.
        let mut shadow = plugin
            .shown
            .shadow_map()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        shadow.insert(
            (dev.to_string(), "n2".to_string()),
            ShadowEntry {
                signature: content_signature("Signal", "t", "y"),
                replaces_id: 7,
                restored: false,
                buttons: None,
                expires: std::time::Instant::now() + std::time::Duration::from_secs(3600),
            },
        );
        drop(shadow);
        assert_eq!(
            plugin.dedupe_shadow_size(),
            1,
            "an unexpired entry must remain in the shadow"
        );
    }

    /// Companion — A cancel after a post forgets the notification from
    /// both the live dedupe map AND the shadow. After a subsequent
    /// disconnect, the cancelled id posts fresh.
    #[tokio::test]
    async fn test_shadow_cancelled_ids_are_forgotten() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig = content_signature("Signal", "t", "x");

        assert_eq!(plugin.dedupe_track(dev, "n1", sig), DesktopAction::Post);
        plugin.dedupe_record_shown(dev, "n1", 99, sig);

        // Cancel drops both live dedupe and shadow.
        let replaces_id = plugin.dedupe_take(dev, "n1");
        assert_eq!(
            replaces_id,
            Some(99),
            "dedupe_take returns the saved server id"
        );

        // After cancel, the shadow must be empty for this id (even after
        // a disconnect, a cancelled id should NOT merge into shadow).
        plugin.on_disconnected(dev).await;

        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig),
            DesktopAction::Post,
            "cancelled ids must not be resurrected by the shadow"
        );
    }

    /// Companion — Same forget behavior via the dismiss() path (which
    /// also calls dedupe_take internally).
    #[tokio::test]
    async fn test_shadow_dismissed_ids_are_forgotten() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig = content_signature("Signal", "t", "x");

        post(&plugin, dev, "n1", false).await;
        assert!(plugin.dismiss(dev, "n1").await);
        plugin.on_disconnected(dev).await;

        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig),
            DesktopAction::Post,
            "dismissed ids must not be resurrected by the shadow"
        );
    }

    /// Companion — Merge, not replace. Disconnecting two devices
    /// independently keeps both shadows.
    #[tokio::test]
    async fn test_shadow_merge_across_disconnects() {
        let plugin = make_plugin();
        let dev_a = "devabcdef0123456789abcdef0123aaaa";
        let dev_b = "devabcdef0123456789abcdef0123bbbb";
        let sig = content_signature("Signal", "t", "x");

        assert_eq!(plugin.dedupe_track(dev_a, "n1", sig), DesktopAction::Post);
        assert_eq!(plugin.dedupe_track(dev_b, "n2", sig), DesktopAction::Post);
        plugin.dedupe_record_shown(dev_a, "n1", 42, sig);
        plugin.dedupe_record_shown(dev_b, "n2", 43, sig);

        plugin.on_disconnected(dev_a).await;
        plugin.on_disconnected(dev_b).await;

        assert_eq!(
            plugin.dedupe_track(dev_a, "n1", sig),
            DesktopAction::Suppress,
            "A's shadow persists across A's disconnect"
        );
        assert_eq!(
            plugin.dedupe_track(dev_b, "n2", sig),
            DesktopAction::Suppress,
            "B's shadow persists across B's disconnect"
        );
    }

    /// Companion — Merge, not replace, on a PARTIAL re-send between two
    /// disconnects. The shadow entry for an id not in the second cycle's
    /// re-send must persist.
    #[tokio::test]
    async fn test_shadow_partial_resend_keeps_unarrived_ids() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef0123aaaa";
        let sig1 = content_signature("Signal", "n1", "x");
        let sig2 = content_signature("Signal", "n2", "x");

        // First cycle: both ids arrive and are tracked.
        assert_eq!(plugin.dedupe_track(dev, "n1", sig1), DesktopAction::Post);
        assert_eq!(plugin.dedupe_track(dev, "n2", sig2), DesktopAction::Post);
        plugin.dedupe_record_shown(dev, "n1", 42, sig1);
        plugin.dedupe_record_shown(dev, "n2", 43, sig2);

        // Disconnect: both go into the shadow.
        plugin.on_disconnected(dev).await;

        // Second cycle: only n1 is re-sent (phone's local cache dropped n2).
        // Simulate the live-map miss path by re-tracking only n1.
        assert_eq!(
            plugin.dedupe_track(dev, "n1", sig1),
            DesktopAction::Suppress,
            "n1's re-send is suppressed by its shadow entry"
        );

        // Disconnect again: n1's shadow entry is refreshed with a fresh TTL.
        plugin.on_disconnected(dev).await;

        // n2 must still be suppressed — its shadow entry was never overwritten.
        assert_eq!(
            plugin.dedupe_track(dev, "n2", sig2),
            DesktopAction::Suppress,
            "n2 was not in the second cycle but is still in the shadow"
        );
    }
}

// =====================================================================
// Shown-notification memory across restarts. Android re-sends its whole
// notification list on every reconnect, so a daemon restart used to pop
// every notification the phone was still holding. The memory is saved to
// a file and restored on the next start.
// =====================================================================

#[cfg(test)]
mod shown_memory_persistence_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]

    use super::*;

    const DEV: &str = "devabcdef0123456789abcdef0123aaaa";

    fn make_plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    /// The content signature of a notification with the given body.
    fn sig(text: &str) -> u64 {
        content_signature("Signal", "t", text)
    }

    /// Show n1 (as if the desktop post landed) and save the memory.
    async fn show_and_save(path: &std::path::Path, id: &str, text: &str) {
        let plugin = make_plugin().with_shown_memory(Some(path.to_path_buf()));
        assert_eq!(plugin.dedupe_track(DEV, id, sig(text)), DesktopAction::Post);
        plugin.dedupe_record_shown(DEV, id, 7, sig(text));
        plugin.on_disconnected(DEV).await;
    }

    /// The whole point: after a restart, an identical re-send of a
    /// notification we already showed pops nothing.
    #[tokio::test]
    async fn test_shown_notification_is_suppressed_after_a_restart() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        show_and_save(&path, "n1", "a").await;

        let plugin_b = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "a re-send of a notification shown before the restart must pop nothing"
        );
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("b")),
            DesktopAction::Post,
            "changed content must post, not replace: the popup id was not saved"
        );
    }

    /// A notification whose post never landed was never seen, so it must
    /// not be remembered as shown.
    #[tokio::test]
    async fn test_a_post_that_never_appeared_is_not_saved() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        let plugin_a = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_a.dedupe_track(DEV, "n2", sig("a")),
            DesktopAction::Post
        );
        // No `record_shown`: the desktop post never landed.
        plugin_a.on_disconnected(DEV).await;

        let plugin_b = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n2", sig("a")),
            DesktopAction::Post,
            "a notification that never appeared must not be remembered as shown"
        );
    }

    /// A restored entry must be remembered again on the next save, or the
    /// second restart pops everything a second time.
    #[tokio::test]
    async fn test_a_restored_entry_survives_a_second_restart() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        show_and_save(&path, "n1", "a").await;

        let plugin_b = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "the first restart must suppress the re-send"
        );
        plugin_b.on_disconnected(DEV).await;

        let plugin_c = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_c.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "the remembered notification must survive a second restart"
        );
    }

    /// A restored popup id is not used until the dismissal watch sees its
    /// server still running (no watch runs here), so a cancel for a
    /// restored notification has nothing to close — and must not panic. The cancel
    /// does forget the notification, so an identical re-send posts again.
    #[tokio::test]
    async fn test_cancel_of_a_restored_notification_has_no_popup_to_close() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        show_and_save(&path, "n1", "a").await;

        let plugin_b = make_plugin().with_shown_memory(Some(path.clone()));
        // The re-send is suppressed, and the entry is live now: it is the
        // memory of what is on screen.
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "the restored notification must suppress"
        );

        // The cancel path with a restored entry: nothing to close, and no
        // panic on the way.
        let cancel = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({ "id": "n1", "isCancel": true }),
        );
        plugin_b
            .handle_packet(DEV, cancel)
            .await
            .expect("the cancel must not fail");

        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "the cancel forgot the notification: an identical re-send posts again"
        );
    }

    /// The saved file must not carry what the notification said.
    #[tokio::test]
    async fn test_the_saved_memory_holds_no_notification_content() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        let plugin = make_plugin().with_shown_memory(Some(path.clone()));
        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "n1",
                "appName": "Signal",
                "title": "SecretTitle",
                "text": "SecretText"
            }),
        );
        plugin
            .handle_packet(DEV, packet)
            .await
            .expect("the notification must be handled");
        plugin.dedupe_record_shown(
            DEV,
            "n1",
            7,
            content_signature("Signal", "SecretTitle", "SecretText"),
        );
        plugin.on_disconnected(DEV).await;

        let bytes = std::fs::read(&path).expect("the memory must be saved");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("SecretTitle"),
            "the saved memory must not carry the title: {text}"
        );
        assert!(
            !text.contains("SecretText"),
            "the saved memory must not carry the text: {text}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the saved memory must be owner-only");
        }
    }

    /// A file that claims an entry lives far longer than any entry can
    /// is not believable — but it is not garbage either: the clock may
    /// have stepped back between the save and the load. Clamp the entry
    /// to the shadow TTL instead of dropping it: the memory survives, and
    /// the expiry cannot overflow the monotonic clock.
    #[tokio::test]
    async fn test_an_implausible_expiry_is_clamped_not_skipped() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let now = jiff::Timestamp::now().as_second().max(0) as u64;
        let ttl = shown_memory::DEDUPE_SHADOW_TTL.as_secs();
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                server: None,
                entries: vec![
                    shown_store::ShownFileEntry {
                        device_id: DEV.to_string(),
                        id: "far".to_string(),
                        signature: sig("far"),
                        expires_unix: now + ttl + 3600,
                        popup_id: 0,
                    },
                    shown_store::ShownFileEntry {
                        device_id: DEV.to_string(),
                        id: "near".to_string(),
                        signature: sig("near"),
                        expires_unix: now + 600,
                        popup_id: 0,
                    },
                ],
            },
        )
        .expect("write");

        let plugin = make_plugin().with_shown_memory(Some(path));
        assert_eq!(
            plugin.dedupe_shadow_size(),
            2,
            "both entries must load: a clock that stepped back must not drop the memory"
        );
        assert_eq!(
            plugin.dedupe_track(DEV, "far", sig("far")),
            DesktopAction::Suppress,
            "the clamped entry must still suppress"
        );
        assert_eq!(
            plugin.dedupe_track(DEV, "near", sig("near")),
            DesktopAction::Suppress,
            "the valid entry must load"
        );
    }

    /// An expiry at the end of time must not overflow the monotonic clock
    /// when it becomes a remaining duration.
    #[tokio::test]
    async fn test_an_expiry_at_the_end_of_time_is_clamped() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        shown_store::write_shown_file(
            &path,
            &shown_store::ShownFile {
                version: shown_store::SHOWN_FILE_VERSION,
                server: None,
                entries: vec![shown_store::ShownFileEntry {
                    device_id: DEV.to_string(),
                    id: "max".to_string(),
                    signature: sig("max"),
                    expires_unix: u64::MAX,
                    popup_id: 0,
                }],
            },
        )
        .expect("write");

        let plugin = make_plugin().with_shown_memory(Some(path));
        assert_eq!(
            plugin.dedupe_shadow_size(),
            1,
            "the entry must load, clamped to the shadow TTL"
        );
        assert_eq!(
            plugin.dedupe_track(DEV, "max", sig("max")),
            DesktopAction::Suppress,
            "the clamped entry must still suppress"
        );
    }

    /// A graceful restart while the device is still connected: the daemon
    /// saves the memory at shutdown, with no disconnect, and the next
    /// start suppresses the re-send. Every change (a popup, a cancel, a
    /// dismiss, a disconnect) already saves as it happens, so the
    /// shutdown save is a final flush; this test pins what a restart
    /// restores: the shown entry, not the cancelled one, not the one
    /// whose post never appeared.
    #[tokio::test]
    async fn test_a_graceful_restart_while_connected_keeps_the_memory() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        let plugin_a = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_a.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Post
        );
        plugin_a.dedupe_record_shown(DEV, "n1", 7, sig("a"));
        assert_eq!(
            plugin_a.dedupe_track(DEV, "n2", sig("b")),
            DesktopAction::Post
        );
        plugin_a.dedupe_record_shown(DEV, "n2", 8, sig("b"));
        // The phone cancels n2: the cancel is saved at once.
        assert_eq!(plugin_a.dedupe_take(DEV, "n2"), Some(8));
        // n3's post never appeared: there is nothing to remember.
        assert_eq!(
            plugin_a.dedupe_track(DEV, "n3", sig("c")),
            DesktopAction::Post
        );
        // The daemon shuts down here: no disconnect, just the save.
        plugin_a.save_shown_memory();

        let plugin_b = make_plugin().with_shown_memory(Some(path));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "a graceful restart must not pop what was already on screen"
        );
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n2", sig("b")),
            DesktopAction::Post,
            "a cancelled notification must not be restored as shown"
        );
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n3", sig("c")),
            DesktopAction::Post,
            "a post that never appeared must not be saved as shown"
        );
    }

    /// A daemon that dies without a shutdown (a crash, a SIGKILL) must
    /// not pop what was already on screen either: each popup that lands
    /// is saved at once.
    #[tokio::test]
    async fn test_a_crash_after_a_post_keeps_the_memory() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        let plugin_a = make_plugin().with_shown_memory(Some(path.clone()));
        assert_eq!(
            plugin_a.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Post
        );
        plugin_a.dedupe_record_shown(DEV, "n1", 7, sig("a"));
        // The daemon dies here: no disconnect, no shutdown save.
        drop(plugin_a);

        let plugin_b = make_plugin().with_shown_memory(Some(path));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Suppress,
            "a popup that landed must be remembered without a shutdown"
        );
    }

    /// A cancel from the phone must reach the file at once: a daemon that
    /// dies before the next save must not restore the cancelled entry and
    /// suppress an identical re-send with nothing on screen.
    #[tokio::test]
    async fn test_a_crash_after_a_cancel_keeps_the_cancel() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        let plugin_a = make_plugin().with_shown_memory(Some(path.clone()));
        plugin_a.dedupe_track(DEV, "n1", sig("a"));
        plugin_a.dedupe_record_shown(DEV, "n1", 7, sig("a"));
        assert_eq!(plugin_a.dedupe_take(DEV, "n1"), Some(7));
        // The daemon dies here: no disconnect, no shutdown save.
        drop(plugin_a);

        let plugin_b = make_plugin().with_shown_memory(Some(path));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "a cancelled notification must not be restored as shown"
        );
    }

    /// The same for our own dismiss: the popup is gone, and a daemon that
    /// dies right after must not restore it as shown.
    #[tokio::test]
    async fn test_a_crash_after_a_dismiss_keeps_the_dismiss() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");

        let plugin_a = make_plugin().with_shown_memory(Some(path.clone()));
        plugin_a.dedupe_track(DEV, "n1", sig("a"));
        plugin_a.dedupe_record_shown(DEV, "n1", 7, sig("a"));
        plugin_a.dismiss(DEV, "n1").await;
        // The daemon dies here: no disconnect, no shutdown save.
        drop(plugin_a);

        let plugin_b = make_plugin().with_shown_memory(Some(path));
        assert_eq!(
            plugin_b.dedupe_track(DEV, "n1", sig("a")),
            DesktopAction::Post,
            "a dismissed notification must not be restored as shown"
        );
    }

    /// Without a path there is nowhere to save: the memory stays in RAM.
    #[tokio::test]
    async fn test_without_a_path_nothing_is_saved() {
        let plugin = make_plugin();
        assert!(
            plugin.shown.save().is_ok(),
            "saving without a path must be a no-op, not a failure"
        );
        plugin.shown.load();
        assert_eq!(plugin.dedupe_size(), 0, "nothing was remembered");
    }
}

#[cfg(test)]
mod task_1_4_icon_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]

    use super::*;

    fn fixture(name: &str) -> Packet {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/notification")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).expect("read notification fixture"))
            .expect("parse notification fixture")
    }

    #[tokio::test]
    async fn test_icon_hash_is_exposed_even_when_payload_is_not_available() {
        let plugin = NotificationPlugin::new_without_desktop(Arc::new(
            PluginEventBroadcaster::new(16, "plugin"),
        ));
        let dev = "devabcdef0123456789abcdef01234567";
        plugin
            .handle_packet(dev, fixture("full_with_icon_actions_reply.json"))
            .await
            .unwrap();

        let entry = plugin
            .get_history(Some(dev), usize::MAX)
            .into_iter()
            .next()
            .expect("notification stored");
        assert_eq!(
            entry.icon_hash.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert!(
            entry.icon_url.is_none(),
            "no payload cache means no API URL"
        );
    }

    #[test]
    fn test_icon_cache_enforces_per_device_cap() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let plugin = NotificationPlugin::new_without_desktop(Arc::new(
            PluginEventBroadcaster::new(16, "plugin"),
        ))
        .with_test_icon_store(temp.path().to_path_buf(), 2);
        let dev = "devabcdef0123456789abcdef01234567";
        let first = "0123456789abcdef0123456789abcdef";
        let second = "11111111111111111111111111111111";
        let third = "22222222222222222222222222222222";

        plugin.store_test_icon(dev, first, b"png-1");
        plugin.store_test_icon(dev, second, b"png-2");
        plugin.store_test_icon(dev, third, b"png-3");

        assert!(
            plugin.icon_path(dev, first).is_none(),
            "oldest icon evicted"
        );
        assert!(plugin.icon_path(dev, second).is_some());
        assert!(plugin.icon_path(dev, third).is_some());
    }
}

#[cfg(test)]
mod task_1_4_state_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]

    use super::*;

    fn fixture(name: &str) -> Packet {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/notification")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).expect("read notification fixture"))
            .expect("parse notification fixture")
    }

    fn plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    #[tokio::test]
    async fn test_initial_sync_fixture_is_idempotent() {
        let plugin = plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let packet = fixture("full_with_icon_actions_reply.json");

        plugin.handle_packet(dev, packet.clone()).await.unwrap();
        plugin.handle_packet(dev, packet).await.unwrap();

        let history = plugin.get_history(Some(dev), usize::MAX);
        assert_eq!(
            history.len(),
            1,
            "a repeated full-sync item replaces by key"
        );
        assert_eq!(
            history[0].actions.as_deref(),
            Some(&["Mark as read".to_string(), "Mute".to_string()][..])
        );
        assert_eq!(
            history[0].reply_id.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
    }

    #[tokio::test]
    async fn test_replacement_fixture_updates_actions_and_reply_identity_in_place() {
        let plugin = plugin();
        let dev = "devabcdef0123456789abcdef01234567";

        plugin
            .handle_packet(dev, fixture("full_with_icon_actions_reply.json"))
            .await
            .unwrap();
        plugin
            .handle_packet(dev, fixture("replacement.json"))
            .await
            .unwrap();

        let history = plugin.get_history(Some(dev), usize::MAX);
        assert_eq!(history.len(), 1, "same phone key must update, not append");
        assert_eq!(history[0].text, "made it");
        assert_eq!(
            history[0].actions.as_deref(),
            Some(&["Mark as read".to_string()][..])
        );
        assert_eq!(
            plugin
                .reply_handle(dev, "0|org.thoughtcrime.securesms|42|null|10123")
                .as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
            "reply-by-notification-id must route through the replacement's current phone handle"
        );
    }
}

// =====================================================================
// Dedup map bound (P2 — codex-security-scan-2026-08-20):
// the desktop dedupe map must not grow without bound when a paired peer
// sends notifications with unique ids. Eviction from history must remove
// the corresponding (device_id, id) dedupe key. The bound is the same as
// history size, because every dedupe entry corresponds to a history entry
// in normal operation (see critique in FINDINGS.md for the edge cases).
// =====================================================================

#[cfg(test)]
mod dedupe_bound_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn make_plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    /// A paired peer sending more than MAX_NOTIFICATION_HISTORY unique-id
    /// notifications must not grow the dedupe map past the history bound.
    /// Pre-fix, the map grew linearly with the unique-id count while
    /// history stayed capped at 100 (memory exhaustion: remote).
    #[tokio::test]
    async fn test_dedupe_map_stays_bounded_under_unique_id_flood() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let total = MAX_NOTIFICATION_HISTORY * 5;

        for i in 0..total {
            let packet = Packet::new(
                "kdeconnect.notification".to_string(),
                serde_json::json!({
                    "id": format!("notif-{}", i),
                    "appName": "TestApp",
                    "title": format!("Notification {}", i),
                    "text": "Body"
                }),
            );
            plugin
                .handle_packet(dev, packet)
                .await
                .expect("Value expected to be present");
        }

        assert_eq!(
            plugin.dedupe_size(),
            MAX_NOTIFICATION_HISTORY,
            "dedupe map must be bounded by the history cap"
        );
        assert_eq!(
            plugin.get_history(Some(dev), usize::MAX).len(),
            MAX_NOTIFICATION_HISTORY,
            "history must be at its cap"
        );
    }

    /// When history evicts an entry, the corresponding dedupe key must be
    /// removed. Probe: re-send an evicted id with the same signature —
    /// the dedupe map has no entry, so the action is `Post`, not
    /// `Suppress`. Pre-fix, the dedupe map retained the evicted key and
    /// the re-send was (wrongly) suppressed.
    #[tokio::test]
    async fn test_history_eviction_removes_dedupe_key() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let sig = content_signature("TestApp", "Title", "Body");

        // First MAX_NOTIFICATION_HISTORY notifications, then push more so
        // the earliest ids are evicted from history.
        let total = MAX_NOTIFICATION_HISTORY + 50;
        for i in 0..total {
            let packet = Packet::new(
                "kdeconnect.notification".to_string(),
                serde_json::json!({
                    "id": format!("notif-{}", i),
                    "appName": "TestApp",
                    "title": "Title",
                    "text": "Body"
                }),
            );
            plugin
                .handle_packet(dev, packet)
                .await
                .expect("Value expected to be present");
        }

        // The first id was evicted from history (history holds
        // notif-50..notif-149). Its dedupe entry must be gone too.
        let tracked = plugin.dedupe_size();
        assert_eq!(
            tracked, MAX_NOTIFICATION_HISTORY,
            "the dedupe map holds one key per history entry"
        );
        assert_eq!(
            plugin.dedupe_track(dev, "notif-0", sig),
            DesktopAction::Post,
            "an id evicted from history must not be in the dedupe map"
        );
        assert_eq!(
            plugin.dedupe_size(),
            tracked + 1,
            "the re-sent evicted id must have created a fresh dedupe entry"
        );
        // A still-present id (within the history window) is still tracked:
        // re-sending it re-uses its entry instead of creating one. (The
        // action is `Post` either way — this plugin has no desktop, so
        // nothing was ever shown and nothing is suppressed.)
        assert_eq!(
            plugin.dedupe_track(dev, "notif-149", sig),
            DesktopAction::Post,
            "a still-present id was never shown, so it posts again"
        );
        assert_eq!(
            plugin.dedupe_size(),
            tracked + 1,
            "a still-present id must still be in the dedupe map"
        );
    }

    /// The cancellation path (`dedupe_take`) must continue to drop its
    /// key. The existing `test_cancel_drops_dedupe_entry` covers the
    /// behavior; this one also asserts the map shrinks by one.
    #[tokio::test]
    async fn test_cancel_removes_dedupe_key_from_map() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";

        let packet = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({
                "id": "to-cancel",
                "appName": "Signal",
                "title": "t",
                "text": "x"
            }),
        );
        plugin.handle_packet(dev, packet).await.unwrap();
        assert_eq!(plugin.dedupe_size(), 1, "the post inserted one dedupe key");

        let cancel = Packet::new(
            "kdeconnect.notification".to_string(),
            serde_json::json!({ "id": "to-cancel", "isCancel": true }),
        );
        plugin.handle_packet(dev, cancel).await.unwrap();
        assert_eq!(
            plugin.dedupe_size(),
            0,
            "cancellation must drop the dedupe key it names"
        );
    }

    /// Audit 2026-09-02 §C re-dump finding: the disconnect-surviving shadow
    /// must also stay bounded. The cap is per device
    /// (`SHADOW_CAP_PER_DEVICE`), and it holds across disconnects — a peer
    /// that reconnects with a fresh pile of ids must not grow the shadow
    /// (and so the saved file) without bound. Pre-fix, the shadow was
    /// unbounded across disconnects.
    ///
    /// Nothing here ever reached the desktop (the test plugin has no
    /// desktop), so nothing was on screen: the shadow must stay empty,
    /// and the live map must be cleared.
    #[tokio::test]
    async fn test_shadow_map_stays_bounded_under_unique_id_flood() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let total = MAX_NOTIFICATION_HISTORY * 5;

        for i in 0..total {
            let packet = Packet::new(
                "kdeconnect.notification".to_string(),
                serde_json::json!({
                    "id": format!("notif-{}", i),
                    "appName": "TestApp",
                    "title": format!("Notification {}", i),
                    "text": "Body"
                }),
            );
            plugin
                .handle_packet(dev, packet)
                .await
                .expect("Value expected to be present");
        }

        // Pre-disconnect: shadow empty (no disconnect yet, no merge).
        // Nothing was shown, so the history eviction shelves nothing.
        assert_eq!(
            plugin.dedupe_shadow_size(),
            0,
            "no merge happens without a disconnect"
        );

        plugin.on_disconnected(dev).await;

        assert_eq!(
            plugin.dedupe_shadow_size(),
            0,
            "only what was on screen enters the shadow, and nothing was"
        );
        assert_eq!(
            plugin.dedupe_size(),
            0,
            "live dedupe must be cleared for the device after disconnect"
        );
    }

    /// The history cap bounds what the API serves, not what was on
    /// screen: an id the phone re-sends after the eviction must still
    /// suppress. Pre-fix, the evicted entry vanished and the re-send
    /// posted a second popup.
    #[tokio::test]
    async fn test_an_evicted_shown_id_still_suppresses() {
        let plugin = make_plugin();
        let dev = "devabcdef0123456789abcdef01234567";
        let sig = content_signature("TestApp", "Title", "Body");

        for i in 0..(MAX_NOTIFICATION_HISTORY + 50) {
            let id = format!("notif-{i}");
            let packet = Packet::new(
                "kdeconnect.notification".to_string(),
                serde_json::json!({
                    "id": id,
                    "appName": "TestApp",
                    "title": "Title",
                    "text": "Body"
                }),
            );
            plugin
                .handle_packet(dev, packet)
                .await
                .expect("Value expected to be present");
            // The popup was on screen, so the server gave us an id.
            plugin.dedupe_record_shown(dev, &format!("notif-{i}"), 42, sig);
        }

        // notif-0 was evicted from the history; it was on screen, so its
        // re-send must not pop a second time.
        assert_eq!(
            plugin.dedupe_track(dev, "notif-0", sig),
            DesktopAction::Suppress,
            "an id evicted from the history must still suppress: it was on screen"
        );
    }
}

// =====================================================================
// Task #171 part D — the desktop post must not be gated on
// DISPLAY/WAYLAND_DISPLAY, and a failing notification server must not
// flood the journal.
// =====================================================================

#[cfg(test)]
mod task_171_desktop_show_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// The DISPLAY/WAYLAND_DISPLAY gate (issue #91) silenced every
    /// desktop notification on a host whose environment did not carry
    /// the display variables — a systemd user unit, or a Wayland
    /// session whose env was not inherited. The post goes to the
    /// session bus, not to the display env, so the gate told the truth
    /// about nothing: `show_desktop` alone decides, and a suppressed
    /// re-send stays suppressed.
    #[test]
    fn test_should_show_gates_only_on_the_desktop_flag_and_suppression() {
        assert!(
            should_show(true, DesktopAction::Post, false),
            "a first-sight notification posts when desktop posting is on"
        );
        assert!(
            should_show(true, DesktopAction::Replace(7), false),
            "a changed re-send replaces when desktop posting is on"
        );
        assert!(
            !should_show(true, DesktopAction::Suppress, false),
            "an identical re-send never reaches the desktop"
        );
        assert!(
            !should_show(false, DesktopAction::Post, false),
            "desktop posting turned off posts nothing"
        );
        assert!(
            !should_show(false, DesktopAction::Replace(7), false),
            "desktop posting turned off replaces nothing"
        );
        assert!(
            !should_show(false, DesktopAction::Suppress, false),
            "desktop posting turned off suppresses trivially"
        );
        assert!(
            !should_show(true, DesktopAction::Post, true),
            "a silent one gets no popup"
        );
        assert!(
            should_show(true, DesktopAction::Replace(7), true),
            "but the popup there is gets its news"
        );
    }

    /// The notification server being down must not fill the journal
    /// with one WARN per notification. The first failure warns; the
    /// next ones are debug until a post succeeds again.
    #[test]
    fn test_desktop_failure_log_warns_once_then_debugs_until_a_success() {
        let log = DesktopFailureLog {
            warned: AtomicBool::new(false),
        };

        assert_eq!(
            log.on_failure(),
            tracing::Level::WARN,
            "the first failure is the interesting one"
        );
        assert_eq!(
            log.on_failure(),
            tracing::Level::DEBUG,
            "a repeat failure is the same story, only louder"
        );

        log.on_success();

        assert_eq!(
            log.on_failure(),
            tracing::Level::WARN,
            "a success resets the latch, so the next failure warns again"
        );
    }
}
