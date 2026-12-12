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
//! Action (findthisdeviceplugin.cpp:29-80): play a sound at full player
//! volume, temporarily UNMUTING muted PulseAudio sinks and re-muting them
//! when playback ends. The sound is the device's `ring_sound` setting; by
//! default it is KDE Connect's own, the Oxygen theme's phone ring, looked up
//! where upstream looks (findthisdevicehelper.cpp:27-54). Differences from
//! upstream, documented:
//! - A sound that is gone or will not play is followed by the next: the one
//!   that was set, the Oxygen ring, and an alarm built into the daemon
//!   (assets/findthisdevice-alarm.wav, generated in-repo). Upstream stays
//!   silent, which does not help to find a computer.
//! - Single-flight: upstream spawns one QMediaPlayer per packet, so a
//!   packet flood stacks overlapping alarms. A paired device is trusted but
//!   not infallible; a second request while an alarm is playing is logged
//!   and dropped instead of amplifying.
//!
//! The player is the first available of pw-play / paplay / ffplay / aplay;
//! with none of them (or no pactl/PA at all) the plugin degrades to a log
//! event, mousepad/clipboard-style.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::{debug, info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::plugin::Plugin;
use super::systemvolume::backend::{self, VolumeBackend};

/// The generated two-tone alarm, embedded so the daemon never depends on an
/// asset install path. Written to a temp file at play time because every
/// player we shell out to takes a path.
const ALARM_WAV: &[u8] = include_bytes!("../../assets/findthisdevice-alarm.wav");

/// The ring-action seam. The real impl shells out to pactl + a player;
/// tests drive a mock. Mirrors the clipboard/mpris/pausemusic backend
/// split: detection is lazy and everything degrades to a log event.
#[async_trait::async_trait]
pub(crate) trait RingBackend: Send + Sync {
    /// Play `sound`, or the default one, once, handling unmute/restore.
    /// Returns false when nothing could be played.
    async fn ring(&self, sound: Option<&Path>) -> bool;
}

pub struct FindThisDevicePlugin {
    backend: StdRwLock<Option<Arc<dyn RingBackend>>>,
    /// Single-flight guard: one alarm at a time (see module docs).
    ringing: Arc<AtomicBool>,
    device_settings: Arc<super::DeviceSettingsStore>,
}

impl Default for FindThisDevicePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl FindThisDevicePlugin {
    pub fn new() -> Self {
        Self {
            backend: StdRwLock::new(Some(Arc::new(ProcessRingBackend::new()))),
            ringing: Arc::new(AtomicBool::new(false)),
            device_settings: Arc::default(),
        }
    }

    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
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

    /// Ring as `device_id` asked for it, without waiting for the end. False
    /// when this computer is ringing already, or cannot.
    pub fn ring_for(&self, device_id: &str) -> bool {
        let Some(backend) = self.backend() else {
            warn!(
                device_id = %device_id,
                event = "findthisdevice_no_backend",
                "Find-this-device requested but no ring backend available"
            );
            return false;
        };

        // Single-flight: compare-and-swap so concurrent packets can't both
        // pass the gate.
        if self.ringing.swap(true, Ordering::SeqCst) {
            debug!(
                device_id = %device_id,
                event = "findthisdevice_already_ringing",
                "Alarm already playing, dropping duplicate request"
            );
            return false;
        }

        info!(
            device_id = %device_id,
            event = "findthisdevice_ring",
            "Find-this-device requested, playing alarm"
        );

        let ringing = self.ringing.clone();
        let sound = self.device_settings.get(device_id).ring_sound;
        tokio::spawn(async move {
            struct RingGuard(Arc<AtomicBool>);
            impl Drop for RingGuard {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                }
            }
            let _guard = RingGuard(ringing);

            let played = backend.ring(sound.as_deref().map(Path::new)).await;
            if !played {
                warn!(
                    event = "findthisdevice_ring_failed",
                    "The alarm did not play"
                );
            }
        });

        true
    }

    /// Test-visible single-flight state.
    #[cfg(test)]
    pub(crate) fn is_ringing(&self) -> bool {
        self.ringing.load(Ordering::SeqCst)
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
        // takes the packet as unused).
        self.ring_for(device_id);
        Ok(None)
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
}

