//! Find This Device plugin
//!
//! Single Responsibility: Ring THIS machine when the paired phone asks —
//! the desktop-side counterpart of the findmyphone plugin (phone rings the
//! desktop instead of the desktop ringing the phone). The two plugins share
//! one packet type in opposite roles, exactly like upstream
//! (kdeconnect-kde plugins/findthisdevice/kdeconnect_findthisdevice.json:
//! SupportedPacketType = ["kdeconnect.findmyphone.request"],
//! OutgoingPacketType = []).
//!
//! Wire shape: the request has an EMPTY body — the desktop
//! findmyphoneplugin.cpp:17-21 sends `{}` and findthisdeviceplugin.cpp:25
//! ignores the contents entirely, so we do too.
//!
//! Action (findthisdeviceplugin.cpp:29-80): play a sound, with the outputs
//! unmuted and loud enough, and as they were afterwards. The sound is the device's `ring_sound` setting; by
//! default it is KDE Connect's own, the Oxygen theme's phone ring, looked up
//! where upstream looks (findthisdevicehelper.cpp:27-54). Differences from
//! upstream, documented:
//! - A sound that is gone or will not play is followed by the next: the one
//!   that was set, the Oxygen ring, and an alarm built into the daemon
//!   (assets/findthisdevice-alarm.wav, generated in-repo). Upstream stays
//!   silent, which does not help to find a computer.
//! - It rings until the computer is found, as GSConnect does
//!   (src/service/plugins/findmyphone.js:144-202): until somebody presses
//!   Stop in the popup or on the web page, presses a key, moves the mouse,
//!   or asks for it again on the device. Upstream plays the sound once,
//!   which the `ring_until_found` setting goes back to.
//!
//! The player is the first available of pw-play / paplay / ffplay / aplay;
//! with none of them (or no pactl/PA at all) the plugin degrades to a log
//! event, mousepad/clipboard-style.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock as StdRwLock};
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::desktop_popup::{DesktopPopups, Popup, Stays};
use super::events::{PluginEvent, PluginEventBroadcaster};
use super::plugin::Plugin;
use super::systemvolume::backend;

/// The generated two-tone alarm, embedded so the daemon never depends on an
/// asset install path. Written to a temp file at play time because every
/// player we shell out to takes a path.
const ALARM_WAV: &[u8] = include_bytes!("../../assets/findthisdevice-alarm.wav");

/// The ring-action seam. The real impl shells out to pactl + a player;
/// tests drive a mock. Mirrors the clipboard/mpris/pausemusic backend
/// split: detection is lazy and everything degrades to a log event.
#[async_trait::async_trait]
pub(crate) trait RingBackend: Send + Sync {
    /// Play `sound`, or the default one, once or again and again, with the
    /// outputs loud enough, until `stop`. Returns false when nothing could
    /// be played.
    async fn ring(&self, sound: Option<&Path>, again: bool, stop: &CancellationToken) -> bool;
}

/// Who may be at this computer.
#[async_trait::async_trait]
pub(crate) trait Finder: Send + Sync {
    /// Resolves when somebody touches keyboard or mouse.
    async fn touched(&self);
}

/// Between one time and the next, as a phone rings.
const PAUSE: Duration = Duration::from_secs(1);
const STOP: &str = "stop";

pub struct FindThisDevicePlugin {
    backend: StdRwLock<Option<Arc<dyn RingBackend>>>,
    /// The device it rings for, and what stops it: one alarm at a time.
    /// Whoever changes it says so before another can.
    ringing: watch::Sender<Option<(String, CancellationToken)>>,
    /// How many times each device was unpaired or had this turned off.
    forgotten: std::sync::Mutex<HashMap<String, u64>>,
    device_settings: Arc<super::DeviceSettingsStore>,
    popups: Arc<DesktopPopups>,
    events: Arc<PluginEventBroadcaster>,
    /// None until [`Self::enable_session_backend`]: the tests do not listen
    /// to the keyboard of whoever runs them.
    finder: OnceLock<Arc<dyn Finder>>,
}

impl Default for FindThisDevicePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl FindThisDevicePlugin {
    pub fn new() -> Self {
        Self {
            backend: StdRwLock::new(Some(Arc::new(ProcessRingBackend::new(Arc::default())))),
            ringing: watch::Sender::new(None),
            forgotten: std::sync::Mutex::default(),
            device_settings: Arc::default(),
            popups: Arc::default(),
            events: Arc::new(PluginEventBroadcaster::new(1, "plugin")),
            finder: OnceLock::new(),
        }
    }

    pub fn with_popups(mut self, popups: Arc<DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }

    pub fn with_events(mut self, events: Arc<PluginEventBroadcaster>) -> Self {
        self.events = events;
        self
    }

