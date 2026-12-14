//! SFTP plugin
//!
//! Single Responsibility: Handle SFTP (SSH Filesystem) browsing of remote
//! device storage, and mount that storage locally via `sshfs`.
//!
//! Protocol:
//! - Outgoing: kdeconnect.sftp.request { "startBrowsing": true }
//! - Incoming: kdeconnect.sftp { ip, port, user, password, path, multiPaths, pathNames }
//!
//! The Android device runs an SFTP server. We request browsing, receive
//! the connection credentials, keep them per device, and (on demand) mount
//! the device's filesystem under `<data_dir>/mounts/sftp-<device_id>`.
//! Mounting is the desktop side's responsibility: see `mounter.rs` for
//! the subprocess boundary and `plugins/sftp/sftpplugin.cpp` (kdeconnect-kde
//! @ f5ed3ed8) for the upstream state-machine shape.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::alerts::Occasion;
use crate::device::DeviceRegistry;
use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::plugins::sftp::mounter::{MountOutcome, MountRequest, Mounter, UnmountOutcome};
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};

use super::desktop_popup::DesktopPopups;
use super::plugin::Plugin;
use super::share::{UrlOpener, XdgOpenUrlOpener};
use super::tool::{Tool, ToolParameter};
use mounts::Mounts;

/// Wall-clock budget for one sshfs mount attempt or fusermount unmount,
/// waited on from async code (see `mount_via_mounter`/`unmount_via_mounter`).
/// Mirrors kdeconnect-kde's own `mounter.cpp:32` 10s wait-for-result
/// timeout.
const MOUNT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a device that was asked for its files has to answer. One that
/// shows a question first may be in a pocket.
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// What came of asking a device for its files, or why nothing did.
type Answer = std::result::Result<MountStatus, String>;

mod by_name;
pub mod mounter;
mod mounts;
pub mod side_panel;

pub use by_name::Folder;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpConnectionInfo {
    pub ip: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub path: String,
    pub multi_paths: Vec<String>,
    pub path_names: Vec<String>,
}

/// `Debug` is hand-rolled to redact the password. The derived form would
/// include the plaintext (sftp.rs:26-36 prior to this lane) and a single
/// `{:?}` in a log line would leak the credential — pinned by
/// `sftp_connection_info_debug_redacts_password` in this module's tests.
impl fmt::Debug for SftpConnectionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SftpConnectionInfo")
            .field("ip", &self.ip)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"***redacted***")
            .field("path", &self.path)
            .field("multi_paths", &self.multi_paths)
            .field("path_names", &self.path_names)
            .finish()
    }
}

/// Per-device mount lifecycle. Mirrors the upstream QSignal set
/// (kdeconnect-kde mounter.cpp:29-30, 121-123, 139-160, 153-164): we model
/// the same "mounting → mounted | failed" progression the user sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountState {
    Unmounted,
    Mounting,
    Mounted,
    /// Last mount attempt failed; the message is short (≤ 512 chars) and
    /// never contains the password.
    Failed(String),
}

/// What the API returns for a device's mount point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountStatus {
    pub state: MountState,
    pub mount_point: Option<PathBuf>,
}

/// The plugin keeps credentials AND a per-device mount table. The mounter
/// itself is stateless — see `mounter.rs` for why.
pub struct SftpPlugin {
    connections: Arc<RwLock<HashMap<String, SftpConnectionInfo>>>,
    mounts: Arc<Mounts>,
    data_dir: PathBuf,
    mounter: Arc<Mounter>,
    plugin_events: Arc<PluginEventBroadcaster>,
    /// Source of the authenticated link's peer address — the ONLY address
    /// sshfs is ever pointed at (kdeconnect-kde mounter.cpp:81-94). `None`
    /// only in test constructions; production wires it in loader.rs.
    connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    /// Bound on `mount_via_mounter`/`unmount_via_mounter`'s wait for the
    /// blocking-pool task. Defaults to `MOUNT_TIMEOUT`; overridden only by
    /// the test-only `with_mount_timeout` so a timeout test doesn't need
    /// to sleep for the real 10s production budget.
    mount_timeout: std::time::Duration,
    /// Per-device lock serializing the disconnect cleanup and a
    /// replacement mount: both operate on the same `sftp-<device>` path
    /// (PR #40 review). One entry per device id, created on first use.
    mount_locks: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Devices whose next login is to be mounted: their files were asked
    /// for, or their server stopped while it was mounted. With them, who
    /// waits for that.
    mount_next: std::sync::Mutex<HashMap<String, Awaited>>,
    answer_timeout: std::time::Duration,
    popups: Arc<DesktopPopups>,
    devices: Option<Arc<DeviceRegistry>>,
    device_settings: Arc<super::DeviceSettingsStore>,
    opener: Arc<dyn UrlOpener>,
}

impl Default for SftpPlugin {
    fn default() -> Self {
        Self::new()
    }
}

/// What an unmount does when a program still has the mount open.
#[derive(Clone, Copy)]
enum IfBusy {
    /// Fail: the user asked, and can close the program.
    Fail,
    /// Detach: the phone is gone, and its mount must not stay behind.
    Detach,
}

/// A login that will be mounted when it comes.
#[derive(Default)]
struct Awaited {
    /// When the device was asked for it last.
    asked: Option<std::time::Instant>,
    by: Vec<tokio::sync::oneshot::Sender<Answer>>,
}

/// Whether `folder` is a folder, and one of ours or inside the mount: where
/// a link leads is up to the device.
async fn leads_into(folder: &std::path::Path, mount_point: &std::path::Path) -> bool {
    let is_link = tokio::fs::symlink_metadata(folder)
        .await
        .is_ok_and(|about| about.is_symlink());
    let inside = !is_link
        || match (
            tokio::fs::canonicalize(folder).await,
            tokio::fs::canonicalize(mount_point).await,
        ) {
            (Ok(folder), Ok(mount_point)) => folder.starts_with(mount_point),
            _ => false,
        };
    inside
        && tokio::fs::metadata(folder)
            .await
            .is_ok_and(|about| about.is_dir())
}

impl SftpPlugin {
    pub fn new() -> Self {
        // Fall back to an inert data dir + the real system mounter.
        // Production paths construct via `with_events_and_data_dir` (or
        // `with_mounter` in tests).
        Self::with_mounter(
            Arc::new(PluginEventBroadcaster::new(16, "plugin")),
            std::env::temp_dir().join("rust-connect-sftp-fallback"),
            Arc::new(mounter::SystemCommandRunner::new()),
        )
    }

    pub fn with_events(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self::with_mounter(
            plugin_events,
            std::env::temp_dir().join("rust-connect-sftp-fallback"),
            Arc::new(mounter::SystemCommandRunner::new()),
        )
    }

    /// Production constructor: events + data dir + real system mounter.
    pub fn with_events_and_data_dir(
        plugin_events: Arc<PluginEventBroadcaster>,
        data_dir: PathBuf,
    ) -> Self {
        Self::with_mounter(
            plugin_events,
            data_dir,
            Arc::new(mounter::SystemCommandRunner::new()),
        )
        .in_the_session()
    }