impl ProcessRingBackend {
    fn new() -> Self {
        Self {
            alarm_file: Arc::new(std::sync::Mutex::new(None)),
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
fn data_dirs() -> Vec<PathBuf> {
    let shared = std::env::var_os("XDG_DATA_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs::data_dir()
        .into_iter()
        .chain(std::env::split_paths(&shared))
        .collect()
}

/// Unmute every muted sink, as findthisdeviceplugin.cpp:46-60, and answer
/// which.
async fn unmute_all(volume: &dyn VolumeBackend) -> Vec<String> {
    let sinks = match volume.list_sinks().await {
        Ok(sinks) => sinks,
        Err(error) => {
            warn!(
                error = %error,
                event = "findthisdevice_get_mute_failed",
                "Could not read which outputs are muted; ringing without unmuting"
            );
            return Vec::new();
        }
    };
    let mut unmuted = Vec::new();
    for sink in sinks.into_iter().filter(|s| s.muted == Some(true)) {
        match volume.set_muted(&sink.name, false).await {
            Ok(()) => unmuted.push(sink.name),
            Err(error) => warn!(
                sink = %sink.name,
                error = %error,
                event = "findthisdevice_unmute_failed",
                "Could not unmute an output; the ring may be silent"
            ),
        }
    }
    unmuted
}

async fn mute_again(volume: &dyn VolumeBackend, sinks: &[String]) {
    for sink in sinks {
        if let Err(error) = volume.set_muted(sink, true).await {
            warn!(
                sink = %sink,
                error = %error,
                event = "findthisdevice_remute_failed",
                "Could not mute an output again after ringing"
            );
        }
    }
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

/// Play `file` with each player in turn until one exits cleanly. A player
/// can be installed and still fail: pw-play was killed by the service
/// sandbox while paplay worked (2026-12-11).
async fn play_with_first_working(players: &[Player], file: &std::path::Path) -> bool {
    for (player, args) in players {
        let status = tokio::process::Command::new(player)
            .args(*args)
            .arg(file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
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
    async fn ring(&self, sound: Option<&Path>) -> bool {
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

        let unmuted = match &volume {
            Some(volume) => unmute_all(volume).await,
            None => Vec::new(),
        };
        let played = play_first(&sounds, &players).await;
        if let Some(volume) = &volume {
            mute_again(volume, &unmuted).await;
        }
        played
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Returns immediately; `completed` counts finished rings.
    struct FastMock {
        completed: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl RingBackend for FastMock {
        async fn ring(&self, _sound: Option<&Path>) -> bool {
            self.completed.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    /// Blocks until released; `started` counts entered rings.
    struct GatedMock {
        started: AtomicUsize,
        gate: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl RingBackend for GatedMock {
        async fn ring(&self, _sound: Option<&Path>) -> bool {
            self.started.fetch_add(1, Ordering::SeqCst);
            self.gate.notified().await;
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

    #[tokio::test]
    async fn test_single_flight_drops_duplicate_while_ringing() {
        let backend = Arc::new(GatedMock {
            started: AtomicUsize::new(0),
            gate: tokio::sync::Notify::new(),
        });
        let plugin = FindThisDevicePlugin::new().with_backend(backend.clone());
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        assert!(wait_until(|| backend.started.load(Ordering::SeqCst) == 1).await);
        assert!(plugin.is_ringing());

        // Second request while the first alarm is still playing: dropped.
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(backend.started.load(Ordering::SeqCst), 1);

        // Release the first alarm; the NEXT request rings again.
        backend.gate.notify_one();
        assert!(wait_until(|| !plugin.is_ringing()).await);
        plugin
            .handle_packet("device1", request_packet())
            .await
            .unwrap();
        assert!(wait_until(|| backend.started.load(Ordering::SeqCst) == 2).await);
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

    /// Every muted output is unmuted for the ring, and only those are
    /// muted again.
    #[tokio::test]
    async fn test_muted_outputs_are_unmuted_for_the_ring() {
        use backend::{LocalSinkState, MockBackend};
        let sink = |name: &str, muted| LocalSinkState {
            name: name.to_string(),
            muted: Some(muted),
            ..Default::default()
        };
        let volume = MockBackend::new();
        volume.with_sinks(vec![
            sink("tv", true),
            sink("desk", false),
            sink("usb", true),
        ]);
        let muted = || async {
            let sinks = volume.list_sinks().await.unwrap();
            sinks
                .iter()
                .map(|s| s.muted == Some(true))
                .collect::<Vec<_>>()
        };
        let unmuted = unmute_all(volume.as_ref()).await;
        assert_eq!(unmuted, ["tv", "usb"]);
        assert_eq!(muted().await, [false; 3]);
        mute_again(volume.as_ref(), &unmuted).await;
        assert_eq!(muted().await, [true, false, true]);
    }

    /// The device that asks decides the sound.
    #[tokio::test]
    async fn test_the_devices_own_sound_is_played() {
        struct Heard(std::sync::Mutex<Vec<Option<PathBuf>>>);
        #[async_trait::async_trait]
        impl RingBackend for Heard {
            async fn ring(&self, sound: Option<&Path>) -> bool {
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
            assert!(wait_until(|| !plugin.is_ringing()).await);
        }
        let expected = [Some(PathBuf::from("/data/ring.ogg")), None];
        assert_eq!(*heard.0.lock().unwrap(), expected);
    }

    // -----------------------------------------------------------------
    // Latch release on ring failure (Task 1.6 Backend D): a player that
    // crashes, exits non-zero, or was never found all collapse to the
    // SAME event above ProcessRingBackend — `ring()` returning `false` —
    // so a mock returning `false` exercises the identical code path
    // (RingGuard's unconditional Drop) a real crashed/killed player would.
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
        async fn ring(&self, _sound: Option<&Path>) -> bool {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    #[tokio::test]
    async fn test_no_player_and_crashed_player_release_the_latch() {
        // The single-flight latch releases via RingGuard's Drop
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
            wait_until(|| !plugin.is_ringing()).await,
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