    /// Called from the production entry point only.
    pub fn enable_session_backend(&self) {
        let _ = self.finder.set(Arc::new(super::desktop_session::Touched));
    }

    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
        self
    }

    pub fn with_output_mutes(self, mutes: Arc<super::OutputMutes>) -> Self {
        *self.backend.write().unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(ProcessRingBackend::new(mutes)));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_backend(self, backend: Arc<dyn RingBackend>) -> Self {
        if let Ok(mut guard) = self.backend.write() {
            *guard = Some(backend);
        }
        self
    }

    fn backend(&self) -> Option<Arc<dyn RingBackend>> {
        self.backend
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Ring as `device_id` is set to, `until_found` or once, without waiting
    /// for the end. False when this computer is ringing already, or cannot.
    pub async fn ring_for(&self, device_id: &str, until_found: bool) -> bool {
        let forgotten = self.times_forgotten(device_id);
        // What was stopped may still be putting the outputs back.
        let mut ringing = self.ringing.subscribe();
        let _ = ringing.wait_for(|now| now.is_none() || rings(now)).await;
        let Some(backend) = self.backend() else {
            warn!(
                device_id = %device_id,
                event = "findthisdevice_no_backend",
                "Find-this-device requested but no ring backend available"
            );
            return false;
        };
        let stop = CancellationToken::new();
        let begins = self.ringing.send_if_modified(|ringing| {
            // Looked at again: the daemon may have ended since, or the
            // device been unpaired.
            if ringing.is_some()
                || self.backend().is_none()
                || self.times_forgotten(device_id) != forgotten
            {
                return false;
            }
            *ringing = Some((device_id.to_string(), stop.clone()));
            self.events.broadcast(PluginEvent::Ringing {
                device_id: device_id.to_string(),
                ringing: true,
            });
            true
        });
        if !begins {
            debug!(device_id = %device_id, event = "findthisdevice_not_begun", "Already ringing, or not to ring any more");
            return false;
        }
        info!(
            device_id = %device_id,
            until_found,
            event = "findthisdevice_ring",
            "Find-this-device requested, playing alarm"
        );
        // Also after a panic: else it could never ring again.
        let over = Over {
            ringing: self.ringing.clone(),
            events: self.events.clone(),
        };
        let sound = self.device_settings.get(device_id).ring_sound;
        if until_found {
            self.stop_when_found(device_id, &stop);
        }
        tokio::spawn(async move {
            // Whatever waits for it to end sees that it did.
            let _ended = stop.clone().drop_guard();
            let _over = over;
            let sound = sound.as_deref().map(Path::new);
            if !backend.ring(sound, until_found, &stop).await {
                warn!(
                    event = "findthisdevice_ring_failed",
                    "The alarm did not play"
                );
            }
        });
        true
    }

    fn times_forgotten(&self, device_id: &str) -> u64 {
        let forgotten = self.forgotten.lock().unwrap_or_else(|e| e.into_inner());
        forgotten.get(device_id).copied().unwrap_or(0)
    }

    fn stop_when_found(&self, device_id: &str, stop: &CancellationToken) {
        let popups = self.popups.clone();
        let (device_id, ended) = (device_id.to_string(), stop.clone());
        tokio::spawn(async move {
            let Some(name) = popups.device_name(&device_id).await else {
                return;
            };
            let popup = Popup {
                summary: tr!("{name} is looking for this computer", name),
                body: tr!("It rings until it is found.").to_string(),
                buttons: vec![(STOP, tr!("Stop"))],
                stays: Stays::OnScreen,
                ..Popup::default()
            };
            let pressed = popups.ask(&device_id, popup, ended.clone()).await;
            if pressed.as_deref() == Some(STOP) {
                ended.cancel();
            }
        });
        if let Some(finder) = self.finder.get().cloned() {
            let stop = stop.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = finder.touched() => stop.cancel(),
                    () = stop.cancelled() => {}
                }
            });
        }
    }

    /// The device this computer rings for.
    pub fn ringing_for(&self) -> Option<String> {
        let ringing = self.ringing.borrow();
        if !rings(&ringing) {
            return None;
        }
        ringing.as_ref().map(|(device_id, _)| device_id.clone())
    }

    /// It is found. Whether it was ringing.
    pub fn stop(&self) -> bool {
        let ringing = self.ringing.borrow();
        let rang = rings(&ringing);
        if let Some((_, stop)) = ringing.as_ref() {
            stop.cancel();
        }
        rang
    }

    /// The daemon ends: nothing rings any more, and the outputs are as they
    /// were before.
    pub async fn end(&self) {
        *self.backend.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.stop();
        let _ = self.ringing.subscribe().wait_for(Option::is_none).await;
    }
}

/// Whether it can be heard: a moment after it was stopped it is over too.
fn rings(ringing: &Option<(String, CancellationToken)>) -> bool {
    ringing
        .as_ref()
        .is_some_and(|(_, stop)| !stop.is_cancelled())
}

/// Dropped when the ringing is over.
struct Over {
    ringing: watch::Sender<Option<(String, CancellationToken)>>,
    events: Arc<PluginEventBroadcaster>,
}