    /// The folders named after the devices go where the session keeps what
    /// ends with it.
    fn in_the_session(mut self) -> Self {
        let session = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty());
        if let Some(dir) = session.filter(|_| !cfg!(any(test, feature = "test-helpers"))) {
            let root = PathBuf::from(dir).join("rust-connect/devices");
            self.mounts = Arc::new(Mounts::new(self.data_dir.clone(), root));
        }
        self
    }

    pub fn with_popups(mut self, popups: Arc<DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }

    /// The devices, for their names.
    pub fn with_devices(mut self, devices: Arc<DeviceRegistry>) -> Self {
        self.devices = Some(devices);
        self
    }

    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
        self
    }

    /// Replace what opens folders.
    pub fn with_url_opener(mut self, opener: Arc<dyn UrlOpener>) -> Self {
        self.opener = opener;
        self
    }

    /// Test seam: every input is injectable.
    pub fn with_mounter(
        plugin_events: Arc<PluginEventBroadcaster>,
        data_dir: PathBuf,
        runner: Arc<dyn mounter::CommandRunner>,
    ) -> Self {
        let mounter_inst = Mounter::new(runner);
        let mounts = Mounts::new(data_dir.clone(), data_dir.join("devices"));
        Self {
            connections: Arc::new(RwLock::new(HashMap::new())),
            mounts: Arc::new(mounts),
            data_dir,
            mounter: Arc::new(mounter_inst),
            plugin_events,
            connection_manager: None,
            mount_timeout: MOUNT_TIMEOUT,
            mount_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            mount_next: Default::default(),
            answer_timeout: ANSWER_TIMEOUT,
            popups: Default::default(),
            devices: None,
            device_settings: Default::default(),
            opener: Arc::new(XdgOpenUrlOpener),
        }
    }

    /// Test-only override of `mount_timeout` — lets a timeout test use a
    /// short bound instead of sleeping for the real production budget.
    #[cfg(test)]
    fn with_mount_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.mount_timeout = timeout;
        self
    }

    /// Wire the connection manager so the sshfs target is the address of
    /// the TLS link the credentials arrived on, never the packet's `ip`.
    pub fn with_connection_manager(
        mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        self.connection_manager = Some(connection_manager);
        self
    }

    /// Plant credentials as if they had arrived on a live link. Test-only:
    /// production credentials enter through `handle_packet`, which binds
    /// the sshfs target to the authenticated link's address and validates
    /// the peer-supplied fields (2026-09-02 audit, B1).
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn plant_connection_for_test(&self, device_id: &str, info: SftpConnectionInfo) {
        if let Ok(mut connections) = self.connections.write() {
            connections.insert(device_id.to_string(), info);
        }
    }

    /// Test seam: the device's files are mounted, as far as we know.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn plant_mount_for_test(&self, device_id: &str) {
        self.set_mount_state(device_id, MountState::Mounted);
    }

    pub fn get_connection(&self, device_id: &str) -> Option<SftpConnectionInfo> {
        read_login(&self.connections, device_id)
    }

    /// Read-only view of the mount table for a device.
    pub fn get_mount_status(&self, device_id: &str) -> MountStatus {
        let mount_point = mount_point_for(&self.data_dir, device_id);
        let state = self.mounts.state(device_id);
        match state {
            Some(MountState::Mounted) | Some(MountState::Mounting) => MountStatus {
                state: state.expect("matched just above"),
                mount_point: Some(mount_point),
            },
            Some(MountState::Failed(_)) => MountStatus {
                state: state.expect("matched just above"),
                mount_point: Some(mount_point),
            },
            _ => MountStatus {
                state: MountState::Unmounted,
                mount_point: None,
            },
        }
    }

    /// Server-determined mount point. The UI never gets to choose —
    /// a fixed shape under data_dir keeps the cleanup paths trivial.
    pub fn mount_point(&self, device_id: &str) -> PathBuf {
        mount_point_for(&self.data_dir, device_id)
    }

    pub fn request_sftp(&self, _device_id: &str) -> Packet {
        Packet::new(
            "kdeconnect.sftp.request".to_string(),
            serde_json::json!({
                "startBrowsing": true
            }),
        )
    }

    fn is_mounted_next(&self, device_id: &str) -> bool {
        self.lock_mount_next().contains_key(device_id)
    }

    /// Records whether the next login is to be mounted. When not, whoever
    /// waited for it is given back; dropping them says it was called off.
    fn set_mount_next(
        &self,
        device_id: &str,
        next: bool,
    ) -> Vec<tokio::sync::oneshot::Sender<Answer>> {
        let mut mount_next = self.lock_mount_next();
        if next {
            let awaited = mount_next.entry(device_id.to_string()).or_default();
            awaited.asked = Some(std::time::Instant::now());
            return Vec::new();
        }
        mount_next.remove(device_id).unwrap_or_default().by
    }

    fn lock_mount_next(&self) -> std::sync::MutexGuard<'_, HashMap<String, Awaited>> {
        self.mount_next.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ask the device for its files and mount them, if they are not.
    pub async fn browse(&self, device_id: &str) -> Answer {
        if let Some(links) = &self.connection_manager {
            // Its file server is at an address, and there is none.
            let device = device_id.to_string();
            if links.is_connected(&device).await && !links.is_on_network(&device).await {
                let why = "over Bluetooth, the files of a device cannot be browsed";
                return Err(Error::ConnectionError(why.to_string()).to_string());
            }
        }
        let answer = {
            let _guard = self.acquire_mount_lock(device_id).await?;
            let status = self.get_mount_status(device_id);
            if status.state == MountState::Mounted {
                return Ok(status);
            }
            let (tell, answer) = tokio::sync::oneshot::channel();
            let mut mount_next = self.lock_mount_next();
            let awaited = mount_next.entry(device_id.to_string()).or_default();
            let asked = awaited
                .asked
                .is_some_and(|t| t.elapsed() < self.answer_timeout);
            if !asked {
                awaited.asked = Some(std::time::Instant::now());
            }
            awaited.by.push(tell);
            (answer, asked)
        };
        let (mut answer, asked) = answer;
        // Asked twice, it would make a second password, and the first mount
        // would be made anew.
        if !asked {
            if let Err(e) = self.send_request(device_id).await {
                self.set_mount_next(device_id, false);
                return Err(e.to_string());
            }
        }
        let answered = match tokio::time::timeout(self.answer_timeout, &mut answer).await {
            Ok(answered) => answered,
            Err(_) if self.gives_up(device_id, &mut answer) => {
                return Err(text!("The device did not answer.").to_string());
            }
            // It did, and its files are being mounted, which has an end.
            Err(_) => answer.await,
        };
        answered.unwrap_or_else(|_| Err(text!("It was called off.").to_string()))
    }

    /// Wait no longer for the device's answer. Returns whether there is none
    /// yet.
    fn gives_up(
        &self,
        device_id: &str,
        answer: &mut tokio::sync::oneshot::Receiver<Answer>,
    ) -> bool {
        let mut mount_next = self.lock_mount_next();
        // Whoever mounts has taken the list of those who wait.
        let Some(awaited) = mount_next.get_mut(device_id) else {
            return false;
        };
        answer.close();
        awaited.by.retain(|waiting| !waiting.is_closed());
        if awaited.by.is_empty() {
            mount_next.remove(device_id);
        }
        true
    }

    async fn send_request(&self, device_id: &str) -> Result<()> {
        let request = self.request_sftp(device_id);
        let device = device_id.to_string();
        match &self.connection_manager {
            Some(links) => links.send_packet(&device, &request).await,
            None => Err(Error::Internal("no connection manager".to_string())),
        }
    }

    /// The folder named after the device, and the storages in it.
    pub fn folders(&self, device_id: &str) -> Option<(PathBuf, Vec<Folder>)> {
        self.mounts.folders(device_id)
    }

    /// Show a folder in the file manager. Returns whether that started.
    pub async fn open(&self, device_id: &str, folder: &std::path::Path) -> bool {
        // A device that has gone away may leave a mount that says nothing.
        let mount_point = self.mount_point(device_id);
        let looked = tokio::time::timeout(MOUNT_TIMEOUT, leads_into(folder, &mount_point));
        if !looked.await.unwrap_or(false) {
            warn!(
                device_id = %device_id,
                event = "sftp_folder_not_opened",
                "What the device calls a folder is none, or not one of its own"
            );
            return false;
        }
        // Ends in a slash: never opens a file, should it become one.
        self.opener.open(&folder.join("").to_string_lossy()).await
    }

    async fn device_name(&self, device_id: &str) -> String {
        let device = match &self.devices {
            Some(devices) => devices.get(&device_id.to_string()).await.ok(),
            None => None,
        };
        device.map_or_else(|| "device".to_string(), |device| device.name)
    }

    /// The phone says its file server is not running. It does so each time
    /// its plugin starts, so the stored login is dead and so is a mount
    /// made with it. The mount is released before a new login is asked for
    /// (as kdeconnect-kde's Mounter::restart does), so a phone that keeps
    /// repeating this gets one request per successful mount, and one that
    /// never answers leaves nothing mounted.
    ///
    /// All of it happens under the device's mount lock: an unmount or a
    /// disconnect comes either before (nothing is left to restart) or
    /// after (it calls the restart off). `is_live` is the seam
    /// `cleanup_device_with` takes.
    async fn handle_server_stopped(
        &self,
        device_id: &str,
        is_live: fn(&std::path::Path) -> bool,
    ) -> Option<Vec<Packet>> {
        let guard = self.acquire_mount_lock(device_id).await;
        let old = self
            .connections
            .write()
            .ok()
            .and_then(|mut connections| connections.remove(device_id));
        let guard = match guard {
            Ok(guard) => guard,
            Err(msg) => {
                warn!(
                    device_id = %device_id,
                    error = %msg,
                    event = "sftp_restart_lock_busy",
                    "The phone's file server stopped, but its mount is busy; not restarting it"
                );
                if old.is_some() {
                    self.broadcast_login_gone(device_id, old);
                }
                return None;
            }
        };
        let mp = self.mount_point(device_id);
        // `Failed` can be a mount that would not let go.
        let mounted = match self.get_mount_status(device_id).state {
            MountState::Mounted | MountState::Mounting => true,
            MountState::Failed(_) => is_live(&mp),
            MountState::Unmounted => false,
        };
        let mut leftover = None;
        let mut released = false;
        if mounted {
            let (outcome, task) = self
                .unmount_via_mounter_tracked(mp.clone(), IfBusy::Fail)
                .await;
            leftover = task;
            released = matches!(outcome, Ok(UnmountOutcome::Unmounted))
                || (leftover.is_none() && !is_live(&mp));
            let state = if released {
                MountState::Unmounted
            } else {
                warn!(
                    device_id = %device_id,
                    outcome = ?outcome,
                    event = "sftp_restart_unmount_failed",
                    "The phone's file server stopped, and its mount could not be released"
                );
                MountState::Mounted
            };
            self.set_mount_state(device_id, state);
            // Mounting over a mount that is still there would fail, so only
            // a released one is restarted. With nothing mounted, a restart
            // already waiting for its login keeps waiting: the phone may
            // repeat this message.
            self.set_mount_next(device_id, released);
        }
        info!(
            device_id = %device_id,
            remounting = released,
            event = "sftp_server_stopped",
            "The phone's file server is not running"
        );
        // The phone repeats this message; say only what is new.
        if old.is_some() || mounted {
            self.broadcast_login_gone(device_id, old.clone());
        }
        let leftover = self.record_late_unmount(device_id, old, false, leftover);
        Self::hand_lock_to_leftover_task(guard, leftover);
        released.then(|| vec![self.request_sftp(device_id)])
    }

    fn broadcast_login_gone(&self, device_id: &str, old: Option<SftpConnectionInfo>) {
        let info = old.unwrap_or_default().without_password();
        let state = self.get_mount_status(device_id).state;
        self.broadcast_update(device_id, &info, &state, None);
    }

    /// Mounts with the login a restart was waiting for, unless the restart
    /// was called off before the mount lock was free.
    async fn finish_restart(&self, device_id: &str, info: &SftpConnectionInfo) -> Result<()> {
        let guard = match self.acquire_mount_lock(device_id).await {
            Ok(guard) => guard,
            Err(msg) => {
                warn!(
                    device_id = %device_id,
                    error = %msg,
                    event = "sftp_restart_lock_busy",
                    "Not restarting the phone's mount: it is busy"
                );
                return Ok(());
            }
        };
        if !self.is_mounted_next(device_id) {
            return Ok(());
        }
        let (status, leftover) = self.mount_device_locked(device_id, info).await;
        Self::hand_lock_to_leftover_task(guard, leftover);
        status.map(drop)
    }

    pub fn set_connection(&self, device_id: &str, info: SftpConnectionInfo) {
        if let Ok(mut connections) = self.connections.write() {
            connections.insert(device_id.to_string(), info);
        }
    }

    /// Runs `Mounter::mount` (a synchronous sshfs spawn + wait) on the
    /// blocking thread pool and bounds the wait with `MOUNT_TIMEOUT`.
    /// Calling `Mounter::mount` directly from an async fn — the pre-fix
    /// shape — blocks the tokio worker thread for however long sshfs
    /// takes to connect and authenticate, which on a dead/unreachable
    /// phone is "however long the TCP stack takes to give up," i.e.
    /// effectively unbounded. `spawn_blocking` moves that wait off the
    /// worker thread; `spawn_blocking` cannot forcibly cancel the
    /// underlying OS thread (there is no cooperative cancellation point
    /// inside a blocking subprocess wait), so a timeout only bounds how
    /// long THIS caller waits — the orphaned thread finishes sshfs's own
    /// wait on its own in the background. That trade (bounded caller wait,
    /// occasional orphaned blocking thread) is the standard shape for
    /// wrapping non-cancellable blocking work from async code.
    ///
    /// When the wait times out this also hands back the still-running
    /// blocking task: a caller holding the device's mount lock must keep
    /// holding the lock until that task exits, or a replacement operation
    /// can start on the same path while the orphan may still touch it
    /// (PR #40 review round 2, cubic-dev P1).
    async fn mount_via_mounter_tracked(
        &self,
        req: MountRequest,
        password: String,
    ) -> (
        Result<MountOutcome>,
        Option<tokio::task::JoinHandle<Result<MountOutcome>>>,
    ) {
        let mounter = self.mounter.clone();
        let mut join = tokio::task::spawn_blocking(move || mounter.mount(&req, &password));
        match tokio::time::timeout(self.mount_timeout, std::pin::Pin::new(&mut join)).await {
            Ok(join_result) => (
                join_result
                    .map_err(|e| Error::Internal(format!("mount task panicked: {e}")))
                    .and_then(|outcome| outcome),
                None,
            ),
            Err(_elapsed) => (
                Ok(MountOutcome::Failed(format!(
                    "sshfs mount timed out after {}s",
                    self.mount_timeout.as_secs_f64()
                ))),
                Some(join),
            ),
        }
    }

    /// `Mounter::unmount` counterpart of `mount_via_mounter_tracked` —
    /// see its doc for why this exists instead of calling
    /// `Mounter::unmount` directly, and why the leftover matters.
    async fn unmount_via_mounter_tracked(
        &self,
        mp: PathBuf,
        if_busy: IfBusy,
    ) -> (
        Result<UnmountOutcome>,
        Option<tokio::task::JoinHandle<Result<UnmountOutcome>>>,
    ) {
        let mounter = self.mounter.clone();
        let mut join = tokio::task::spawn_blocking(move || match if_busy {
            IfBusy::Fail => mounter.unmount(&mp),
            IfBusy::Detach => mounter.unmount_or_detach(&mp),
        });
        match tokio::time::timeout(self.mount_timeout, std::pin::Pin::new(&mut join)).await {
            Ok(join_result) => (
                join_result
                    .map_err(|e| Error::Internal(format!("unmount task panicked: {e}")))
                    .and_then(|outcome| outcome),
                None,
            ),
            Err(_elapsed) => (
                Ok(UnmountOutcome::Failed(format!(
                    "fusermount unmount timed out after {}s",
                    self.mount_timeout.as_secs_f64()
                ))),
                Some(join),
            ),
        }
    }

    /// Has the mount state, and every listener, follow a timed-out unmount
    /// that does finish. `login` is the one to describe the device with if
    /// it has none by then; `ends_login` drops it, as an unmount the user
    /// asked for does when it is on time. Pass the result on to
    /// `hand_lock_to_leftover_task`.
    fn record_late_unmount(
        &self,
        device_id: &str,
        login: Option<SftpConnectionInfo>,
        ends_login: bool,
        leftover: Option<tokio::task::JoinHandle<Result<UnmountOutcome>>>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        leftover.map(|task| {
            let mounts = Arc::clone(&self.mounts);
            let connections = Arc::clone(&self.connections);
            let plugin_events = Arc::clone(&self.plugin_events);
            let device = device_id.to_string();
            tokio::spawn(async move {
                if let Ok(Ok(UnmountOutcome::Unmounted)) = task.await {
                    mounts.set(&device, MountState::Unmounted);
                    let login = login.unwrap_or_default();
                    let current = {
                        let mut all = connections.write().unwrap_or_else(|e| e.into_inner());
                        if ends_login && all.get(&device).is_some_and(|l| l.same_session(&login)) {
                            all.remove(&device);
                        }
                        all.get(&device).cloned()
                    };
                    let info = current.unwrap_or_else(|| login.without_password());
                    let state = MountState::Unmounted;
                    plugin_events.broadcast(sftp_update(&device, &info, &state, None));
                }
            })
        })
    }

    /// What becomes of a mount that finishes after its caller was told it
    /// timed out. If the phone's login is still the one it was made with,
    /// it is the mount that was asked for, and it is reported. Otherwise
    /// nobody is left to use it, and it is released.
    fn settle_late_mount(
        &self,
        device_id: &str,
        name: &str,
        login: &SftpConnectionInfo,
        leftover: Option<tokio::task::JoinHandle<Result<MountOutcome>>>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        leftover.map(|task| {
            let mounts = Arc::clone(&self.mounts);
            let connections = Arc::clone(&self.connections);
            let plugin_events = Arc::clone(&self.plugin_events);
            let mounter = Arc::clone(&self.mounter);
            let mp = self.mount_point(device_id);
            let device = device_id.to_string();
            let name = name.to_string();
            let login = login.clone();
            tokio::spawn(async move {
                if !matches!(task.await, Ok(Ok(MountOutcome::Mounted))) {
                    return;
                }
                // `handle_packet` stores a new login before it looks at the
                // state, so under this lock the two cannot disagree.
                let wanted = {
                    let all = connections.read().unwrap_or_else(|e| e.into_inner());
                    let wanted = all.get(&device).is_some_and(|l| l.same_session(&login));
                    if wanted {
                        mounts.mounted(&device, &name, &login);
                    }
                    wanted
                };
                if wanted {
                    let state = MountState::Mounted;
                    plugin_events.broadcast(sftp_update(&device, &login, &state, Some(&mp)));
                    return;
                }
                let path = mp.clone();
                let released =
                    tokio::task::spawn_blocking(move || mounter.unmount_or_detach(&path)).await;
                if !matches!(released, Ok(Ok(UnmountOutcome::Unmounted))) {
                    warn!(
                        device_id = %device,
                        outcome = ?released,
                        event = "sftp_late_mount_not_released",
                        "A mount finished too late to be used and could not be released"
                    );
                    let state = MountState::Mounted;
                    mounts.set(&device, state.clone());
                    let gone = login.without_password();
                    plugin_events.broadcast(sftp_update(&device, &gone, &state, Some(&mp)));
                }
            })
        })
    }

    /// Keep the device's mount lock held until a timed-out blocking
    /// command truly exits (see `mount_via_mounter_tracked`). Without the
    /// handoff the orphaned fusermount/sshfs can still touch the path
    /// after the lock is released and release a replacement's mount.
    fn hand_lock_to_leftover_task<T: Send + 'static>(
        guard: tokio::sync::OwnedMutexGuard<()>,
        leftover: Option<tokio::task::JoinHandle<T>>,
    ) {
        match leftover {
            Some(task) => {
                tokio::spawn(async move {
                    let _ = task.await;
                    drop(guard);
                });
            }
            None => drop(guard),
        }
    }

    /// Mount the device's filesystem. Returns the resulting status. The
    /// mount is recorded in the table; `PluginEvent::SftpUpdate` is
    /// broadcast with the new state.
    pub async fn mount_device(
        &self,
        device_id: &str,
        info: &SftpConnectionInfo,
    ) -> Result<MountStatus> {
        // Serialize with a disconnect cleanup racing for the same path:
        // the cleanup unmounts under this same lock, so a reconnect's
        // mount either precedes it (and the cleanup sees the live
        // connection and stands down) or follows it (and mounts a clean
        // path) — it never overlaps the unmount (PR #40 review).
        let mount_guard = match self.acquire_mount_lock(device_id).await {
            Ok(guard) => guard,
            Err(msg) => {
                let state = MountState::Failed(msg);
                self.set_mount_state(device_id, state.clone());
                self.broadcast_update(device_id, info, &state, None);
                return Ok(MountStatus {
                    state,
                    mount_point: None,
                });
            }
        };
        let (status, leftover) = self.mount_device_locked(device_id, info).await;
        Self::hand_lock_to_leftover_task(mount_guard, leftover);
        status
    }

    /// Say on the desktop why a device's files are not there.
    fn report_failure(&self, device_id: &str, why: &str) {
        let popups = Arc::clone(&self.popups);
        let (device, why) = (device_id.to_string(), why.to_string());
        // The desktop may take its time; a mount must not wait for it.
        tokio::spawn(async move {
            let summary = |name: &str| tr!("Cannot show the files of {name}", name);
            popups
                .show(&device, Occasion::Problem, summary, crate::l10n::text(&why))
                .await;
        });
    }

    /// Inner mount for callers that already hold the device's mount lock
    /// (`re_mount_if_mounted` holds it across unmount + remount). Returns
    /// the leftover blocking task when the mount timed out — the caller
    /// decides who keeps the lock until it exits.
    async fn mount_device_locked(
        &self,
        device_id: &str,
        info: &SftpConnectionInfo,
    ) -> (Result<MountStatus>, Option<tokio::task::JoinHandle<()>>) {
        // Any mount is the one a restart was waiting for.
        let waiting = self.set_mount_next(device_id, false);
        let name = self.device_name(device_id).await;
        let mp = self.mount_point(device_id);
        let req = MountRequest {
            ip: info.ip.clone(),
            port: info.port,
            user: info.user.clone(),
            path: info.mounted_path().to_string(),
            mount_point: mp.clone(),
        };
        // Transition to Mounting FIRST so a concurrent mount request sees
        // the right state.
        self.set_mount_state(device_id, MountState::Mounting);

        let (outcome, leftover) = self
            .mount_via_mounter_tracked(req, info.password.clone())
            .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(e) => {
                // Don't leave the device stuck in Mounting without an
                // event (PR #40 review round 3, coderabbit).
                let state = MountState::Failed(format!("mount task failed: {e}"));
                self.set_mount_state(device_id, state.clone());
                self.broadcast_update(device_id, info, &state, Some(mp.as_path()));
                self.report_failure(device_id, &e.to_string());
                for waiting in waiting {
                    let _ = waiting.send(Err(e.to_string()));
                }
                return (
                    Err(e),
                    self.settle_late_mount(device_id, &name, info, leftover),
                );
            }
        };
        let final_state = match outcome {
            MountOutcome::Mounted => MountState::Mounted,
            MountOutcome::Failed(msg) => MountState::Failed(msg),
        };
        match &final_state {
            MountState::Failed(why) => {
                self.set_mount_state(device_id, final_state.clone());
                self.report_failure(device_id, why);
            }
            _ => self.mounts.mounted(device_id, &name, info),
        }
        self.broadcast_update(device_id, info, &final_state, Some(mp.as_path()));
        let status = MountStatus {
            state: final_state,
            mount_point: Some(mp),
        };
        for waiting in waiting {
            let _ = waiting.send(match &status.state {
                MountState::Failed(why) => Err(why.clone()),
                _ => Ok(status.clone()),
            });
        }
        (
            Ok(status),
            // Only now, so a late success comes after the timeout's report.
            self.settle_late_mount(device_id, &name, info, leftover),
        )
    }

    /// Unmount the device's filesystem. No-op if nothing is mounted.
    pub async fn unmount_device(&self, device_id: &str) -> Result<MountStatus> {
        let mp = self.mount_point(device_id);
        // Serialize with a mount or disconnect cleanup racing for the
        // same path (PR #40 review round 2).
        let unmount_guard = match self.acquire_mount_lock(device_id).await {
            Ok(guard) => guard,
            Err(msg) => {
                let state = MountState::Failed(msg);
                self.set_mount_state(device_id, state.clone());
                if let Some(info) = self.get_connection(device_id) {
                    self.broadcast_update(device_id, &info, &state, None);
                }
                return Ok(MountStatus {
                    state,
                    mount_point: None,
                });
            }
        };
        // Under the lock, so it also calls off a restart that held it.
        self.set_mount_next(device_id, false);
        let login = self.get_connection(device_id);
        let (outcome, leftover) = self
            .unmount_via_mounter_tracked(mp.clone(), IfBusy::Fail)
            .await;
        let outcome = outcome?;
        let final_state = match outcome {
            UnmountOutcome::Unmounted => MountState::Unmounted,
            UnmountOutcome::Failed(msg) => MountState::Failed(msg),
        };
        self.set_mount_state(device_id, final_state.clone());
        // Unmount drops the credentials too: when the user disconnects
        // the mount, the desktop-side SFTP session is over; a new
        // `kdeconnect.sftp` packet will re-populate the table.
        if matches!(final_state, MountState::Unmounted) {
            if let Ok(mut connections) = self.connections.write() {
                connections.remove(device_id);
            }
            self.broadcast_login_gone(device_id, login.clone());
        } else if let Some(info) = &login {
            self.broadcast_update(device_id, info, &final_state, None);
        }
        let leftover = self.record_late_unmount(device_id, login, true, leftover);
        Self::hand_lock_to_leftover_task(unmount_guard, leftover);
        Ok(MountStatus {
            state: final_state,
            mount_point: None,
        })
    }

    /// Lifecycle hook: unmount + drop credentials for a single device.
    /// Idempotent — safe to call on an already-cleaned device. Used by
    /// the unpair and delete handlers and the daemon shutdown path.
    pub async fn cleanup_device(&self, device_id: &str) {
        self.cleanup_device_with(device_id, mount_point_is_live)
            .await;
    }

    /// `cleanup_device` with the mount-table check passed in, so a test
    /// can stand in for /proc/self/mountinfo (the same seam
    /// `cleanup_mount_on_disconnect` takes).
    async fn cleanup_device_with(&self, device_id: &str, is_live: fn(&std::path::Path) -> bool) {
        let mp = self.mount_point(device_id);
        // A failed unmount can leave the mount in place, and the state
        // table must then say so: reporting "unmounted" for a live mount
        // hides it from the API. A failed unmount of a path that is not
        // mounted (the empty directory a failed mount leaves) is not a
        // mount, so the live-mount check decides. The state is written
        // before the lock is handed on, so a timed-out unmount that
        // finishes later corrects it rather than being overwritten.
        // Serialize with a mount or disconnect cleanup racing for the
        // same path (PR #40 review round 2).
        match self.acquire_mount_lock(device_id).await {
            Ok(guard) => {
                self.set_mount_next(device_id, false);
                let mut unmount_failed = false;
                // The directory outlives its mount, so it says nothing.
                let leftover = if is_live(&mp) {
                    let (outcome, leftover) = self
                        .unmount_via_mounter_tracked(mp.clone(), IfBusy::Detach)
                        .await;
                    let failure = match outcome {
                        Ok(UnmountOutcome::Failed(detail)) => Some(detail),
                        Err(e) => Some(e.to_string()),
                        Ok(_) => None,
                    };
                    if let Some(detail) = failure {
                        warn!(
                            device_id = %device_id,
                            mount_point = %mp.display(),
                            error = %detail,
                            event = "sftp_cleanup_unmount_failed",
                            "Unmounting the phone's filesystem failed during cleanup"
                        );
                        unmount_failed = true;
                    }
                    leftover
                } else {
                    None
                };
                let still_mounted = unmount_failed && is_live(&mp);
                self.set_mount_state(
                    device_id,
                    if still_mounted {
                        MountState::Mounted
                    } else {
                        MountState::Unmounted
                    },
                );
                // A timed-out unmount keeps running; when it does release
                // the mount, the state follows.
                let login = self.get_connection(device_id);
                let leftover = self.record_late_unmount(device_id, login, false, leftover);
                Self::hand_lock_to_leftover_task(guard, leftover);
            }
            Err(msg) => {
                // An in-flight operation holds the path (usually the
                // orphaned unmount draining); the tables still get
                // cleaned below — the bounded wait must not stall
                // unpair/delete/shutdown (PR #40 review round 3). The
                // unmount was skipped, so the mount table decides.
                warn!(
                    device_id = %device_id,
                    error = %msg,
                    event = "sftp_cleanup_lock_busy",
                    "Skipping unmount during device cleanup"
                );
                self.set_mount_state(
                    device_id,
                    if is_live(&mp) {
                        MountState::Mounted
                    } else {
                        MountState::Unmounted
                    },
                );
            }
        }
        if let Ok(mut connections) = self.connections.write() {
            connections.remove(device_id);
        }
    }

    /// Daemon-shutdown cleanup: unmount every active mount, drop every
    /// stored credential, clear the tables. Best-effort — failures are
    /// logged, not returned.
    pub async fn cleanup_all(&self) {
        self.cleanup_all_with(mount_point_is_live).await;
    }

    async fn cleanup_all_with(&self, is_live: fn(&std::path::Path) -> bool) {
        // Devices with an active mount OR a stored credential must be
        // cleaned — the two sets are not identical (a device can have
        // creds from a kdeconnect.sftp packet but not be mounted yet).
        let mut devices: std::collections::BTreeSet<String> =
            self.mounts.devices().into_iter().collect();
        devices.extend(
            self.connections
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .cloned(),
        );
        for d in devices {
            self.cleanup_device_with(&d, is_live).await;
        }
        // Not left to a task: the daemon ends after this.
        self.mounts.list_in_side_panel().await;
    }

    /// Startup sweep: walk `<data_dir>/mounts/`, attempt `fusermount3 -u`
    /// (or `fusermount -u`) on every `sftp-*` directory left by a
    /// previous crash. Does NOT require sshfs on PATH — a host that
    /// installs the daemon but never sshfs still gets a clean restart.
    /// Each unmount is bounded by `mount_timeout`, so one wedged leftover
    /// costs at most that much of daemon start. A timed-out unmount keeps
    /// running in the background, and the sweep keeps the path's device
    /// lock held until it exits so a later mount cannot race the orphan
    /// (PR #40 review round 3, cubic-dev P1).
    pub async fn startup_sweep(&self) -> Vec<String> {
        self.mounts.forget_old().await;
        let mounts_dir = self.data_dir.join("mounts");
        let mut released = Vec::new();
        let entries = match std::fs::read_dir(&mounts_dir) {
            Ok(e) => e,
            Err(_) => return released, // no mounts dir yet, nothing to do
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if !s.starts_with("sftp-") {
                continue;
            }
            let path = entry.path();
            let device_id = s.strip_prefix("sftp-").unwrap_or(&s).to_string();
            let outcome = match self.acquire_mount_lock(&device_id).await {
                Ok(guard) => {
                    let (outcome, leftover) = self
                        .unmount_via_mounter_tracked(path.clone(), IfBusy::Fail)
                        .await;
                    Self::hand_lock_to_leftover_task(guard, leftover);
                    outcome
                }
                Err(msg) => {
                    warn!(
                        path = %path.display(),
                        error = %msg,
                        event = "sftp_sweep_lock_busy",
                        "Startup sweep skipped a path: mount lock busy"
                    );
                    released.push(format!("{}:skipped", path.display()));
                    continue;
                }
            };
            let label = match &outcome {
                Ok(UnmountOutcome::Unmounted) => {
                    // Best-effort: remove the now-empty dir so the next
                    // mount starts clean.
                    let _ = std::fs::remove_dir(&path);
                    "unmounted"
                }
                Ok(UnmountOutcome::Failed(_)) => "failed",
                Err(_) => "error",
            };
            released.push(format!("{}:{}", path.display(), label));
        }
        released
    }

    /// Credential rotation path: if the device is currently mounted,
    /// tear it down and re-mount with the new credentials. Otherwise
    /// the caller is expected to have just stored the new info.
    pub async fn re_mount_if_mounted(
        &self,
        device_id: &str,
        info: &SftpConnectionInfo,
    ) -> Result<MountStatus> {
        // Acquire the device's mount lock BEFORE checking state: another
        // cleanup can change the state between a check and the lock, and
        // remounting a device that is no longer mounted would resurrect
        // a dead session (PR #40 review round 3, cubic-dev P1). Then
        // hold the lock across the WHOLE unmount + remount: any gap
        // between them lets a disconnect cleanup or a second mount
        // interleave on the same path (PR #40 review round 2,
        // cubic-dev P2). Tear down the stale mount first; we
        // deliberately ignore its outcome (it may be in a half-torn-down
        // state from the phone's side) and let the new mount attempt
        // speak for itself.
        let remount_guard = match self.acquire_mount_lock(device_id).await {
            Ok(guard) => guard,
            Err(msg) => {
                let state = MountState::Failed(msg);
                self.set_mount_state(device_id, state.clone());
                self.broadcast_update(device_id, info, &state, None);
                return Ok(MountStatus {
                    state,
                    mount_point: None,
                });
            }
        };
        let currently_mounted = matches!(
            self.get_mount_status(device_id).state,
            MountState::Mounted | MountState::Mounting
        );
        if !currently_mounted {
            return Ok(self.get_mount_status(device_id));
        }
        let (unmount_outcome, leftover) = self
            .unmount_via_mounter_tracked(self.mount_point(device_id), IfBusy::Fail)
            .await;
        let _ = unmount_outcome;
        if leftover.is_some() {
            // The old unmount is still draining on the blocking pool;
            // remounting now could be released by the orphan. Keep the
            // lock held until it exits and report the failure.
            let state = MountState::Failed(format!(
                "remount skipped: previous unmount still draining after {}s",
                self.mount_timeout.as_secs_f64()
            ));
            self.set_mount_state(device_id, state.clone());
            // Subscribed clients hold the previous mounted view; the
            // failure must reach them like every other transition
            // (PR #40 review round 3, cubic-dev P3).
            self.broadcast_update(device_id, info, &state, None);
            let leftover = self.record_late_unmount(device_id, Some(info.clone()), false, leftover);
            Self::hand_lock_to_leftover_task(remount_guard, leftover);
            return Ok(MountStatus {
                state,
                mount_point: None,
            });
        }
        let (status, leftover) = self.mount_device_locked(device_id, info).await;
        Self::hand_lock_to_leftover_task(remount_guard, leftover);
        status
    }

    fn set_mount_state(&self, device_id: &str, state: MountState) {
        self.mounts.set(device_id, state);
    }

    fn mount_lock_for(&self, device_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.mount_locks.lock().unwrap_or_else(|e| e.into_inner());
        // Device ids arrive from the LAN, so prune entries nobody holds
        // anymore — an unpruned map grows for the daemon's lifetime and
        // any peer can drive the growth (PR #40 review round 2,
        // cubic-dev P2). Safe under this same std lock: a concurrent
        // caller either already holds a clone (strong_count > 1, kept)
        // or has not cloned yet (will insert a fresh entry).
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks
            .entry(device_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Acquire the device's mount lock, bounded by `mount_timeout`. A
    /// previous operation — usually an orphaned fusermount/sshfs still
    /// draining after a timeout (see `hand_lock_to_leftover_task`) — can
    /// hold the lock for a long time, and waiting it out indefinitely
    /// would reintroduce the unbounded wait this audit removed. Callers
    /// fail retryable instead of blocking (PR #40 review round 3,
    /// coderabbit).
    async fn acquire_mount_lock(
        &self,
        device_id: &str,
    ) -> std::result::Result<tokio::sync::OwnedMutexGuard<()>, String> {
        let lock = self.mount_lock_for(device_id);
        match tokio::time::timeout(self.mount_timeout, lock.lock_owned()).await {
            Ok(guard) => Ok(guard),
            Err(_) => Err(format!(
                "previous mount operation for {device_id} still draining after {}s",
                self.mount_timeout.as_secs_f64()
            )),
        }
    }

    async fn cleanup_mount_on_disconnect(
        &self,
        device_id: &str,
        login: Option<SftpConnectionInfo>,
        is_live: fn(&std::path::Path) -> bool,
    ) {
        let mp = mount_point_for(&self.data_dir, device_id);
        let cleanup_guard = match self.acquire_mount_lock(device_id).await {
            Ok(guard) => guard,
            Err(msg) => {
                // The lock is held by an in-flight operation on the same
                // path; that operation owns the outcome. Stay bounded
                // instead of waiting it out (PR #40 review round 3).
                warn!(
                    device_id = %device_id,
                    error = %msg,
                    event = "sftp_disconnect_cleanup_lock_busy",
                    "Disconnect cleanup skipped: mount lock busy"
                );
                if login.is_some() {
                    self.broadcast_login_gone(device_id, login);
                }
                return;
            }
        };
        // The registry awaits plugins sequentially, so this cleanup can be
        // delayed behind other plugins' handlers — long enough for the
        // device to reconnect and even re-mount. If a live connection
        // exists for the device now, this cleanup belongs to a stale
        // teardown: the newer session owns the mount path, and unmounting
        // here would release its live mount (PR #40 review, cubic-dev P1).
        if let Some(cm) = &self.connection_manager {
            let id = device_id.to_string();
            if cm.get_generation(&id).await.is_some() {
                debug!(
                    device_id = %device_id,
                    event = "sftp_disconnect_cleanup_superseded",
                    "Disconnect cleanup superseded by a newer connection; leaving the mount alone"
                );
                return;
            }
        }
        self.set_mount_next(device_id, false);
        // Asked under the lock: a mount may have finished while we waited.
        if !is_live(&mp) {
            self.set_mount_state(device_id, MountState::Unmounted);
            debug!(
                device_id = %device_id,
                event = "sftp_disconnect_stale_state_cleared",
                "Cleared stale SFTP mount state; nothing live to release"
            );
            if login.is_some() {
                self.broadcast_login_gone(device_id, login);
            }
            return;
        }

        let (outcome, leftover) = self.unmount_via_mounter_tracked(mp, IfBusy::Detach).await;
        match outcome {
            Ok(UnmountOutcome::Unmounted) => {
                self.set_mount_state(device_id, MountState::Unmounted);
                info!(
                    device_id = %device_id,
                    event = "sftp_unmount_on_disconnect",
                    "Released SFTP mount on disconnect"
                );
            }
            Ok(UnmountOutcome::Failed(_)) | Err(_) => {
                warn!(
                    device_id = %device_id,
                    event = "sftp_unmount_on_disconnect_failed",
                    "Failed to release SFTP mount on disconnect; will retry on startup"
                );
            }
        }
        self.broadcast_login_gone(device_id, login.clone());
        let leftover = self.record_late_unmount(device_id, login, false, leftover);
        Self::hand_lock_to_leftover_task(cleanup_guard, leftover);
    }

    fn broadcast_update(
        &self,
        device_id: &str,
        info: &SftpConnectionInfo,
        state: &MountState,
        mount_point: Option<&std::path::Path>,
    ) {
        self.plugin_events
            .broadcast(sftp_update(device_id, info, state, mount_point));
    }
}

impl SftpConnectionInfo {
    /// The folder that is mounted. With several, that is the top of them
    /// all, as in kdeconnect-kde (mounter.cpp, onPacketReceived): `path` is
    /// there for those who do not know the others.
    fn mounted_path(&self) -> &str {
        if self.multi_paths.is_empty() {
            &self.path
        } else {
            "/"
        }
    }

    /// The phone makes a new password each time its file server starts, so
    /// the same login is the same server. The other fields are for display.
    fn same_session(&self, other: &Self) -> bool {
        (&self.ip, self.port, &self.user, &self.password, &self.path)
            == (
                &other.ip,
                other.port,
                &other.user,
                &other.password,
                &other.path,
            )
    }

    /// An empty password is what "not available" means to listeners.
    fn without_password(mut self) -> Self {
        self.password.clear();
        self
    }
}

fn read_login(
    connections: &RwLock<HashMap<String, SftpConnectionInfo>>,
    device_id: &str,
) -> Option<SftpConnectionInfo> {
    let connections = connections.read().unwrap_or_else(|e| e.into_inner());
    connections.get(device_id).cloned()
}

fn sftp_update(
    device_id: &str,
    info: &SftpConnectionInfo,
    state: &MountState,
    mount_point: Option<&std::path::Path>,
) -> PluginEvent {
    PluginEvent::SftpUpdate {
        device_id: device_id.to_string(),
        ip: info.ip.clone(),
        port: info.port,
        user: info.user.clone(),
        path: info.path.clone(),
        available: !info.password.is_empty() && state != &MountState::Failed("".into()),
        mounted: matches!(state, MountState::Mounted),
        mount_point: mount_point.map(|p| p.display().to_string()),
    }
}

/// `user@ip:path` is argv[0] to sshfs (mounter.rs `build_sshfs_args`). A
/// `user` that starts with `-` is parsed as an option (`-oProxyCommand=…`
/// is command execution as the daemon's user); `@` or `:` inside it shifts
/// what sshfs reads as host and path. The remote path must be absolute
/// (Android sends `/` and absolute `multiPaths`).
fn validate_sshfs_fields(user: &str, path: &str) -> std::result::Result<(), &'static str> {
    if user.is_empty() {
        return Err("empty user");
    }
    if user.starts_with('-') {
        return Err("user starts with '-' (sshfs option)");
    }
    if !user
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("user contains characters outside [A-Za-z0-9._-]");
    }
    if !path.starts_with('/') {
        return Err("remote path is not absolute");
    }
    // A line break could reach a unit file or forge a log line, and a NUL
    // cannot be passed to a command at all.
    if path.chars().any(char::is_control) {
        return Err("remote path contains control characters");
    }
    Ok(())
}

fn mount_point_for(data_dir: &std::path::Path, device_id: &str) -> PathBuf {
    data_dir.join("mounts").join(format!("sftp-{device_id}"))
}

/// Whether a `/proc/self/mountinfo` table has a mount at `path`. The
/// kernel writes a space, tab, newline and backslash in a path as octal.
#[cfg(target_os = "linux")]
fn mountinfo_lists(mountinfo: &str, path: &std::path::Path) -> bool {
    let target = path
        .to_string_lossy()
        .replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012");
    mountinfo
        .lines()
        .any(|line| line.split(' ').nth(4) == Some(target.as_str()))
}

/// The mount point as the kernel lists it. Only the directory it is in is
/// resolved: looking at the mount itself would ask the phone.
#[cfg(target_os = "linux")]
fn absolute(path: &std::path::Path) -> PathBuf {
    let parent = path.parent().and_then(|p| p.canonicalize().ok());
    match (parent, path.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

fn mount_point_is_live(path: &std::path::Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo") else {
            return false;
        };
        mountinfo_lists(&mountinfo, &absolute(path))
    }
    #[cfg(not(target_os = "linux"))]
    {
        path.exists()
    }
}

#[async_trait::async_trait]
impl Plugin for SftpPlugin {
    fn name(&self) -> &str {
        "sftp"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.sftp".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.sftp.request".to_string()]
    }

    fn is_backend_available(&self) -> bool {
        self.mounter.is_available()
    }

    fn tools(&self) -> Vec<Tool> {
        // `available` is overwritten by the API layer via
        // `is_backend_available` (the mounter checks for sshfs +
        // fusermount on PATH); without that backend the tool is listed
        // for discoverability but the daemon can't service the request.
        vec![Tool {
            name: "browse_sftp".to_string(),
            description: "Ask the device for its files, mount them and say where they are"
                .to_string(),
            capability: "kdeconnect.sftp".to_string(),
            endpoint: "/api/v1/devices/{device_id}/sftp/browse".to_string(),
            method: "POST".to_string(),
            parameters: vec![ToolParameter {
                name: "device_id".to_string(),
                param_type: "string".to_string(),
                required: true,
                description: "Target device ID".to_string(),
            }],
            available: true,
        }]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        let wanted = self.device_settings.get(device_id).mount_files;
        let state = self.get_mount_status(device_id).state;
        let mounted = matches!(state, MountState::Mounted | MountState::Mounting);
        if !wanted || mounted || !self.is_backend_available() {
            return Vec::new();
        }
        self.set_mount_next(device_id, true);
        vec![self.request_sftp(device_id)]
    }

    async fn on_disconnected(&self, device_id: &str) {
        let login = self
            .connections
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id);
        self.cleanup_mount_on_disconnect(device_id, login, mount_point_is_live)
            .await;
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type != "kdeconnect.sftp" {
            return Ok(None);
        }

        if let Some(running) = packet.body.get("serverRunning") {
            if running != &serde_json::Value::Bool(false) {
                return Ok(None);
            }
            return Ok(self
                .handle_server_stopped(device_id, mount_point_is_live)
                .await);
        }

        if let Some(error_msg) = packet.body.get("errorMessage") {
            info!(
                device_id = %device_id,
                error = %error_msg,
                event = "sftp_error",
                "SFTP error from device"
            );
            let why = error_msg
                .as_str()
                .unwrap_or(text!("The device reported an error."));
            self.is_refused(device_id, why);
            return Ok(None);
        }

        match self.read_login(device_id, &packet).await {
            Ok(Some(login)) => self.use_login(device_id, login).await,
            unusable => {
                if self.is_mounted_next(device_id) {
                    self.is_refused(device_id, text!("The device's answer cannot be used."));
                }
                unusable.map(|_| None)
            }
        }
    }
}