impl Drop for Over {
    fn drop(&mut self) {
        self.ringing.send_modify(|ringing| {
            if let Some((device_id, _)) = ringing.take() {
                self.events.broadcast(PluginEvent::Ringing {
                    device_id,
                    ringing: false,
                });
            }
        });
    }
}

#[async_trait::async_trait]
impl Plugin for FindThisDevicePlugin {
    fn name(&self) -> &str {
        "findthisdevice"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        // kdeconnect-kde kdeconnect_findthisdevice.json
        // X-KdeConnect-SupportedPacketType.
        vec!["kdeconnect.findmyphone.request".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // kdeconnect_findthisdevice.json X-KdeConnect-OutgoingPacketType: [].
        vec![]
    }

    async fn handle_packet(&self, device_id: &str, _packet: Packet) -> Result<Option<Vec<Packet>>> {
        // The body is ignored, as upstream (findthisdeviceplugin.cpp:29
        // takes the packet as unused). Asked for while it rings, it stops
        // (findmyphone.js:60-66): the way out when the screen is locked.
        if !self.stop() {
            let until_found = self.device_settings.get(device_id).ring_until_found;
            self.ring_for(device_id, until_found).await;
        }
        Ok(None)
    }

    /// Nothing rings for a device that is not to ring this computer.
    async fn forget(&self, device_id: &str) {
        // First, for one that waits to ring.
        *self
            .forgotten
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(device_id.to_string())
            .or_default() += 1;
        if let Some((by, stop)) = self.ringing.borrow().as_ref() {
            if by == device_id {
                stop.cancel();
            }
        }
    }
}

/// An audio player: its binary and the arguments before the file.
type Player = (&'static str, &'static [&'static str]);

/// Real backend: best-effort unmute, play the first sound an installed
/// player can, restore the mutes afterwards.
struct ProcessRingBackend {
    // `Arc`-wrapped (not a bare `std::sync::Mutex` field) so `ring()` can
    // clone a 'static handle and hand it to `spawn_blocking` — the
    // temp-file creation + write is blocking I/O and must not run
    // directly on the async task (see `alarm_path_blocking`'s doc).
    alarm_file: Arc<std::sync::Mutex<Option<Arc<tempfile::NamedTempFile>>>>,
    /// Shared with pausemusic, which mutes for a call.
    mutes: Arc<super::OutputMutes>,
}

impl ProcessRingBackend {
    fn new(mutes: Arc<super::OutputMutes>) -> Self {
        Self {
            alarm_file: Arc::new(std::sync::Mutex::new(None)),
            mutes,
        }
    }

    /// Free function (not `&self`) so it can be moved into
    /// `tokio::task::spawn_blocking` with only an owned `Arc` clone of
    /// the cache, not a borrow of `self` — `spawn_blocking`'s closure
    /// must be `'static`. Creates and writes the alarm temp file on
    /// first use (blocking `tempfile`/`std::fs::write`), then caches the
    /// handle for every ring after.
    fn alarm_path_blocking(
        alarm_file: &std::sync::Mutex<Option<Arc<tempfile::NamedTempFile>>>,
    ) -> Option<PathBuf> {
        let mut guard = alarm_file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref tf) = *guard {
            return Some(tf.path().to_path_buf());
        }
        match tempfile::Builder::new()
            .prefix("rust-connect-alarm-")
            .suffix(".wav")
            .tempfile()
        {
            Ok(tf) => {
                let path = tf.path().to_path_buf();
                if let Err(e) = std::fs::write(&path, ALARM_WAV) {
                    warn!(error = %e, event = "findthisdevice_temp_write_failed", "Cannot write alarm temp file");
                    return None;
                }
                *guard = Some(Arc::new(tf));
                Some(path)
            }
            Err(e) => {
                warn!(error = %e, event = "findthisdevice_temp_create_failed", "Cannot create alarm temp file");
                None
            }
        }
    }

    /// The player priority table (Task 1.6 Backend D "verify + pin", vk
    /// #1010): pw-play and paplay take the file bare; ffplay/aplay need
    /// flags to stay non-interactive and quiet. Order is pw-play > paplay >
    /// ffplay > aplay — PipeWire/PulseAudio native tools first, then the
    /// generic media player, then the bare-ALSA fallback.
    const PLAYER_CANDIDATES: [Player; 4] = [
        ("pw-play", &[]),
        ("paplay", &[]),
        ("ffplay", &["-nodisp", "-autoexit", "-loglevel", "quiet"]),
        ("aplay", &["-q"]),
    ];

    /// The available candidates, in `PLAYER_CANDIDATES` priority order.
    /// Pure: takes each candidate's PATH-availability as input, so the
    /// order is testable whatever the test host has installed.
    fn choose_players(available: [bool; 4]) -> Vec<Player> {
        Self::PLAYER_CANDIDATES
            .iter()
            .zip(available)
            .filter(|(_, avail)| *avail)
            .map(|(player, _)| *player)
            .collect()
    }

    /// Every player found on PATH, best first.
    fn players() -> Vec<Player> {
        Self::choose_players(Self::PLAYER_CANDIDATES.map(|(bin, _)| which_exists(bin)))
    }

    /// What to play, best first: the sound that was set, KDE Connect's own
    /// where it is installed, the built-in alarm.
    fn sounds(
        set: Option<&Path>,
        data_dirs: impl IntoIterator<Item = PathBuf>,
        built_in: Option<PathBuf>,
    ) -> Vec<PathBuf> {
        let oxygen = data_dirs
            .into_iter()
            .map(|dir| dir.join("sounds/Oxygen-Im-Phone-Ring.ogg"));
        set.map(Path::to_path_buf)
            .into_iter()
            .chain(oxygen.filter(|file| file.is_file()).take(1))
            .chain(built_in)
            .collect()
    }
}

/// `$XDG_DATA_HOME`, then `$XDG_DATA_DIRS`, with their defaults.
pub(super) fn data_dirs() -> Vec<PathBuf> {
    let shared = std::env::var_os("XDG_DATA_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs::data_dir()
        .into_iter()
        .chain(std::env::split_paths(&shared))
        .collect()
}

/// The players for `sound`. aplay knows WAV only, and plays anything else
/// as noise.
fn players_for(sound: &Path, players: &[Player]) -> Vec<Player> {
    let wav = sound
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
    players
        .iter()
        .filter(|(player, _)| wav || *player != "aplay")
        .copied()
        .collect()
}

/// Play the first of `sounds` that any of `players` can.
async fn play_first(sounds: &[PathBuf], players: &[Player]) -> bool {
    for sound in sounds {
        if play_with_first_working(&players_for(sound, players), sound).await {
            return true;
        }
        warn!(
            sound = %sound.display(),
            event = "findthisdevice_sound_failed",
            "No player could play this sound"
        );
    }
    false
}

/// Play the first of `sounds` that can be, with whatever is installed.
pub(super) async fn play_one(sounds: Vec<PathBuf>) -> bool {
    let players = tokio::task::spawn_blocking(ProcessRingBackend::players).await;
    play_first(&sounds, &players.unwrap_or_default()).await
}

/// Play the first of `sounds` that can be, `again` and again if so. False
/// as soon as none can.
async fn play_until(sounds: &[PathBuf], players: &[Player], again: bool) -> bool {
    loop {
        if !play_first(sounds, players).await {
            return false;
        }
        if !again {
            return true;
        }
        tokio::time::sleep(PAUSE).await;
    }
}

/// Play `file` with each player in turn until one is heard. A player can be
/// installed and still fail: pw-play was killed by the service sandbox
/// while paplay worked (2026-12-11).
async fn play_with_first_working(players: &[Player], file: &std::path::Path) -> bool {
    for (player, args) in players {
        // ffplay exits with 0 also when it could not open the file.
        if *player == "ffplay" && !ffprobe_reads(file).await {
            warn!(
                player = player,
                event = "findthisdevice_player_failed",
                "Audio player cannot read the sound"
            );
            continue;
        }
        let status = tokio::process::Command::new(player)
            .args(*args)
            .arg(file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // Stopped in the middle of the sound.
            .kill_on_drop(true)
            .status()
            .await;
        match status {
            Ok(s) if s.success() => return true,
            Ok(s) => {
                warn!(player = player, status = %s, event = "findthisdevice_player_failed", "Audio player failed");
            }
            Err(e) => {
                warn!(player = player, error = %e, event = "findthisdevice_player_spawn_failed", "Cannot spawn audio player");
            }
        }
    }
    false
}

/// Whether `file` has sound ffplay can read, as its sibling ffprobe finds.
async fn ffprobe_reads(file: &Path) -> bool {
    let streams = tokio::process::Command::new("ffprobe")
        .args(["-v", "quiet", "-select_streams", "a:0"])
        .args(["-show_entries", "stream=codec_type", "-of", "csv=p=0"])
        .arg(file)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await;
    // Without ffprobe there is no telling.
    streams.map_or(true, |o| o.status.success() && !o.stdout.is_empty())
}

fn which_exists(bin: &str) -> bool {
    std::process::Command::new("which")
        .arg(bin)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[async_trait::async_trait]
impl RingBackend for ProcessRingBackend {
    async fn ring(&self, sound: Option<&Path>, again: bool, stop: &CancellationToken) -> bool {
        // Both lookups are blocking (`which_exists` shells out to `which`
        // per candidate; the alarm path may create + write a temp file):
        // run them on the blocking thread pool instead of inline on this
        // async task. `ring()` already runs inside a `tokio::spawn`ed
        // task (see `handle_packet`), so this doesn't block a packet
        // handler directly, but it still parks a runtime worker thread
        // for the duration of every `which` invocation and the first
        // temp-file write.
        let players = tokio::task::spawn_blocking(Self::players)
            .await
            .unwrap_or_default();
        if players.is_empty() {
            return false;
        }
        let alarm_file = self.alarm_file.clone();
        let set = sound.map(Path::to_path_buf);
        let (sounds, volume) = tokio::task::spawn_blocking(move || {
            let built_in = Self::alarm_path_blocking(&alarm_file);
            let sounds = Self::sounds(set.as_deref(), data_dirs(), built_in);
            (sounds, backend::detect())
        })
        .await
        .unwrap_or_default();

        if let Some(volume) = &volume {
            self.mutes.begin_ring(volume).await;
        }
        let played = tokio::select! {
            played = play_until(&sounds, &players, again) => played,
            () = stop.cancelled() => true,
        };
        if let Some(volume) = &volume {
            self.mutes.end_ring(volume).await;
        }
        played
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Returns immediately; `completed` counts finished rings.
    struct FastMock {
        completed: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl RingBackend for FastMock {
        async fn ring(&self, _: Option<&Path>, _: bool, _: &CancellationToken) -> bool {
            self.completed.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    fn request_packet() -> Packet {
        // Upstream wire literal — empty body (the desktop-side mirror of
        // findmyphoneplugin.cpp:17-21; findthisdeviceplugin.cpp:25 takes the
        // packet as unused). The fixture that pins this is
        // tests/fixtures/upstream-wire/findthisdevice/ring_request.json.
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/findthisdevice/ring_request.json"),
            )
            .expect("findthisdevice/ring_request.json"),
        )
        .expect("findthisdevice/ring_request.json parses");
        Packet::new("kdeconnect.findmyphone.request".to_string(), body)
    }

    async fn wait_until<F: FnMut() -> bool>(mut cond: F) -> bool {
        for _ in 0..80 {
            if cond() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        false
    }

    #[tokio::test]
    async fn test_findthisdevice_name_and_capabilities() {
        let plugin = FindThisDevicePlugin::new();
        assert_eq!(plugin.name(), "findthisdevice");
        assert_eq!(
            plugin.incoming_capabilities(),
            vec!["kdeconnect.findmyphone.request".to_string()]
        );
        assert!(plugin.outgoing_capabilities().is_empty());
    }

    #[tokio::test]
    async fn test_request_rings() {
        let backend = Arc::new(FastMock {
            completed: AtomicUsize::new(0),
        });
        let plugin = FindThisDevicePlugin::new().with_backend(backend.clone());
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        assert!(wait_until(|| backend.completed.load(Ordering::SeqCst) == 1).await);
    }

    /// Rings until it is stopped, or until the test's finder has touched
    /// the keyboard.
    #[derive(Default)]
    struct Rings {
        began: std::sync::Mutex<Vec<bool>>,
        touched: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl RingBackend for Rings {
        async fn ring(&self, _: Option<&Path>, again: bool, stop: &CancellationToken) -> bool {
            self.began.lock().unwrap().push(again);
            stop.cancelled().await;
            true
        }
    }

    #[async_trait::async_trait]
    impl Finder for Rings {
        async fn touched(&self) {
            self.touched.notified().await;
        }
    }

    #[tokio::test]
    async fn it_rings_for_one_device_until_it_is_found() {
        let rings = Arc::new(Rings::default());
        let events = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let plugin = FindThisDevicePlugin::new()
            .with_backend(rings.clone())
            .with_events(events.clone());
        assert!(plugin.finder.set(rings.clone()).is_ok());
        let mut told = events.subscribe();
        let asks = |device| plugin.handle_packet(device, request_packet());
        let over = || plugin.ringing_for().is_none();

        // On the device that looks, or another one.
        asks("device1").await.unwrap();
        assert!(wait_until(|| rings.began.lock().unwrap().len() == 1).await);
        assert_eq!(plugin.ringing_for().unwrap(), "device1");
        assert!(!plugin.ring_for("device2", false).await, "one at a time");
        plugin.forget("device2").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(plugin.ringing_for().unwrap(), "device1");
        asks("device2").await.unwrap();
        assert!(wait_until(over).await);

        // By a key or the mouse.
        asks("device1").await.unwrap();
        assert!(wait_until(|| rings.began.lock().unwrap().len() == 2).await);
        rings.touched.notify_one();
        assert!(wait_until(over).await);

        // Unpaired.
        asks("device1").await.unwrap();
        assert!(wait_until(|| rings.began.lock().unwrap().len() == 3).await);
        plugin.forget("device1").await;
        assert!(wait_until(over).await);
        assert!(!plugin.stop());

        // A sound that is only tried is not stopped by whoever tries it.
        assert!(plugin.ring_for("device1", false).await);
        assert!(wait_until(|| rings.began.lock().unwrap().len() == 4).await);
        rings.touched.notify_one();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(plugin.stop());
        assert!(wait_until(over).await);
        assert_eq!(*rings.began.lock().unwrap(), [true, true, true, false]);
        for _ in 0..4 {
            for expected in [true, false] {
                let Ok(PluginEvent::Ringing { device_id, ringing }) = told.recv().await else {
                    panic!("not told");
                };
                assert_eq!((device_id.as_str(), ringing), ("device1", expected));
            }
        }
    }

    /// Else they stay at the volume of the alarm.
    #[tokio::test]
    async fn the_daemon_does_not_end_before_the_outputs_are_put_back() {
        #[derive(Default)]
        struct PutsBack(std::sync::atomic::AtomicBool);
        #[async_trait::async_trait]
        impl RingBackend for PutsBack {
            async fn ring(&self, _: Option<&Path>, _: bool, stop: &CancellationToken) -> bool {
                stop.cancelled().await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                self.0.store(true, Ordering::SeqCst);
                true
            }
        }
        let rings = Arc::new(PutsBack::default());
        let plugin = FindThisDevicePlugin::new().with_backend(rings.clone());
        assert!(plugin.ring_for("device1", true).await);
        plugin.end().await;
        assert!(rings.0.load(Ordering::SeqCst));
        assert!(!plugin.ring_for("device1", true).await, "it has ended");
        plugin.end().await;
    }

    /// Whoever looks again right after it was stopped is not left without.
    #[tokio::test]
    async fn it_rings_again_once_the_outputs_are_put_back() {
        struct Slow {
            began: AtomicUsize,
            put_back: tokio::sync::Semaphore,
        }
        #[async_trait::async_trait]
        impl RingBackend for Slow {
            async fn ring(&self, _: Option<&Path>, _: bool, stop: &CancellationToken) -> bool {
                self.began.fetch_add(1, Ordering::SeqCst);
                stop.cancelled().await;
                self.put_back.acquire().await.unwrap().forget();
                true
            }
        }
        let rings = Arc::new(Slow {
            began: AtomicUsize::new(0),
            put_back: tokio::sync::Semaphore::new(0),
        });
        let plugin = FindThisDevicePlugin::new().with_backend(rings.clone());
        let began = || rings.began.load(Ordering::SeqCst);
        let asks = || plugin.handle_packet("device1", request_packet());
        asks().await.unwrap();
        assert!(wait_until(|| began() == 1).await);
        asks().await.unwrap();
        assert!(plugin.ringing_for().is_none(), "nobody hears it any more");

        let again = async {
            asks().await.unwrap();
        };
        let put_back = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(began(), 1, "not both at once");
            rings.put_back.add_permits(1);
        };
        tokio::join!(again, put_back);
        assert!(wait_until(|| began() == 2).await);
        assert_eq!(plugin.ringing_for().unwrap(), "device1");

        // Not for one that was unpaired while it waited.
        assert!(plugin.stop());
        let forgotten = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            plugin.forget("device1").await;
            rings.put_back.add_permits(1);
        };
        let (rang, ()) = tokio::join!(plugin.ring_for("device1", true), forgotten);
        assert!(!rang);
        assert!(plugin.ringing_for().is_none());
        assert!(plugin.ring_for("device1", true).await, "paired again");
    }

    #[tokio::test]
    async fn the_popup_says_who_looks_and_stops_it() {
        use crate::plugins::desktop_popup::fake::{until, Desktop};
        let registry = Arc::new(crate::device::DeviceRegistry::default());
        let phone = crate::device::DeviceType::Phone;
        let device = crate::device::Device::new("device1".into(), "S21".into(), phone, 8);
        registry.add(device).await.unwrap();
        let popups = Arc::new(DesktopPopups::default());
        let desktop = Desktop::start().await;
        desktop.show(&popups, registry).await;
        let plugin = FindThisDevicePlugin::new()
            .with_backend(Arc::new(Rings::default()))
            .with_popups(popups);
        assert!(plugin.ring_for("device1", true).await);
        let popup = desktop.popup(1).await;
        assert_eq!(popup.summary, "S21 is looking for this computer");
        desktop.press(1, STOP).await;
        assert!(wait_until(|| plugin.ringing_for().is_none()).await);

        // Found in another way, the popup goes.
        assert!(plugin.ring_for("device1", true).await);
        desktop.popup(2).await;
        plugin.stop();
        until(|| desktop.closed().contains(&2)).await;
    }

    /// Again and again if so, and no longer than it can be heard.
    #[tokio::test]
    async fn a_sound_is_played_again_until_it_cannot_be() {
        let dir = tempfile::tempdir().unwrap();
        let sound = dir.path().join("ring.wav");
        std::fs::write(&sound, "x").unwrap();
        let works: [Player; 1] = [("true", &[])];
        assert!(play_until(std::slice::from_ref(&sound), &works, false).await);
        let (sounds, once) = ([sound.clone()], [("rm", &[][..])]);
        assert!(!play_until(&sounds, &once, true).await, "it is gone");
        assert!(!sound.exists());
        let wait = PAUSE + Duration::from_millis(200);
        let ringing = tokio::time::timeout(wait, play_until(&sounds, &works, true));
        assert!(ringing.await.is_err(), "it goes on");
    }

    #[tokio::test]
    async fn test_rings_again_after_completion() {
        let backend = Arc::new(FastMock {
            completed: AtomicUsize::new(0),
        });
        let plugin = FindThisDevicePlugin::new().with_backend(backend.clone());
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        assert!(wait_until(|| backend.completed.load(Ordering::SeqCst) == 1).await);
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        assert!(wait_until(|| backend.completed.load(Ordering::SeqCst) == 2).await);
    }

    #[tokio::test]
    async fn test_body_contents_ignored() {
        // Upstream ignores the body entirely; a junk body must still ring.
        let backend = Arc::new(FastMock {
            completed: AtomicUsize::new(0),
        });
        let plugin = FindThisDevicePlugin::new().with_backend(backend.clone());
        let packet = Packet::new(
            "kdeconnect.findmyphone.request".to_string(),
            serde_json::json!({ "unexpected": true, "volume": 0 }),
        );
        plugin.handle_packet("device1", packet).await.unwrap();
        assert!(wait_until(|| backend.completed.load(Ordering::SeqCst) == 1).await);
    }

    // -----------------------------------------------------------------
    // Player selection order (Task 1.6 Backend D "verify + pin", vk
    // #1010): pure, no PATH dependency.
    // -----------------------------------------------------------------

    #[test]
    fn test_choose_players_keeps_priority_order() {
        let names = |available| {
            ProcessRingBackend::choose_players(available)
                .iter()
                .map(|(bin, _)| *bin)
                .collect::<Vec<_>>()
        };
        assert_eq!(names([true; 4]), ["pw-play", "paplay", "ffplay", "aplay"]);
        assert_eq!(names([false, true, false, true]), ["paplay", "aplay"]);
        assert!(names([false; 4]).is_empty());
        assert_eq!(
            ProcessRingBackend::choose_players([false, false, true, true]),
            [
                (
                    "ffplay",
                    &["-nodisp", "-autoexit", "-loglevel", "quiet"][..]
                ),
                ("aplay", &["-q"][..])
            ]
        );
    }

    /// A player that is missing or fails hands over to the next one, and
    /// nothing runs after one that worked (`rm` would remove the file).
    #[tokio::test]
    async fn test_a_failed_player_hands_over_to_the_next() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let broken: [Player; 2] = [("rust-connect-no-such-player", &[]), ("false", &[])];
        assert!(!play_with_first_working(&broken, file.path()).await);
        let players = [broken[0], broken[1], ("true", &[]), ("rm", &[])];
        assert!(play_with_first_working(&players, file.path()).await);
        assert!(file.path().exists(), "a player ran after one that worked");
    }

    /// ffplay says it played a file that is not there, or is no sound.
    #[tokio::test]
    async fn test_ffplay_is_not_given_what_it_cannot_read() {
        if !which_exists("ffprobe") {
            eprintln!("skipped: no ffprobe");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ring.wav");
        assert!(!ffprobe_reads(&file).await);
        std::fs::write(&file, "not a sound").unwrap();
        assert!(!ffprobe_reads(&file).await);
        std::fs::write(&file, ALARM_WAV).unwrap();
        assert!(ffprobe_reads(&file).await);
    }

    /// What was set, then the Oxygen ring of the first directory that has
    /// one, then the alarm that is always there.
    #[test]
    fn test_sounds_are_tried_best_first() {
        let dir = tempfile::tempdir().unwrap();
        let (none, home, usr) = (
            dir.path().join("none"),
            dir.path().join("home"),
            dir.path().join("usr"),
        );
        let ring = |data: &Path| data.join("sounds/Oxygen-Im-Phone-Ring.ogg");
        for data in [&home, &usr] {
            std::fs::create_dir_all(data.join("sounds")).unwrap();
            std::fs::write(ring(data), "x").unwrap();
        }
        let alarm = PathBuf::from("/tmp/alarm.wav");
        let dirs = || [none.clone(), home.clone(), usr.clone()];
        let sounds = |set, dirs: &[PathBuf]| {
            ProcessRingBackend::sounds(set, dirs.to_vec(), Some(alarm.clone()))
        };
        assert_eq!(sounds(None, &dirs()), [ring(&home), alarm.clone()]);
        let set = Path::new("/data/ring.mp3");
        assert_eq!(
            sounds(Some(set), &dirs()),
            [set.to_path_buf(), ring(&home), alarm.clone()]
        );
        assert_eq!(sounds(None, std::slice::from_ref(&none)), [alarm]);
    }

    /// A sound no player can play hands over to the next one, and aplay is
    /// not given anything but WAV.
    #[tokio::test]
    async fn test_a_sound_that_will_not_play_hands_over_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let (gone, ring, alarm) = (
            dir.path().join("gone.ogg"),
            dir.path().join("ring.ogg"),
            dir.path().join("alarm.WAV"),
        );
        std::fs::write(&ring, "x").unwrap();
        std::fs::write(&alarm, "x").unwrap();
        let sounds = [gone, ring.clone(), alarm.clone()];
        // `rm` fails on what is not there, and shows what it was given.
        assert!(play_first(&sounds, &[("rm", &[])]).await);
        assert!(!ring.exists() && alarm.exists());
        let players: [Player; 2] = [("pw-play", &[]), ("aplay", &[])];
        assert_eq!(players_for(&ring, &players), players[..1]);
        assert_eq!(players_for(&alarm, &players), players);
        assert!(!play_first(&[], &[("true", &[])]).await);
    }

    /// The device that asks decides the sound.
    #[tokio::test]
    async fn test_the_devices_own_sound_is_played() {
        struct Heard(std::sync::Mutex<Vec<Option<PathBuf>>>);
        #[async_trait::async_trait]
        impl RingBackend for Heard {
            async fn ring(&self, sound: Option<&Path>, _: bool, _: &CancellationToken) -> bool {
                self.0.lock().unwrap().push(sound.map(Path::to_path_buf));
                true
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let settings =
            crate::config::settings::AppSettings::default().with_data_dir(dir.path().to_path_buf());
        let state = crate::app::AppState::new_without_input(settings).unwrap();
        state
            .device_settings
            .change("device1", |s| s.ring_sound = Some("/data/ring.ogg".into()))
            .await
            .unwrap();
        let heard = Arc::new(Heard(std::sync::Mutex::default()));
        // The daemon's own plugin, so its settings are the daemon's.
        let plugin = &state.plugins.findthisdevice;
        *plugin.backend.write().unwrap() = Some(heard.clone());
        for device in ["device1", "device2"] {
            plugin
                .handle_packet(device, request_packet())
                .await
                .unwrap();
            assert!(wait_until(|| !plugin.ringing_for().is_some()).await);
        }
        let expected = [Some(PathBuf::from("/data/ring.ogg")), None];
        assert_eq!(*heard.0.lock().unwrap(), expected);
    }

    // -----------------------------------------------------------------
    // Latch release on ring failure (Task 1.6 Backend D): a player that
    // crashes, exits non-zero, or was never found all collapse to the
    // SAME event above ProcessRingBackend — `ring()` returning `false` —
    // so a mock returning `false` exercises the identical code path
    // (Over's unconditional Drop) a real crashed/killed player would.
    // -----------------------------------------------------------------

    /// Returns immediately with `false` — simulates any of "no player on
    /// PATH", "player exited non-zero", "player crashed/was killed
    /// mid-playback", or "spawn failed": ProcessRingBackend::ring()
    /// normalizes all four into `false` without ever panicking (see
    /// ring()'s match arms above), so this mock is a faithful stand-in
    /// for all of them at the layer handle_packet actually depends on.
    struct FailingMock {
        attempts: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl RingBackend for FailingMock {
        async fn ring(&self, _: Option<&Path>, _: bool, _: &CancellationToken) -> bool {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    #[tokio::test]
    async fn test_no_player_and_crashed_player_release_the_latch() {
        // The single-flight latch releases via Over's Drop
        // (handle_packet, spawned task) regardless of ring()'s return
        // value. If this DID stick, a real player crash would leave the
        // daemon permanently unable to ring again — read the code: Drop
        // runs unconditionally when the spawned task's async block ends,
        // success or failure, so it does not stick. Pinned here so a
        // future refactor that moves the guard inside a conditional
        // breaks this test loudly.
        let backend = Arc::new(FailingMock {
            attempts: AtomicUsize::new(0),
        });
        let plugin = FindThisDevicePlugin::new().with_backend(backend.clone());

        // First request: handle_packet must still return Ok (never
        // fatal), and the failure must be non-panicking.
        let result = plugin.handle_packet("device1", request_packet()).await;
        assert!(
            result.is_ok(),
            "a failed ring must not error the packet handler"
        );
        assert!(wait_until(|| backend.attempts.load(Ordering::SeqCst) == 1).await);
        assert!(
            wait_until(|| !plugin.ringing_for().is_some()).await,
            "latch must release after a failed ring, not just a successful one"
        );

        // Second request after the failure: must actually attempt to
        // ring again, proving the latch never stuck.
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        assert!(
            wait_until(|| backend.attempts.load(Ordering::SeqCst) == 2).await,
            "a request after a failed ring must ring again, not stay latched"
        );
    }

    #[tokio::test]
    async fn test_alarm_wav_embedded_and_valid() {
        // The embedded asset must stay a parseable RIFF/WAVE (a botched
        // include path fails the build, but a corrupt file would only fail
        // at ring time).
        assert!(ALARM_WAV.len() > 44);
        assert_eq!(&ALARM_WAV[0..4], b"RIFF");
        assert_eq!(&ALARM_WAV[8..12], b"WAVE");
    }
}