impl SftpPlugin {
    /// There will be no files: tell the user, and whoever waits for them.
    fn is_refused(&self, device_id: &str, why: &str) {
        self.report_failure(device_id, why);
        for waiting in self.set_mount_next(device_id, false) {
            let _ = waiting.send(Err(why.to_string()));
        }
    }

    /// The login in a packet, if it is one to use.
    async fn read_login(
        &self,
        device_id: &str,
        packet: &Packet,
    ) -> Result<Option<SftpConnectionInfo>> {
        // The sshfs target is the peer address of the authenticated TLS
        // link, never the `ip` the packet claims (kdeconnect-kde
        // mounter.cpp:81-94; its expected-fields set does not list `ip`).
        // A paired-but-hostile peer could otherwise point the desktop's
        // sshfs session, password included, at any host (2026-09-02
        // audit, B1). The packet's `ip` is honored only when no connection
        // manager is wired (test constructions).
        // Every value below drives the mount: an unusable one refuses the
        // packet (plugins::peer_value). `port`, `user` and `path` must be
        // there, as in kdeconnect-kde (sftpplugin.cpp:157-163).
        use super::peer_value::{action as read, refuse};
        use serde_json::Value;
        let body = &packet.body;
        let string_list = |value: &Value| -> Option<Vec<String>> {
            value
                .as_array()?
                .iter()
                .map(|v| v.as_str().map(String::from))
                .collect()
        };
        let port = read(device_id, body, "port", |v| {
            v.as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .filter(|port| *port != 0)
        })?
        .ok_or_else(|| refuse(device_id, "port", "missing"))?;
        let user = read(device_id, body, "user", Value::as_str)?
            .ok_or_else(|| refuse(device_id, "user", "missing"))?
            .to_string();
        let password =
            crate::plugins::peer_value::secret(device_id, body, "password", Value::as_str)?
                .unwrap_or("")
                .to_string();
        let path = read(device_id, body, "path", Value::as_str)?
            .ok_or_else(|| refuse(device_id, "path", "missing"))?
            .to_string();
        let multi_paths: Vec<String> =
            // Without them there is `path`.
            crate::plugins::peer_value::display(device_id, body, "multiPaths", string_list)
                .unwrap_or_default();
        let path_names: Vec<String> =
            crate::plugins::peer_value::display(device_id, body, "pathNames", string_list)
                .unwrap_or_default();

        let ip = match &self.connection_manager {
            Some(cm) => match cm.get_peer_addr(&device_id.to_string()).await {
                Some(addr) => crate::protocol::address::host(addr),
                None => {
                    warn!(
                        device_id = %device_id,
                        event = "sftp_no_link_address",
                        "SFTP credentials arrived with no live link address; dropping"
                    );
                    return Ok(None);
                }
            },
            // Test path: with no link to ask, the packet's own `ip` is used,
            // so only then is it read (a malformed but unused `ip` does not
            // refuse a mount).
            None => read(device_id, body, "ip", Value::as_str)?
                .unwrap_or("127.0.0.1")
                .to_string(),
        };
        if let Err(reason) = validate_sshfs_fields(&user, &path) {
            warn!(
                device_id = %device_id,
                reason,
                event = "sftp_credentials_rejected",
                "SFTP credentials rejected; not stored"
            );
            return Ok(None);
        }

        Ok(Some(SftpConnectionInfo {
            ip,
            port,
            user,
            password,
            path,
            multi_paths,
            path_names,
        }))
    }

    async fn use_login(
        &self,
        device_id: &str,
        info: SftpConnectionInfo,
    ) -> Result<Option<Vec<Packet>>> {
        // The log line intentionally omits the password. A future change
        // that adds a "password" field here would leak it; keep this
        // call shape stable.
        info!(
            device_id = %device_id,
            ip = %info.ip,
            port = info.port,
            path = %info.path,
            event = "sftp_connected",
            "SFTP connection info received"
        );

        // Rotation behavior: if the device is currently mounted, tear
        // down the stale mount and re-mount with the new creds.
        // Stored before the state is read: see `settle_late_mount`.
        self.set_connection(device_id, info.clone());
        let was_mounted = matches!(
            self.get_mount_status(device_id).state,
            MountState::Mounted | MountState::Mounting
        );

        if self.is_mounted_next(device_id) {
            self.finish_restart(device_id, &info).await?;
        } else if was_mounted {
            // Re-mount with the rotated creds. The new password flows
            // through the same mount path the request originally used.
            self.re_mount_if_mounted(device_id, &info).await?;
        } else {
            // Idle credentials — broadcast the "available" state but no
            // mount change.
            self.broadcast_update(device_id, &info, &MountState::Unmounted, None);
        }

        Ok(None)
    }
}

#[cfg(test)]
mod browse_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::plugins::sftp::mounter::{
        CommandOutput, CommandRunner, MountOutcome, UnmountOutcome,
    };
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Fake runner that returns preset outcomes in order. The first
    /// `mounts.len()` calls to `run_with_stdin` are the mount calls; the
    /// next call (if any) is the unmount. Tests assert behavior via
    /// `argv_log` (a `Vec<Vec<OsString>>` of every argv observed).
    #[derive(Clone)]
    struct ScriptedRunner {
        sshfs_outcome: MountOutcome,
        unmount_outcome: UnmountOutcome,
        argv_log: Arc<Mutex<Vec<Vec<OsString>>>>,
        stdin_log: Arc<Mutex<Vec<String>>>,
    }

    impl ScriptedRunner {
        fn always_succeed() -> Self {
            Self {
                sshfs_outcome: MountOutcome::Mounted,
                unmount_outcome: UnmountOutcome::Unmounted,
                argv_log: Arc::new(Mutex::new(Vec::new())),
                stdin_log: Arc::new(Mutex::new(Vec::new())),
            }
        }
        fn with_outcomes(mount: MountOutcome, unmount: UnmountOutcome) -> Self {
            Self {
                sshfs_outcome: mount,
                unmount_outcome: unmount,
                argv_log: Arc::new(Mutex::new(Vec::new())),
                stdin_log: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl CommandRunner for ScriptedRunner {
        fn which(&self, name: &str) -> Option<PathBuf> {
            Some(PathBuf::from(format!("/usr/bin/{name}")))
        }
        fn run_with_stdin(
            &self,
            _program: &Path,
            args: &[OsString],
            stdin_payload: Option<&str>,
        ) -> Result<CommandOutput> {
            let arg_str: Vec<OsString> = args.to_vec();
            let is_sshfs = args.iter().any(|a| a == "user@ip:path")
                || args.iter().any(|a| {
                    a.to_string_lossy().contains('@') && a.to_string_lossy().contains(':')
                });
            self.argv_log.lock().unwrap().push(arg_str);
            if let Some(payload) = stdin_payload {
                self.stdin_log.lock().unwrap().push(payload.to_string());
            }
            if is_sshfs {
                Ok(CommandOutput {
                    status: if matches!(self.sshfs_outcome, MountOutcome::Mounted) {
                        0
                    } else {
                        1
                    },
                    stdout: String::new(),
                    stderr: if let MountOutcome::Failed(msg) = &self.sshfs_outcome {
                        msg.clone()
                    } else {
                        String::new()
                    },
                })
            } else {
                Ok(CommandOutput {
                    status: if matches!(self.unmount_outcome, UnmountOutcome::Unmounted) {
                        0
                    } else {
                        1
                    },
                    stdout: String::new(),
                    stderr: if let UnmountOutcome::Failed(msg) = &self.unmount_outcome {
                        msg.clone()
                    } else {
                        String::new()
                    },
                })
            }
        }
    }

    fn sample_info() -> SftpConnectionInfo {
        SftpConnectionInfo {
            ip: "192.168.1.50".to_string(),
            port: 1740,
            user: "kdeconnect".to_string(),
            password: "phonesecret".to_string(),
            path: "/storage/emulated/0".to_string(),
            multi_paths: vec!["/storage/emulated/0".to_string()],
            path_names: vec!["Internal".to_string()],
        }
    }

    fn test_plugin_with_runner(runner: ScriptedRunner) -> (SftpPlugin, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(runner),
        );
        (plugin, dir)
    }

    const LINK_OUR_ID: &str = "sftp-our-aaaaaaaaaaaaaaaaaaaaaaaa";
    const LINK_PEER_ID: &str = "sftp-peer-aaaaaaaaaaaaaaaaaaaaaaa";

    /// A ConnectionManager holding a live in-process TLS link to
    /// `LINK_PEER_ID`, so `get_peer_addr` has a real address (127.0.0.1)
    /// to hand out. Same shape as share.rs's `cm_with_live_link`.
    async fn cm_with_live_link() -> (
        Arc<crate::protocol::ConnectionManager>,
        tokio::task::JoinHandle<()>,
        tempfile::TempDir,
    ) {
        crate::utils::test_support::live_link(LINK_OUR_ID, LINK_PEER_ID).await
    }

    fn sftp_packet(ip: &str, user: &str, path: &str) -> Packet {
        Packet::new(
            "kdeconnect.sftp".to_string(),
            serde_json::json!({
                "ip": ip,
                "port": 1740,
                "user": user,
                "password": "phonesecret",
                "path": path,
                "multiPaths": ["/storage/emulated/0"],
                "pathNames": ["Internal"]
            }),
        )
    }

    /// B1 (2026-09-02 audit): the sshfs target is the address of the
    /// authenticated TLS link, never the `ip` the packet claims
    /// (kdeconnect-kde mounter.cpp:81-94 uses the link address; its
    /// expected-fields set does not even list `ip`). A paired-but-hostile
    /// peer could otherwise point the desktop's sshfs session, password
    /// included, at any host.
    #[tokio::test]
    async fn handle_packet_takes_ip_from_the_live_link_not_the_packet() {
        let (cm, server, _t) = cm_with_live_link().await;
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let plugin = plugin.with_connection_manager(cm);

        plugin
            .handle_packet(LINK_PEER_ID, sftp_packet("203.0.113.9", "kdeconnect", "/"))
            .await
            .expect("handle_packet");

        let stored = plugin
            .get_connection(LINK_PEER_ID)
            .expect("credentials must be stored");
        assert_eq!(
            stored.ip, "127.0.0.1",
            "sshfs target must be the link peer address, not the packet's claim"
        );
        server.abort();
    }

    /// With a link, the packet's own `ip` is never used, so a malformed one
    /// does not refuse an otherwise good packet.
    #[tokio::test]
    async fn handle_packet_ignores_a_malformed_ip_it_does_not_use() {
        let (cm, server, _t) = cm_with_live_link().await;
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let plugin = plugin.with_connection_manager(cm);
        let mut packet = sftp_packet("unused", "kdeconnect", "/");
        packet.body["ip"] = serde_json::json!(5);
        plugin
            .handle_packet(LINK_PEER_ID, packet)
            .await
            .expect("an unused ip does not refuse the packet");
        assert_eq!(
            plugin.get_connection(LINK_PEER_ID).expect("stored").ip,
            "127.0.0.1"
        );
        server.abort();
    }

    /// B1: `user@ip:path` is argv[0] to sshfs. A `user` that starts with
    /// `-` is an option (`-oProxyCommand=…` is command execution), and `@`
    /// or `:` inside it shifts what sshfs parses as host and path. Such
    /// packets are dropped, never stored.
    #[tokio::test]
    async fn handle_packet_rejects_option_or_separator_shaped_user() {
        for user in ["-oProxyCommand=id", "kde@evil", "kde:x", "", "kde connect"] {
            let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
            plugin
                .handle_packet("dev-1", sftp_packet("192.168.1.50", user, "/"))
                .await
                .expect("handle_packet");
            assert!(
                plugin.get_connection("dev-1").is_none(),
                "user {user:?} must be rejected, not stored"
            );
        }
    }

    /// B1: the remote path must be absolute (Android sends `/` and absolute
    /// multiPaths); anything else is not a path we asked for.
    #[tokio::test]
    async fn handle_packet_rejects_relative_remote_path() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        plugin
            .handle_packet(
                "dev-1",
                sftp_packet("192.168.1.50", "kdeconnect", "storage"),
            )
            .await
            .expect("handle_packet");
        assert!(plugin.get_connection("dev-1").is_none());
    }

    /// The peer's `port` is a u16 on the wire. A value outside that range
    /// used to be truncated by `as u16`: 70000 became 4464, so the mount
    /// went to a port the peer never offered. A port that does not fit is
    /// a bad packet body, not something to guess at.
    #[tokio::test]
    async fn handle_packet_rejects_port_outside_u16() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let mut packet = sftp_packet("192.168.1.50", "kdeconnect", "/");
        packet.body["port"] = serde_json::json!(70_000u64);

        let error = plugin
            .handle_packet("dev-1", packet)
            .await
            .expect_err("a port outside u16 must be refused, not truncated");
        let message = error.to_string();
        assert!(
            message.contains("unusable value for \"port\": 70000"),
            "error must name the offending port: {message}"
        );
        assert!(
            plugin.get_connection("dev-1").is_none(),
            "a refused port must not be stored"
        );
    }

    /// A present port that is not an unsigned integer (negative, a float,
    /// a string) is refused too; only an absent port means the default.
    #[tokio::test]
    async fn handle_packet_rejects_a_port_of_the_wrong_type() {
        for value in [
            serde_json::json!(-1),
            serde_json::json!(22.5),
            serde_json::json!("22"),
        ] {
            let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
            let mut packet = sftp_packet("192.168.1.50", "kdeconnect", "/");
            packet.body["port"] = value.clone();
            assert!(
                plugin.handle_packet("dev-1", packet).await.is_err(),
                "port = {value} must be refused"
            );
            assert!(plugin.get_connection("dev-1").is_none());
        }
    }

    /// The boundary: the last port that fits is kept, the first that does
    /// not is refused. The check must not round the boundary the other
    /// way either.
    #[tokio::test]
    async fn handle_packet_accepts_the_largest_port_that_fits() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let mut packet = sftp_packet("192.168.1.50", "kdeconnect", "/");
        packet.body["port"] = serde_json::json!(u16::MAX as u64);
        plugin
            .handle_packet("dev-1", packet)
            .await
            .expect("the largest port that fits must be accepted");
        assert_eq!(
            plugin
                .get_connection("dev-1")
                .expect("the credentials must be stored")
                .port,
            u16::MAX
        );

        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let mut packet = sftp_packet("192.168.1.50", "kdeconnect", "/");
        packet.body["port"] = serde_json::json!(u16::MAX as u64 + 1);
        assert!(
            plugin.handle_packet("dev-1", packet).await.is_err(),
            "the first port that does not fit must be refused"
        );
    }

    #[test]
    fn sftp_connection_info_debug_redacts_password() {
        let info = sample_info();
        let debug = format!("{info:?}");
        assert!(
            debug.contains("***redacted***"),
            "missing redaction marker: {debug}"
        );
        assert!(
            !debug.contains("phonesecret"),
            "password leaked in Debug: {debug}"
        );
        // Other fields are still visible.
        assert!(debug.contains("192.168.1.50"));
        assert!(debug.contains("kdeconnect"));
    }

    #[tokio::test]
    async fn plugin_is_backend_available_reflects_mounter() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        assert!(plugin.is_backend_available());
    }

    #[tokio::test]
    async fn mount_starts_in_unmounted_state() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let status = plugin.get_mount_status("dev1");
        assert_eq!(status.state, MountState::Unmounted);
        assert!(status.mount_point.is_none());
    }

    #[tokio::test]
    async fn mount_transitions_to_mounted_on_sshfs_success() {
        let (plugin, dir) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount call");
        let status = plugin.get_mount_status("dev1");
        assert_eq!(status.state, MountState::Mounted);
        let mp = status.mount_point.expect("mount point set on success");
        assert!(
            mp.starts_with(dir.path()),
            "mount point under data_dir: {mp:?}"
        );
        assert_eq!(mp.file_name().and_then(|s| s.to_str()), Some("sftp-dev1"));
    }

    #[tokio::test]
    async fn mount_records_failure_with_sshfs_stderr() {
        let runner = ScriptedRunner::with_outcomes(
            MountOutcome::Failed("connection refused".to_string()),
            UnmountOutcome::Unmounted,
        );
        let (plugin, _d) = test_plugin_with_runner(runner);
        let status = plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount call");
        assert!(matches!(
            status,
            MountStatus {
                state: MountState::Failed(_),
                ..
            }
        ));
        let stored = plugin.get_mount_status("dev1");
        match stored.state {
            MountState::Failed(msg) => assert!(msg.contains("connection refused")),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    /// A `CommandRunner` whose `run_with_stdin` sleeps past a small test
    /// timeout — stands in for an sshfs process that never returns (dead
    /// peer, hung network stack). Blocking-`std::thread::sleep`, not
    /// `tokio::time::sleep` — it must actually occupy a blocking-pool OS
    /// thread the way a real subprocess wait would, or the test would not
    /// exercise `spawn_blocking` at all.
    struct SleepyRunner {
        sleep_for: std::time::Duration,
    }

    impl CommandRunner for SleepyRunner {
        fn which(&self, name: &str) -> Option<PathBuf> {
            Some(PathBuf::from(format!("/usr/bin/{name}")))
        }
        fn run_with_stdin(
            &self,
            _program: &Path,
            _args: &[OsString],
            _stdin_payload: Option<&str>,
        ) -> Result<CommandOutput> {
            std::thread::sleep(self.sleep_for);
            Ok(CommandOutput {
                status: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    /// Pre-fix, `mount_device` called `Mounter::mount` directly on the
    /// async task — a hung sshfs process (modeled here by `SleepyRunner`)
    /// blocked `mount_device`'s `.await` forever, with no bound. Post-fix,
    /// `mount_via_mounter` wraps the call in `spawn_blocking` + a timeout;
    /// this test proves `mount_device` returns `MountState::Failed`
    /// (a timeout report) well within the test's own timeout guard,
    /// instead of hanging.
    /// `on_disconnected` runs on the connection task. Pre-fix it called
    /// `Mounter::unmount` inline, so a hung `fusermount3` (a FUSE mount
    /// whose sshfs is wedged on a dead peer is the common way to get one)
    /// stalled the disconnect path for as long as the process took, with
    /// no bound. Post-fix it goes through `unmount_via_mounter`
    /// (`spawn_blocking` + `mount_timeout`), so the caller returns at the
    /// timeout and the state stays `Mounted` for the startup sweep to
    /// retry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_returns_at_timeout_on_hung_fusermount() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(1500),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(50));
        plugin.set_mount_state("live", MountState::Mounted);
        std::fs::create_dir_all(plugin.mount_point("live")).expect("live mount directory");

        let started = std::time::Instant::now();
        plugin
            .cleanup_mount_on_disconnect("live", None, |_| true)
            .await;
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_millis(750),
            "disconnect blocked on the hung unmount for {took:?}"
        );
        assert_eq!(plugin.get_mount_status("live").state, MountState::Mounted);
    }

    /// Same bound for the startup sweep: one wedged leftover mount must
    /// not hold up daemon start for longer than `mount_timeout` per entry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_sweep_returns_at_timeout_on_hung_fusermount() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(1500),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(50));
        std::fs::create_dir_all(dir.path().join("mounts").join("sftp-stuck"))
            .expect("stale mount dir");

        let started = std::time::Instant::now();
        let released = plugin.startup_sweep().await;
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_millis(750),
            "startup sweep blocked on the hung unmount for {took:?}"
        );
        assert_eq!(released.len(), 1);
        assert!(released[0].ends_with(":failed"), "got {released:?}");
    }

    /// An unmount that times out during cleanup leaves the mount Mounted
    /// while it is still live; when the leftover command then succeeds,
    /// the state follows it to Unmounted rather than staying stale.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cleanup_device_records_a_late_unmount() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(300),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(50));
        plugin.set_mount_state("late", MountState::Mounted);
        std::fs::create_dir_all(plugin.mount_point("late")).expect("mount directory");

        plugin.cleanup_device_with("late", |_| true).await;
        assert_eq!(
            plugin.get_mount_status("late").state,
            MountState::Mounted,
            "the timed-out unmount has not released the mount yet"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while plugin.get_mount_status("late").state == MountState::Mounted
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            plugin.get_mount_status("late").state,
            MountState::Unmounted,
            "the late unmount must be recorded"
        );
    }

    /// A runner whose every command fails to start (a missing fusermount
    /// binary, say).
    struct FailingRunner;

    impl CommandRunner for FailingRunner {
        fn which(&self, name: &str) -> Option<PathBuf> {
            Some(PathBuf::from(format!("/usr/bin/{name}")))
        }
        fn run_with_stdin(
            &self,
            _program: &Path,
            _args: &[OsString],
            _stdin_payload: Option<&str>,
        ) -> Result<CommandOutput> {
            Err(Error::Internal("could not start fusermount".to_string()))
        }
    }

    /// An unmount that errors out (rather than exiting non-zero) is a
    /// failed unmount too: a live mount stays Mounted.
    #[tokio::test]
    async fn cleanup_device_keeps_the_mount_state_when_the_unmount_errors() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(FailingRunner),
        );
        plugin.set_mount_state("dev1", MountState::Mounted);
        std::fs::create_dir_all(plugin.mount_point("dev1")).expect("mount directory");

        plugin.cleanup_device_with("dev1", |_| true).await;

        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);
    }

    #[tokio::test]
    async fn mount_reports_timeout_instead_of_hanging_on_dead_sshfs() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(500),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(50));

        let status = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            plugin.mount_device("dev1", &sample_info()),
        )
        .await
        .expect("mount_device must return well within 2s, not hang on the dead sshfs process")
        .expect("mount call");

        match status.state {
            MountState::Failed(msg) => assert!(
                msg.contains("timed out"),
                "expected a timeout message, got: {msg}"
            ),
            other => panic!("expected Failed(timeout), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn mount_writes_password_via_stdin_only() {
        let runner = ScriptedRunner::always_succeed();
        let stdin_log = runner.stdin_log.clone();
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount call");
        let argv = argv_log.lock().unwrap();
        let stdin = stdin_log.lock().unwrap();
        assert_eq!(stdin.len(), 1, "sshfs must receive exactly one stdin write");
        assert_eq!(stdin[0], "phonesecret");
        // argv must never contain the password.
        for arg in argv[0].iter() {
            assert_ne!(arg.to_string_lossy().as_ref(), "phonesecret");
        }
        // The hardening opts are present in argv.
        let argv_str: Vec<String> = argv[0]
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(argv_str
            .windows(2)
            .any(|w| w[0] == "-o" && w[1] == "password_stdin"));
    }

    #[tokio::test]
    async fn unmount_transitions_back_to_unmounted() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount");
        let status = plugin.unmount_device("dev1").await.expect("unmount");
        assert_eq!(status.state, MountState::Unmounted);
        let stored = plugin.get_mount_status("dev1");
        assert_eq!(stored.state, MountState::Unmounted);
    }

    #[tokio::test]
    async fn credential_rotation_replaces_when_not_mounted() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        plugin.set_connection("dev1", sample_info());
        let fresh = SftpConnectionInfo {
            password: "rotated-secret".to_string(),
            port: 1741,
            ..sample_info()
        };
        // handle_packet path: a kdeconnect.sftp packet with the new creds.
        let pkt = Packet::new(
            "kdeconnect.sftp".to_string(),
            serde_json::json!({
                "ip": fresh.ip,
                "port": fresh.port,
                "user": fresh.user,
                "password": fresh.password,
                "path": fresh.path
            }),
        );
        plugin
            .handle_packet("dev1", pkt)
            .await
            .expect("handle_packet");
        let stored = plugin.get_connection("dev1").expect("connection stored");
        assert_eq!(stored.password, "rotated-secret");
        // Not mounted → state stays Unmounted.
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
    }

    #[tokio::test]
    async fn credential_rotation_remounts_when_currently_mounted() {
        // sshfs succeeds first time, FAILS on the second call (rotation
        // re-mount). The plugin must unmount the stale mount before
        // attempting the re-mount, and the final state is Failed.
        let runner =
            ScriptedRunner::with_outcomes(MountOutcome::Mounted, UnmountOutcome::Unmounted);
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);

        // First, mount with the original creds.
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("first mount");
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);

        // Now inject a fake mounter for the re-mount attempt that fails:
        // replace the runner inside the plugin via a second
        // mount_device call after handle_packet delivers rotated creds.
        // We need a different SftpPlugin for the second mount since the
        // runner is set in with_mounter; do the second mount through
        // a direct call to a runner-aware helper. The cleanest path
        // here: verify the unmount was called BEFORE the new mount by
        // inspecting argv_log ordering.
        //
        // The plugin's handle_packet calls mount_device internally when
        // a mount is active. The same ScriptedRunner answers both
        // mount calls — the first returns Mounted (so initial state is
        // Mounted), then the plugin re-uses the runner for the unmount
        // and the re-mount. argv_log ends with: [mount-args, unmount-args, mount-args-new].
        let rotated = SftpConnectionInfo {
            password: "rotated".to_string(),
            ..sample_info()
        };
        // Replace the plugin's stored info AND mount state so handle_packet
        // sees the rotated creds + active mount.
        plugin.set_connection("dev1", rotated.clone());
        plugin
            .re_mount_if_mounted("dev1", &rotated)
            .await
            .expect("re-mount");

        // The argv log should contain: sshfs-mount, fusermount-unmount, sshfs-mount.
        // (Re-mount always re-uses the tracked mount point; the unmount
        // is what tears the stale one down before the new one starts.)
        let log = argv_log.lock().unwrap();
        assert!(
            log.len() >= 3,
            "expected at least 3 spawns, got {}",
            log.len()
        );
        // First spawn is the initial mount.
        assert!(log[0].iter().any(|a| a == "password_stdin"));
        // Second spawn is the unmount (contains -u, NOT password_stdin).
        let is_unmount =
            log[1].iter().any(|a| a == "-u") && !log[1].iter().any(|a| a == "password_stdin");
        assert!(
            is_unmount,
            "second spawn should be the unmount: {:?}",
            log[1]
        );
        // Third spawn is the re-mount (contains the NEW password in stdin).
        assert!(log[2].iter().any(|a| a == "password_stdin"));
    }

    #[tokio::test]
    async fn unmount_unknown_device_is_a_noop() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let status = plugin
            .unmount_device("never-mounted")
            .await
            .expect("unmount");
        assert_eq!(status.state, MountState::Unmounted);
    }

    #[tokio::test]
    async fn cleanup_device_drops_connection_and_mount() {
        let runner = ScriptedRunner::always_succeed();
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        plugin.set_connection("dev1", sample_info());
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount");
        assert!(plugin.get_connection("dev1").is_some());
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);

        plugin.cleanup_device_with("dev1", |_| true).await;
        assert!(plugin.get_connection("dev1").is_none());
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
        // cleanup_device unmounts the tracked mount point.
        let log = argv_log.lock().unwrap();
        let last = log.last().expect("at least one spawn");
        assert!(last.iter().any(|a| a == "-u"));
    }

    /// A failed unmount must not be reported as unmounted: the mount is
    /// still there, and a state table that says "unmounted" hides a live
    /// mount from the API and from the startup sweep.
    #[tokio::test]
    async fn cleanup_device_keeps_the_mount_state_when_the_unmount_fails() {
        let runner = ScriptedRunner::with_outcomes(
            MountOutcome::Mounted,
            UnmountOutcome::Failed("fusermount3: mount is busy".to_string()),
        );
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount");
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);

        plugin.cleanup_device_with("dev1", |_| true).await;

        assert!(
            argv_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|argv| argv.iter().any(|a| a == "-u")),
            "cleanup must have tried the unmount"
        );
        assert_eq!(
            plugin.get_mount_status("dev1").state,
            MountState::Mounted,
            "a failed unmount of a live mount must not be reported as unmounted"
        );
    }

    /// A failed unmount of a path that is not mounted (the empty directory
    /// a failed mount leaves behind) is not a mount: the state is
    /// Unmounted.
    #[tokio::test]
    async fn cleanup_device_reports_unmounted_when_nothing_is_mounted() {
        let runner = ScriptedRunner::with_outcomes(
            MountOutcome::Mounted,
            UnmountOutcome::Failed("fusermount3: entry not found".to_string()),
        );
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount");

        plugin.cleanup_device_with("dev1", |_| false).await;

        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
        let log = argv_log.lock().unwrap();
        assert_eq!(log.len(), 1, "only the mount: nothing to unmount, {log:?}");
    }

    /// Runs each command after its delay: the mount, then any unmount. A
    /// plain unmount of a `busy` mount fails.
    struct SlowRunner {
        mount: std::time::Duration,
        unmount: std::time::Duration,
        busy: bool,
        ran: Arc<Mutex<Vec<String>>>,
    }

    impl CommandRunner for SlowRunner {
        fn which(&self, name: &str) -> Option<PathBuf> {
            Some(PathBuf::from(format!("/usr/bin/{name}")))
        }
        fn run_with_stdin(
            &self,
            program: &Path,
            args: &[OsString],
            _stdin_payload: Option<&str>,
        ) -> Result<CommandOutput> {
            let name = program.file_name().unwrap().to_string_lossy().into_owned();
            let is_mount = name == "sshfs";
            std::thread::sleep(if is_mount { self.mount } else { self.unmount });
            let flag = args[0].to_string_lossy().into_owned();
            let did = if is_mount { name } else { flag.clone() };
            self.ran.lock().unwrap().push(did);
            Ok(CommandOutput {
                status: i32::from(self.busy && flag == "-u"),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    type Ran = Arc<Mutex<Vec<String>>>;

    /// A plugin that waits 300 ms for commands taking this many ms.
    fn slow_plugin(mount: u64, unmount: u64, busy: bool) -> (SftpPlugin, Ran, tempfile::TempDir) {
        let ran = Ran::default();
        let dir = tempfile::TempDir::new().unwrap();
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SlowRunner {
                mount: std::time::Duration::from_millis(mount),
                unmount: std::time::Duration::from_millis(unmount),
                busy,
                ran: ran.clone(),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(300));
        (plugin, ran, dir)
    }

    /// The next event's `(available, mounted, has a mount point)`.
    async fn next_update(
        events: &mut tokio::sync::broadcast::Receiver<PluginEvent>,
    ) -> (bool, bool, bool) {
        let wait = std::time::Duration::from_secs(10);
        match tokio::time::timeout(wait, events.recv()).await {
            Ok(Ok(PluginEvent::SftpUpdate {
                available,
                mounted,
                mount_point,
                ..
            })) => (available, mounted, mount_point.is_some()),
            other => panic!("no update: {other:?}"),
        }
    }

    /// A mount something still has open must not outlive its device.
    #[tokio::test]
    async fn test_cleanup_detaches_a_busy_mount() {
        let (plugin, ran, _d) = slow_plugin(0, 0, true);
        plugin.mount_device("dev1", &sample_info()).await.unwrap();
        plugin.cleanup_device_with("dev1", |_| true).await;
        assert_eq!(*ran.lock().unwrap(), ["sshfs", "-u", "-uz"]);
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
    }

    /// sshfs can finish after the caller was told it timed out. The mount
    /// is there, so the state and every open page have to say so.
    #[tokio::test]
    async fn test_a_mount_that_finishes_late_is_reported() {
        let (plugin, ran, _d) = slow_plugin(1200, 0, false);
        let mut events = plugin.plugin_events.subscribe();
        plugin.set_connection("dev1", sample_info());
        let status = plugin.mount_device("dev1", &sample_info()).await.unwrap();
        assert!(matches!(status.state, MountState::Failed(_)));
        assert_eq!(next_update(&mut events).await, (true, false, true));
        assert_eq!(next_update(&mut events).await, (true, true, true));
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);
        assert_eq!(*ran.lock().unwrap(), ["sshfs"]);
    }

    /// The phone left, or logged in anew, while the mount was still going:
    /// nothing uses it any more, so it is released again.
    #[tokio::test]
    async fn test_a_late_mount_with_an_old_login_is_released() {
        let (plugin, ran, _d) = slow_plugin(1200, 0, false);
        plugin.set_connection("dev1", sample_info());
        plugin.mount_device("dev1", &sample_info()).await.unwrap();
        let newer = SftpConnectionInfo {
            password: "another".to_string(),
            ..sample_info()
        };
        plugin.set_connection("dev1", newer);
        // The lock is free once the late mount has been dealt with.
        while plugin.acquire_mount_lock("dev1").await.is_err() {}
        assert_eq!(*ran.lock().unwrap(), ["sshfs", "-u"]);
        let state = plugin.get_mount_status("dev1").state;
        assert!(matches!(state, MountState::Failed(_)), "{state:?}");
    }

    /// Open pages hear of an unmount, also one that finishes after the wait
    /// for it was over.
    #[tokio::test]
    async fn test_listeners_hear_of_every_unmount() {
        for late in [false, true] {
            let (plugin, _ran, _d) = slow_plugin(0, if late { 1200 } else { 0 }, false);
            plugin.set_connection("dev1", sample_info());
            plugin.mount_device("dev1", &sample_info()).await.unwrap();
            let mut events = plugin.plugin_events.subscribe();
            plugin.unmount_device("dev1").await.unwrap();
            if late {
                let state = plugin.get_mount_status("dev1").state;
                assert!(matches!(state, MountState::Failed(_)), "{state:?}");
                assert_eq!(next_update(&mut events).await, (true, false, false));
            }
            assert_eq!(next_update(&mut events).await, (false, false, false));
            assert!(plugin.get_connection("dev1").is_none(), "late: {late}");
            assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
        }
    }

    /// A disconnect takes the mount with it, in use or not, and says so.
    #[tokio::test]
    async fn test_a_disconnect_releases_a_busy_mount_and_tells_the_pages() {
        for slow in [0, 1200] {
            let (plugin, ran, _d) = slow_plugin(0, slow, true);
            plugin.mount_device("dev1", &sample_info()).await.unwrap();
            let mut events = plugin.plugin_events.subscribe();
            let login = Some(sample_info());
            plugin
                .cleanup_mount_on_disconnect("dev1", login, |_| true)
                .await;
            if slow > 0 {
                assert_eq!(next_update(&mut events).await, (false, true, false));
            }
            assert_eq!(next_update(&mut events).await, (false, false, false));
            assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
            assert_eq!(*ran.lock().unwrap(), ["sshfs", "-u", "-uz"]);
        }
    }

    /// The kernel lists a mount by its real path, whatever way the data
    /// directory was written.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_a_mount_is_looked_up_by_its_real_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let real = dir.path().canonicalize().unwrap();
        std::fs::create_dir(real.join("real")).unwrap();
        std::os::unix::fs::symlink(real.join("real"), real.join("link")).unwrap();
        assert_eq!(
            absolute(&real.join("link/sftp-x")),
            real.join("real/sftp-x")
        );
    }

    /// A mount that finishes while the disconnect waits for its lock has to
    /// be released too.
    #[tokio::test]
    async fn test_a_disconnect_looks_for_a_mount_once_it_has_the_lock() {
        static LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let (plugin, ran, _d) = slow_plugin(0, 0, false);
        let plugin = plugin.with_mount_timeout(std::time::Duration::from_secs(10));
        let busy = plugin.acquire_mount_lock("dev1").await.unwrap();
        let cleanup = plugin.cleanup_mount_on_disconnect("dev1", None, |_| {
            LIVE.load(std::sync::atomic::Ordering::SeqCst)
        });
        tokio::pin!(cleanup);
        // Runs the cleanup up to where it waits for the lock.
        tokio::select! {
            biased;
            () = &mut cleanup => panic!("did not wait for the lock"),
            () = std::future::ready(()) => {}
        }
        LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(busy);
        cleanup.await;
        assert_eq!(*ran.lock().unwrap(), ["-u"]);
    }

    /// ssh gives up on an unreachable phone before we stop waiting for it.
    #[test]
    fn test_ssh_gives_up_before_the_mount_wait_does() {
        assert!(mounter::CONNECT_TIMEOUT_SECS < MOUNT_TIMEOUT.as_secs());
    }

    #[tokio::test]
    async fn cleanup_device_idempotent() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        // Clean an already-clean device — must not panic, must not error.
        plugin.cleanup_device("never-seen").await;
        plugin.cleanup_device("never-seen").await;
    }

    #[tokio::test]
    async fn cleanup_all_unmounts_every_tracked_device() {
        let runner = ScriptedRunner::always_succeed();
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        // Two devices, both mounted.
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount1");
        plugin
            .mount_device("dev2", &sample_info())
            .await
            .expect("mount2");
        plugin.cleanup_all_with(|_| true).await;
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
        assert_eq!(plugin.get_mount_status("dev2").state, MountState::Unmounted);
        // The last two spawns should be the unmounts (cleanup_unmounts).
        let log = argv_log.lock().unwrap();
        let n = log.len();
        assert!(n >= 4, "expected at least 2 mounts + 2 unmounts, got {n}");
        for argset in &log[n - 2..] {
            assert!(argset.iter().any(|a| a == "-u"));
        }
    }

    #[tokio::test]
    async fn startup_sweep_releases_stale_mounts() {
        // The data dir has two stale sftp-* dirs from a previous crash.
        // The fake runner reports UnmountOutcome::Unmounted for them.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let mounts_dir = dir.path().join("mounts");
        std::fs::create_dir_all(mounts_dir.join("sftp-dev1")).unwrap();
        std::fs::create_dir_all(mounts_dir.join("sftp-dev2")).unwrap();
        // A non-sftp dir should be left alone.
        let other = mounts_dir.join("not-sftp");
        std::fs::create_dir_all(&other).unwrap();
        let argv_log = Arc::new(Mutex::new(Vec::new()));
        let runner = ScriptedRunner {
            sshfs_outcome: MountOutcome::Mounted,
            unmount_outcome: UnmountOutcome::Unmounted,
            argv_log: argv_log.clone(),
            stdin_log: Arc::new(Mutex::new(Vec::new())),
        };
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(runner),
        );
        let released = plugin.startup_sweep().await;
        assert_eq!(released.len(), 2, "two sftp-* dirs swept: {released:?}");
        // Stale dirs removed after unmount.
        assert!(!mounts_dir.join("sftp-dev1").exists());
        assert!(!mounts_dir.join("sftp-dev2").exists());
        // The unrelated dir is untouched.
        assert!(other.exists());
    }

    #[tokio::test]
    async fn startup_sweep_safe_when_mounts_dir_missing() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        // No mounts/ subdir at all.
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(ScriptedRunner::always_succeed()),
        );
        let released = plugin.startup_sweep().await;
        assert!(released.is_empty());
    }

    #[tokio::test]
    async fn startup_sweep_safe_when_sshfs_missing() {
        // sshfs is NOT on PATH: a startup sweep must still run for any
        // stale mounts left by a previous daemon. (kdeconnect-kde's
        // sweep is implicit in mounter construction; we make it explicit
        // because the cleanup here is "fusermount the previous mount
        // point", not "spawn sshfs again".)
        let dir = tempfile::TempDir::new().expect("tempdir");
        let mounts_dir = dir.path().join("mounts");
        std::fs::create_dir_all(mounts_dir.join("sftp-stale")).unwrap();
        // A runner that reports nothing on PATH for sshfs but still
        // answers fusermount calls.
        struct NoSshfsRunner;
        impl CommandRunner for NoSshfsRunner {
            fn which(&self, name: &str) -> Option<PathBuf> {
                if name == "sshfs" {
                    None
                } else {
                    Some(PathBuf::from(format!("/usr/bin/{name}")))
                }
            }
            fn run_with_stdin(
                &self,
                _program: &Path,
                _args: &[OsString],
                _stdin: Option<&str>,
            ) -> crate::utils::errors::Result<CommandOutput> {
                Ok(CommandOutput {
                    status: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(NoSshfsRunner),
        );
        let released = plugin.startup_sweep().await;
        assert_eq!(released.len(), 1);
        assert!(!mounts_dir.join("sftp-stale").exists());
    }

    #[test]
    fn sftp_plugin_name() {
        let plugin = SftpPlugin::new();
        assert_eq!(plugin.name(), "sftp");
    }

    #[test]
    fn sftp_capabilities() {
        let plugin = SftpPlugin::new();
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.sftp".to_string()));
        assert!(plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.sftp.request".to_string()));
    }

    #[tokio::test]
    async fn handle_sftp_packet_stores_info() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let packet = Packet::new(
            "kdeconnect.sftp".to_string(),
            serde_json::json!({
                "ip": "192.168.1.100",
                "port": 1740,
                "user": "kdeconnect",
                "password": "secretpassword",
                "path": "/storage/emulated/0",
                "multiPaths": ["/storage/emulated/0", "/storage/emulated/0/DCIM"],
                "pathNames": ["Internal Storage", "Camera pictures"]
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        let info = plugin
            .get_connection("device1")
            .expect("Value expected to be present");
        assert_eq!(info.ip, "192.168.1.100");
        assert_eq!(info.password, "secretpassword");
    }

    /// The exact wire envelope the Android app sends — every key the rust
    /// plugin reads (ip, port, user, password, path, multiPaths, pathNames)
    /// is present and matches the upstream-derived fixture at
    /// tests/fixtures/upstream-wire/sftp/credentials.json (cited against
    /// kdeconnect-android SftpPlugin.kt:126-137). The binary payload stream
    /// rides on a separate channel and is not asserted here.
    #[tokio::test]
    async fn test_credentials_packet_shape_matches_android() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/sftp/credentials.json"),
            )
            .expect("sftp/credentials.json"),
        )
        .expect("sftp/credentials.json parses");

        let packet = Packet::new("kdeconnect.sftp".to_string(), body.clone());
        plugin
            .handle_packet("device1", packet)
            .await
            .expect("handle_packet");

        let info = plugin
            .get_connection("device1")
            .expect("Value expected to be present");
        assert_eq!(info.ip, body["ip"].as_str().expect("ip"));
        assert_eq!(info.port, body["port"].as_u64().expect("port") as u16);
        assert_eq!(info.user, body["user"].as_str().expect("user"));
        assert_eq!(info.password, body["password"].as_str().expect("password"));
        assert_eq!(info.path, body["path"].as_str().expect("path"));
        assert_eq!(
            info.multi_paths,
            body["multiPaths"]
                .as_array()
                .expect("multiPaths")
                .iter()
                .map(|v| v.as_str().expect("multiPaths entry").to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            info.path_names,
            body["pathNames"]
                .as_array()
                .expect("pathNames")
                .iter()
                .map(|v| v.as_str().expect("pathNames entry").to_string())
                .collect::<Vec<_>>()
        );
    }

    fn server_stopped() -> Packet {
        let body = serde_json::from_str(include_str!(
            "../../../tests/fixtures/upstream-wire/sftp/server_not_running.json"
        ));
        Packet::new("kdeconnect.sftp".to_string(), body.unwrap())
    }

    /// `{"serverRunning": false}` is not a login. With nothing mounted it
    /// drops the stored one, tells listeners, and asks for nothing.
    #[tokio::test]
    async fn test_server_stopped_drops_the_login() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let reply = plugin.handle_packet("dev1", server_stopped()).await;
        assert!(reply.unwrap().is_none());
        assert!(plugin.get_connection("dev1").is_none(), "not a login");

        plugin.set_connection("dev1", sample_info());
        let running = serde_json::json!({"serverRunning": true});
        let running = Packet::new("kdeconnect.sftp".to_string(), running);
        assert!(plugin
            .handle_packet("dev1", running)
            .await
            .unwrap()
            .is_none());
        assert!(plugin.get_connection("dev1").is_some());

        let mut events = plugin.plugin_events.subscribe();
        let reply = plugin.handle_packet("dev1", server_stopped()).await;
        assert!(reply.unwrap().is_none(), "nothing is mounted");
        assert!(plugin.get_connection("dev1").is_none(), "stale login kept");
        let event = events.try_recv().expect("listeners are told");
        assert!(
            matches!(
                event,
                PluginEvent::SftpUpdate {
                    available: false,
                    mounted: false,
                    ..
                }
            ),
            "{event:?}"
        );
    }

    /// A mount is released at once, one new login is asked for however
    /// often the phone repeats itself, and that login mounts again.
    #[tokio::test]
    async fn test_server_stopped_restarts_a_mount() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let state = || plugin.get_mount_status("dev1").state;
        plugin.mount_device("dev1", &sample_info()).await.unwrap();

        let reply = plugin.handle_packet("dev1", server_stopped()).await;
        let reply = reply.unwrap().expect("a new login is asked for");
        assert_eq!(reply.len(), 1);
        assert_eq!(reply[0].packet_type, "kdeconnect.sftp.request");
        assert_eq!(state(), MountState::Unmounted, "the dead mount stayed");
        let again = plugin.handle_packet("dev1", server_stopped()).await;
        assert!(again.unwrap().is_none(), "asked twice for one mount");

        let login = || sftp_packet("192.168.1.5", "kdeconnect", "/");
        plugin.handle_packet("dev1", login()).await.unwrap();
        assert_eq!(state(), MountState::Mounted);
        plugin.unmount_device("dev1").await.unwrap();
        plugin.handle_packet("dev1", login()).await.unwrap();
        assert_eq!(state(), MountState::Unmounted, "mounted unasked");
    }

    /// A mount that cannot be released is not restarted: a new one on top
    /// of it would fail. It is still reported as mounted, and a later stop
    /// tries again, also when an earlier attempt left it `Failed`.
    #[tokio::test]
    async fn test_a_mount_that_will_not_release_is_not_restarted() {
        let runner = ScriptedRunner::with_outcomes(
            MountOutcome::Mounted,
            UnmountOutcome::Failed("busy".to_string()),
        );
        let (plugin, _d) = test_plugin_with_runner(runner);
        let state = || plugin.get_mount_status("dev1").state;
        for before in [MountState::Mounted, MountState::Failed("busy".into())] {
            plugin.set_connection("dev1", sample_info());
            plugin.set_mount_state("dev1", before);
            let reply = plugin.handle_server_stopped("dev1", |_| true).await;
            assert!(reply.is_none(), "{reply:?}");
            assert_eq!(state(), MountState::Mounted);
            assert!(!plugin.is_mounted_next("dev1"));
            assert!(plugin.get_connection("dev1").is_none(), "dead login kept");
        }
        // The tool failed because nothing was mounted: that is released.
        let reply = plugin.handle_server_stopped("dev1", |_| false).await;
        assert!(reply.is_some());
        assert_eq!(state(), MountState::Unmounted);
        // A failed mount with nothing there has nothing to restart.
        plugin.set_mount_state("dev1", MountState::Failed("no route".into()));
        let reply = plugin.handle_server_stopped("dev1", |_| false).await;
        assert!(reply.is_none());
    }

    /// The kernel escapes a mount path; a data directory with a space in it
    /// must still be found, or a live mount is taken for released.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_mountinfo_paths_are_compared_escaped() {
        let table = "36 35 0:50 / /run/a\\040b\\134c\\011d\\012e rw - fuse.sshfs x rw\n\
                     37 35 0:51 / /run/plain rw - fuse.sshfs x rw\n";
        assert!(mountinfo_lists(table, Path::new("/run/a b\\c\td\ne")));
        assert!(mountinfo_lists(table, Path::new("/run/plain")));
        assert!(!mountinfo_lists(table, Path::new("/run/a")));
        assert!(!mountinfo_lists(table, Path::new("/run/plai")));
    }

    /// The unmount a stopped server asks for can outlast its time limit,
    /// and the mount can be busy. Either way nothing is restarted, and
    /// listeners hear that the login is gone; the state follows the
    /// unmount when it does finish.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_slow_unmount_after_a_stop_is_recorded() {
        let dir = tempfile::TempDir::new().unwrap();
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(500),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(50));
        plugin.set_mount_state("dev1", MountState::Mounted);
        let mut events = plugin.plugin_events.subscribe();
        // The first stop times out; its unmount still holds the lock when
        // the second one arrives.
        for _ in 0..2 {
            plugin.set_connection("dev1", sample_info());
            while events.try_recv().is_ok() {}
            let reply = plugin.handle_server_stopped("dev1", |_| true).await;
            assert!(reply.is_none());
            assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);
            let event = format!("{:?}", events.try_recv().expect("listeners not told"));
            assert!(event.contains("available: false"), "{event}");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while plugin.get_mount_status("dev1").state == MountState::Mounted
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Unmounted);
    }

    /// A mount made while a restart waits for its login is the mount that
    /// restart wanted: the login must not mount a second time over it.
    #[tokio::test]
    async fn test_a_mount_settles_a_waiting_restart() {
        let runner =
            ScriptedRunner::with_outcomes(MountOutcome::Mounted, UnmountOutcome::Unmounted);
        let (plugin, _d) = test_plugin_with_runner(runner);
        plugin.mount_device("dev1", &sample_info()).await.unwrap();
        let reply = plugin.handle_server_stopped("dev1", |_| false).await;
        assert!(reply.is_some());
        assert!(plugin.is_mounted_next("dev1"));
        plugin.mount_device("dev1", &sample_info()).await.unwrap();
        assert!(!plugin.is_mounted_next("dev1"), "would mount twice");
    }

    /// An unmount the user asked for while the stop was being handled wins,
    /// whichever of the two gets the mount lock first; and one that comes
    /// in while the new login waits for the lock keeps it from mounting.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_user_unmount_beats_a_restart() {
        let dir = tempfile::TempDir::new().unwrap();
        let plugin = Arc::new(SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(100),
            }),
        ));
        let state = || plugin.get_mount_status("dev1").state;
        for stop_first in [true, false] {
            plugin.mount_device("dev1", &sample_info()).await.unwrap();
            let stop = plugin.handle_server_stopped("dev1", |_| false);
            let unmount = plugin.unmount_device("dev1");
            if stop_first {
                let _ = tokio::join!(biased; stop, unmount);
            } else {
                let _ = tokio::join!(biased; unmount, stop);
            }
            assert!(!plugin.is_mounted_next("dev1"), "{stop_first}");
        }

        plugin.mount_device("dev1", &sample_info()).await.unwrap();
        let reply = plugin.handle_server_stopped("dev1", |_| false).await;
        assert!(reply.is_some());
        let login = sample_info();
        let (_, finished) = tokio::join!(
            biased;
            plugin.unmount_device("dev1"),
            plugin.finish_restart("dev1", &login)
        );
        finished.unwrap();
        assert_eq!(state(), MountState::Unmounted, "mounted after the unmount");
    }

    /// The restart is forgotten when the phone refuses, the link drops, the
    /// user unmounts or the device is removed: a later login only mounts if
    /// someone asks.
    #[tokio::test]
    async fn test_a_restart_is_forgotten_when_it_is_called_off() {
        for called_off_by in ["error", "disconnect", "unmount", "cleanup"] {
            let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
            plugin.mount_device("dev1", &sample_info()).await.unwrap();
            let reply = plugin.handle_packet("dev1", server_stopped()).await;
            assert!(reply.unwrap().is_some());
            match called_off_by {
                "error" => {
                    let body = serde_json::json!({"errorMessage": "no permission"});
                    let packet = Packet::new("kdeconnect.sftp".to_string(), body);
                    plugin.handle_packet("dev1", packet).await.unwrap();
                }
                "disconnect" => plugin.on_disconnected("dev1").await,
                "unmount" => drop(plugin.unmount_device("dev1").await.unwrap()),
                _ => plugin.cleanup_device("dev1").await,
            }
            let login = sftp_packet("192.168.1.5", "kdeconnect", "/");
            plugin.handle_packet("dev1", login).await.unwrap();
            assert_eq!(
                plugin.get_mount_status("dev1").state,
                MountState::Unmounted,
                "{called_off_by}"
            );
        }
    }

    /// The path goes into a command line that systemd handles, so a login
    /// whose path holds a control character is not stored.
    #[tokio::test]
    async fn test_a_path_with_control_characters_is_refused() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        for path in [
            "/a\n[Service]\nExecStopPost=x",
            "/a\rb",
            "/a\0b",
            "/a\u{1b}[2J",
        ] {
            let login = sftp_packet("192.168.1.5", "kdeconnect", path);
            plugin.handle_packet("dev1", login).await.unwrap();
            assert!(plugin.get_connection("dev1").is_none(), "{path:?}");
        }
    }

    /// A login without a port, user or path is refused, not filled in.
    #[tokio::test]
    async fn test_a_login_with_a_missing_field_is_refused() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        for field in ["port", "user", "path"] {
            let mut packet = sftp_packet("192.168.1.5", "kdeconnect", "/");
            packet.body.as_object_mut().unwrap().remove(field);
            assert!(
                plugin.handle_packet("dev1", packet).await.is_err(),
                "{field}"
            );
            assert!(plugin.get_connection("dev1").is_none(), "{field}");
        }
    }

    #[tokio::test]
    async fn handle_sftp_error_does_not_store() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let packet = Packet::new(
            "kdeconnect.sftp".to_string(),
            serde_json::json!({
                "errorMessage": "No storage locations configured"
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert!(plugin.get_connection("device1").is_none());
    }

    #[test]
    fn request_sftp_packet() {
        let plugin = SftpPlugin::new();
        let packet = plugin.request_sftp("device1");
        assert_eq!(packet.packet_type, "kdeconnect.sftp.request");
        assert_eq!(
            packet.body.get("startBrowsing"),
            Some(&serde_json::json!(true))
        );
    }

    #[tokio::test]
    async fn disconnect_stale_record_without_live_mount_clears_without_unmount() {
        let runner = ScriptedRunner::with_outcomes(
            MountOutcome::Mounted,
            UnmountOutcome::Failed("not mounted".to_string()),
        );
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        let mount_point = plugin.mount_point("stale");
        std::fs::create_dir_all(&mount_point).expect("stale mount directory");
        plugin.set_mount_state("stale", MountState::Mounted);

        plugin.on_disconnected("stale").await;

        assert!(argv_log.lock().unwrap().is_empty());
        assert_eq!(
            plugin.get_mount_status("stale").state,
            MountState::Unmounted
        );
    }

    #[tokio::test]
    async fn disconnect_failed_live_unmount_keeps_state_for_retry() {
        let runner = ScriptedRunner::with_outcomes(
            MountOutcome::Mounted,
            UnmountOutcome::Failed("busy".to_string()),
        );
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        plugin.set_mount_state("live", MountState::Mounted);
        std::fs::create_dir_all(plugin.mount_point("live")).expect("live mount directory");

        plugin
            .cleanup_mount_on_disconnect("live", None, |_| true)
            .await;

        assert_eq!(argv_log.lock().unwrap().len(), 2, "-u, then -uz");
        assert_eq!(plugin.get_mount_status("live").state, MountState::Mounted);
    }

    #[tokio::test]
    async fn disconnected_clears_connection_and_mount() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let packet = Packet::new(
            "kdeconnect.sftp".to_string(),
            serde_json::json!({
                "ip": "192.168.1.100",
                "port": 1740,
                "user": "kdeconnect",
                "password": "secret",
                "path": "/"
            }),
        );
        plugin
            .handle_packet("device1", packet)
            .await
            .expect("handle_packet");
        plugin
            .mount_device("device1", &plugin.get_connection("device1").unwrap())
            .await
            .expect("mount");
        assert_eq!(
            plugin.get_mount_status("device1").state,
            MountState::Mounted
        );
        plugin.on_disconnected("device1").await;
        assert!(plugin.get_connection("device1").is_none());
        assert_eq!(
            plugin.get_mount_status("device1").state,
            MountState::Unmounted
        );
    }

    /// PR #40 review (cubic-dev P1): a device that reconnects while the old
    /// connection's disconnect cleanup is still pending mounts the same
    /// `sftp-<device>` path. The stale cleanup must recognize the newer
    /// connection superseded it and stand down — unmounting would release
    /// the replacement's live mount.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_cleanup_does_not_unmount_a_replacement_mount() {
        // LINK_PEER_ID holds a live link: the device already reconnected
        // before the old teardown's cleanup gets to run.
        let (cm, _server, _t) = cm_with_live_link().await;
        let runner = ScriptedRunner::always_succeed();
        let argv_log = runner.argv_log.clone();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                8, "test",
            )),
            dir.path().to_path_buf(),
            Arc::new(runner),
        )
        .with_connection_manager(cm);
        plugin.set_mount_state(LINK_PEER_ID, MountState::Mounted);
        std::fs::create_dir_all(plugin.mount_point(LINK_PEER_ID)).expect("mount directory");

        plugin
            .cleanup_mount_on_disconnect(LINK_PEER_ID, None, |_| true)
            .await;

        assert_eq!(
            plugin.get_mount_status(LINK_PEER_ID).state,
            MountState::Mounted
        );
        let log = argv_log.lock().unwrap();
        assert!(
            log.is_empty(),
            "stale disconnect cleanup ran fusermount on the replacement's mount: {log:?}"
        );
    }

    /// Same race from the other side: when the disconnect cleanup wins the
    /// device first, the replacement mount must wait for the in-flight
    /// unmount instead of mounting into it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replacement_mount_waits_for_in_flight_disconnect_unmount() {
        /// Records mount/unmount phase order and sleeps like a slow
        /// fusermount so the two operations overlap unless serialized.
        struct OrderingRunner {
            events: Arc<Mutex<Vec<&'static str>>>,
            sleep_for: std::time::Duration,
            // notify_one: a permit survives an early fire (PR #40's
            // registry test hung on notify_waiters' lost wake).
            unmount_started: Arc<tokio::sync::Notify>,
        }

        impl CommandRunner for OrderingRunner {
            fn which(&self, name: &str) -> Option<PathBuf> {
                Some(PathBuf::from(format!("/usr/bin/{name}")))
            }

            fn run_with_stdin(
                &self,
                _program: &Path,
                args: &[OsString],
                _stdin: Option<&str>,
            ) -> Result<CommandOutput> {
                let is_mount = args.iter().any(|a| a.to_string_lossy().contains('@'));
                let (start, end) = if is_mount {
                    ("mount-start", "mount-end")
                } else {
                    ("unmount-start", "unmount-end")
                };
                self.events.lock().unwrap().push(start);
                if !is_mount {
                    self.unmount_started.notify_one();
                }
                std::thread::sleep(self.sleep_for);
                self.events.lock().unwrap().push(end);
                Ok(CommandOutput {
                    status: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let unmount_started = Arc::new(tokio::sync::Notify::new());
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = Arc::new(
            SftpPlugin::with_mounter(
                Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                    8, "test",
                )),
                dir.path().to_path_buf(),
                Arc::new(OrderingRunner {
                    events: events.clone(),
                    sleep_for: std::time::Duration::from_millis(300),
                    unmount_started: unmount_started.clone(),
                }),
            )
            .with_mount_timeout(std::time::Duration::from_secs(5)),
        );
        plugin.set_mount_state("dev1", MountState::Mounted);

        // Register the readiness waiter BEFORE spawning so the notify
        // can't be lost, then wait until the cleanup's unmount is
        // actually running (holds the device's mount lock).
        let started_fut = unmount_started.notified();
        tokio::pin!(started_fut);
        started_fut.as_mut().enable();
        let c = plugin.clone();
        let cleanup = tokio::spawn(async move {
            c.cleanup_mount_on_disconnect("dev1", None, |_| true).await;
        });
        started_fut.await;

        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("replacement mount");
        cleanup.await.expect("cleanup completes");

        assert_eq!(plugin.get_mount_status("dev1").state, MountState::Mounted);
        let ev = events.lock().unwrap();
        let mount_start = ev
            .iter()
            .position(|e| *e == "mount-start")
            .expect("mount ran");
        let unmount_end = ev
            .iter()
            .position(|e| *e == "unmount-end")
            .expect("unmount ran");
        assert!(
            mount_start > unmount_end,
            "replacement mount started before the in-flight unmount finished: {ev:?}"
        );
    }

    /// PR #40 review round 3 (coderabbit): a previous operation draining
    /// under the device lock must not block the next caller indefinitely;
    /// acquisition is bounded by `mount_timeout` and fails retryable.
    #[tokio::test]
    async fn mount_lock_acquisition_times_out_instead_of_blocking_indefinitely() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let plugin = plugin.with_mount_timeout(std::time::Duration::from_millis(50));
        // Hold the device's lock like an orphaned operation still draining.
        let busy = plugin.mount_lock_for("dev1").lock_owned().await;
        let info = sample_info();
        let started = std::time::Instant::now();
        let call = plugin.mount_device("dev1", &info);
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), call).await;
        let status = result
            .expect("mount_device must not wait out a draining lock")
            .expect("status");
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        let failed_draining = match &status.state {
            MountState::Failed(msg) => msg.contains("still draining"),
            _ => false,
        };
        assert!(
            failed_draining,
            "expected a retryable 'still draining' failure, got {:?}",
            status.state
        );
        drop(busy);
    }

    /// PR #40 review round 3 (cubic-dev P1): a startup-sweep unmount that
    /// timed out keeps running after the sweep returns; the sweep must
    /// keep the path excluded until it exits, so a new connection's mount
    /// waits for the drain instead of being released by the late
    /// fusermount.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_sweep_timeout_keeps_path_excluded_until_orphan_exits() {
        /// Records mount/unmount phase order and sleeps like a slow
        /// fusermount so the sweep times out while the unmount runs.
        struct OrderingRunner {
            events: Arc<Mutex<Vec<&'static str>>>,
            sleep_for: std::time::Duration,
        }

        impl CommandRunner for OrderingRunner {
            fn which(&self, name: &str) -> Option<PathBuf> {
                Some(PathBuf::from(format!("/usr/bin/{name}")))
            }

            fn run_with_stdin(
                &self,
                _program: &Path,
                args: &[OsString],
                _stdin: Option<&str>,
            ) -> Result<CommandOutput> {
                let is_mount = args.iter().any(|a| a.to_string_lossy().contains('@'));
                let (start, end) = if is_mount {
                    ("mount-start", "mount-end")
                } else {
                    ("unmount-start", "unmount-end")
                };
                self.events.lock().unwrap().push(start);
                std::thread::sleep(self.sleep_for);
                self.events.lock().unwrap().push(end);
                Ok(CommandOutput {
                    status: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        // 300 ms unmount, 200 ms mount_timeout: the sweep returns at
        // ~200 ms while the orphan drains until ~300 ms.
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = Arc::new(
            SftpPlugin::with_mounter(
                Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
                    8, "test",
                )),
                dir.path().to_path_buf(),
                Arc::new(OrderingRunner {
                    events: events.clone(),
                    sleep_for: std::time::Duration::from_millis(300),
                }),
            )
            .with_mount_timeout(std::time::Duration::from_millis(200)),
        );
        std::fs::create_dir_all(dir.path().join("mounts").join("sftp-dev1"))
            .expect("leftover mount dir");

        let released = plugin.startup_sweep().await;
        assert!(
            released.iter().any(|r| r.ends_with(":failed")),
            "expected the timed-out sweep unmount to report failed: {released:?}"
        );

        // The orphan still owns the path; a new connection's mount must
        // wait for it instead of racing it.
        plugin
            .mount_device("dev1", &sample_info())
            .await
            .expect("mount after drain");
        let ev = events.lock().unwrap();
        let mount_start = ev
            .iter()
            .position(|e| *e == "mount-start")
            .expect("mount ran");
        let unmount_end = ev
            .iter()
            .position(|e| *e == "unmount-end")
            .expect("unmount ran");
        assert!(
            mount_start > unmount_end,
            "new mount raced the sweep's orphaned unmount: {ev:?}"
        );
    }

    /// PR #40 review round 3 (cubic-dev P1): re_mount_if_mounted checked
    /// the state before acquiring the device lock; another cleanup could
    /// unmount the device in between and the rotation would resurrect a
    /// dead session. The state check must happen under the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn re_mount_stands_down_when_state_changed_before_lock() {
        let runner = ScriptedRunner::always_succeed();
        let argv_log = runner.argv_log.clone();
        let (plugin, _d) = test_plugin_with_runner(runner);
        let plugin = Arc::new(plugin);
        plugin.set_mount_state("dev1", MountState::Mounted);

        // Hold the device lock so re_mount blocks on acquisition.
        let busy = plugin.mount_lock_for("dev1").lock_owned().await;
        let p = plugin.clone();
        let info = sample_info();
        let task = tokio::spawn(async move { p.re_mount_if_mounted("dev1", &info).await });
        // While it waits, another cleanup unmounts the device.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        plugin.set_mount_state("dev1", MountState::Unmounted);
        drop(busy);

        let status = task.await.expect("re_mount completes").expect("status");
        assert!(
            matches!(status.state, MountState::Unmounted),
            "expected the current (unmounted) state, got {:?}",
            status.state
        );
        let log = argv_log.lock().unwrap();
        assert!(
            log.is_empty(),
            "re_mount touched the mount path of an already-unmounted device: {log:?}"
        );
    }

    /// PR #40 review round 3 (cubic-dev P3): the remount abort path
    /// (previous unmount still draining) must broadcast the Failed state
    /// like every other transition.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remount_abort_broadcasts_failed_state() {
        let broadcaster = Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
            8, "test",
        ));
        let mut events_rx = broadcaster.subscribe();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let plugin = SftpPlugin::with_mounter(
            broadcaster.clone(),
            dir.path().to_path_buf(),
            Arc::new(SleepyRunner {
                sleep_for: std::time::Duration::from_millis(300),
            }),
        )
        .with_mount_timeout(std::time::Duration::from_millis(50));
        plugin.set_mount_state("dev1", MountState::Mounted);

        let status = plugin
            .re_mount_if_mounted("dev1", &sample_info())
            .await
            .expect("status");
        let failed_draining = match &status.state {
            MountState::Failed(msg) => msg.contains("still draining"),
            _ => false,
        };
        assert!(
            failed_draining,
            "expected draining abort, got {:?}",
            status.state
        );

        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events_rx.recv())
            .await
            .expect("the Failed state must be broadcast")
            .expect("event");
        assert!(
            matches!(event, PluginEvent::SftpUpdate { ref device_id, mounted: false, .. } if device_id == "dev1"),
            "expected an SftpUpdate for dev1, got {event:?}"
        );
    }

    /// PR #40 review round 2 (cubic-dev P2): device ids arrive from the
    /// LAN; without pruning, every id that ever mounted or cleaned up
    /// would leave a permanent entry in `mount_locks`.
    #[tokio::test]
    async fn mount_locks_are_pruned_when_no_longer_held() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());
        let gone = plugin.mount_lock_for("dev-gone");
        assert_eq!(plugin.mount_locks.lock().unwrap().len(), 1);
        drop(gone);
        // The next lookup prunes the orphaned entry while inserting its own.
        let _here = plugin.mount_lock_for("dev-here");
        let locks = plugin.mount_locks.lock().unwrap();
        assert!(
            locks.get("dev-gone").is_none(),
            "orphaned mount-lock entry was not pruned"
        );
        assert!(locks.contains_key("dev-here"));
    }

    /// Audit §C, R3: the customer-shaped test. The SFTP plugin's
    /// `on_disconnected` is the FIRST thing a stale teardown reaches:
    /// it removes the device's credential row from `connections` and
    /// then calls `cleanup_mount_on_disconnect`. Today the mount
    /// path's inner guard (`:727`) catches the live-replacement case,
    /// but the `connections.remove` already happened — the replacement
    /// then has no creds to work with until the next
    /// `kdeconnect.sftp` packet. Post-fix: the registry-level guard
    /// short-circuits before the plugin sees the teardown at all.
    ///
    /// Mirrors the audit's framing: a replacement is live, the
    /// credentials row is planted for it, a stale teardown arrives.
    /// Asserts the planted creds survive.
    #[tokio::test]
    async fn test_stale_teardown_does_not_wipe_replacement_credentials() {
        let (plugin, _d) = test_plugin_with_runner(ScriptedRunner::always_succeed());

        // Plant the replacement's freshly-stored credentials BEFORE
        // moving the plugin into the registry — the SFTP plugin's
        // `connections` table is the asset the stale teardown used to
        // wipe.
        let planted = sample_info();
        plugin.plant_connection_for_test("dev-1", planted.clone());

        // Mark a live replacement generation on the connection manager.
        let certs = Arc::new(crate::protocol::CertificateManager::new(
            _d.path().to_path_buf(),
        ));
        certs.init().expect("Value expected to be present");
        let cm = Arc::new(
            crate::protocol::ConnectionManager::new(certs).expect("Value expected to be present"),
        );
        cm.mark_generation_for_test("dev-1", 7);

        // Wire the plugin's connection manager and exercise the
        // registry-level guard via the registry's notify_disconnected.
        let plugin = Arc::new(plugin.with_connection_manager(cm.clone()));
        let trait_obj: Arc<dyn crate::plugins::Plugin> = plugin.clone();
        let registry = crate::plugins::PluginRegistry::new().with_connection_manager(cm.clone());
        registry.register(trait_obj).await;

        registry.notify_disconnected("dev-1").await;

        // The replacement's credentials row must still be there. We
        // reach the inner SFTP plugin via the Arc<SftpPlugin> we
        // kept before wrapping as a trait object — the credentials
        // table lives in shared state, both Arcs see it.
        let survivor = plugin.get_connection("dev-1");
        assert!(
            survivor.is_some(),
            "the replacement's freshly-stored credentials were wiped by the stale teardown"
        );
        let survivor = survivor.expect("presence checked above");
        assert_eq!(
            survivor.password, planted.password,
            "the replacement's password was clobbered by the stale teardown"
        );
    }
}
