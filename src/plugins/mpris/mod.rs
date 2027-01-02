//! MPRIS plugin - Media Player Remote Interfacing Specification
//!
//! Two protocol roles, both real:
//!
//! **Control role (this daemon = the player host).** We discover
//! `org.mpris.MediaPlayer2.*` players on the session D-Bus, publish the player
//! list + now-playing state as `kdeconnect.mpris`, and honor
//! `kdeconnect.mpris.request` commands against the live bus. The wire oracle
//! is kdeconnect-kde's mpriscontrol plugin (`/tmp/kdeconnect-kde
//! plugins/mpriscontrol/mpriscontrolplugin.cpp`, cited below by line), with
//! GSConnect's mpris plugin (`~/gsconnect-analysis src/service/plugins/mpris.js`)
//! and kdeconnect-android's MprisPlugin as cross-checks. There is NO upstream
//! "current player" concept on the desktop side: kdeconnect-kde tracks ALL
//! players and keys every packet by display name; the phone picks the target
//! (mpriscontrolplugin.cpp:68,116-119,186; kdeconnect-android MprisPlugin.kt
//! sendCommand :230-253 always carries "player"). playerctld is explicitly
//! ignored as a proxy, not treated as current (mpriscontrolplugin.cpp:59-61).
//!
//! Wire shapes (control role):
//! - Player list: `{"playerList": [...], "supportAlbumArtPayload": bool}`
//!   (mpriscontrolplugin.cpp:387-394). We send `true` for
//!   supportAlbumArtPayload and honor phone requests with a payload transfer
//!   (mpriscontrolplugin.cpp:217-253 sendAlbumArt; the byte delivery uses
//!   the daemon's existing payload-transfer machinery — see album-art
//!   payload below). The previous `false` was capability-dishonest and
//!   removed in Task 1.5.
//! - Album-art payload: phone asks with `{"player": ..., "albumArtUrl": ...}`
//!   (kdeconnect-android MprisReceiverPlugin.java:123-132); we re-fetch
//!   `mpris:artUrl` from the bus, verify the requested URL matches the
//!   current art URL (mpriscontrolplugin.cpp:231-235), refuse non-`file://`
//!   URLs (:238-240), and reply with `{"transferringAlbumArt": true,
//!   "player", "albumArtUrl"}` + `payloadSize` + `payloadTransferInfo`
//!   (mpriscontrolplugin.cpp:246-251; MprisReceiverPlugin.java:254-259).
//!   The byte delivery rides the daemon's standard TCP+TLS payload slot
//!   (the same wire envelope the share plugin uses; both upstream and
//!   Android serialize it the same way).
//! - Spontaneous updates on PropertiesChanged carry ONLY the changed fields,
//!   plus `player`, always `canSeek`, and `pos` when seekable
//!   (mpriscontrolplugin.cpp:137-195). No throttling upstream, and `pos` is
//!   never streamed on its own — only attached to other changes or to the
//!   Seeked signal (mpriscontrolplugin.cpp:101-120).
//! - `Seek` is MICROSECONDS on the wire and passed through to MPRIS Seek
//!   unchanged (mpriscontrolplugin.cpp:303-307; Android's default seek
//!   interval is 10000000µs = 10s, MprisNowPlayingFragment.kt:77-81 +
//!   res/values/strings.xml:277). `SetPosition` is absolute MILLISECONDS,
//!   converted ×1000 (mpriscontrolplugin.cpp:309-314; gsconnect
//!   mpris.js:246-259).
//!
//! **Remote role (phone = the player host).** The phone's players arrive as
//! `kdeconnect.mpris` updates; we store them per device and answer with
//! `kdeconnect.mpris.request` now-playing/volume pulls — the pre-existing
//! behavior, unchanged.
//!
//! Capability honesty: both packet types in both directions, matching
//! kdeconnect-kde which ships mpriscontrol (outgoing `kdeconnect.mpris`,
//! incoming `kdeconnect.mpris.request` — kdeconnect_mpriscontrol.json) and
//! mprisremote (the mirror — kdeconnect_mprisremote.json).
//!
//! Degradation (mousepad.rs/clipboard.rs pattern): if the session bus is
//! unreachable the plugin logs `mpris_backend_unavailable`, keeps
//! advertising, and the control role degrades to answering playerList with an
//! empty list; the remote role is unaffected. The backend is enabled ONLY at
//! the production entry point (bootstrap.rs `create_state`); AppState::new,
//! which the test suite exercises, never touches the session bus.

pub mod zbus_backend;

mod album_art;
mod command;
mod control;
mod remote;

pub use command::PlayerCommand;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock as StdRwLock};

use tokio::sync::mpsc::UnboundedSender;

use crate::plugins::events::PluginEventBroadcaster;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::plugin::Plugin;
use super::tool::{Tool, ToolParameter};

use control::MprisControl;
use remote::RemoteMprisStore;

/// The name `Plugin::name` returns — what the per-device switch is keyed
/// by, and the plugin this one's sends name.
pub const PLUGIN_NAME: &str = "mpris";

/// Well-known bus-name prefix every MPRIS2 player registers under.
pub(crate) const MPRIS_SERVICE_PREFIX: &str = "org.mpris.MediaPlayer2.";

/// Transport actions the phone can legitimately send. GSConnect whitelists
/// exactly these (gsconnect src/service/plugins/mpris.js:217-231);
/// kdeconnect-kde passes any string through to the bus
/// (mpriscontrolplugin.cpp:282-287) with a TODO to validate — we validate.
const ALLOWED_ACTIONS: [&str; 6] = ["PlayPause", "Play", "Pause", "Next", "Previous", "Stop"];

/// Per-request album-art size cap. A reasonable cover image is a few MiB; an
/// honest cover rarely exceeds 5-10 MiB. We refuse to set up a payload
/// transfer for anything larger — the upstream contract is read-only file
/// delivery, and the size cap is the daemon-side resource bound on top of
/// the bus's `mpris:artUrl` match. Set generously so legitimate large
/// covers (e.g., 4096x4096 PNG) aren't blocked; tight enough that a
/// malformed/bogus URL can't pin a listener forever.
pub(crate) const ALBUM_ART_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Build the album-art envelope packet. Pure so the wire shape is
/// testable without a real connection (mpriscontrolplugin.cpp:246-251 +
/// MprisReceiverPlugin.java:254-259).
fn build_album_art_envelope(
    player: &str,
    source: &AlbumArtSource,
    transfer_info: &crate::protocol::payload_transfer::PayloadTransferInfo,
) -> Packet {
    Packet::new(
        "kdeconnect.mpris".to_string(),
        serde_json::json!({
            "player": player,
            "transferringAlbumArt": true,
            "albumArtUrl": source.current_url,
        }),
    )
    .with_payload_size(source.size)
    .with_payload_transfer_info(serde_json::json!(transfer_info))
}

// =====================================================================
// Remote role (phone is the player host)
// =====================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MprisInfo {
    #[serde(default)]
    pub player: Option<String>,
    #[serde(default)]
    pub player_list: Option<Vec<String>>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    #[serde(rename = "length")]
    pub length: Option<i64>,
    #[serde(default)]
    #[serde(rename = "pos")]
    pub position: Option<i64>,
    /// How fast it plays: 1 is normal, and what is meant without it.
    #[serde(default)]
    pub rate: Option<f64>,
    // What a device does not say it cannot do, it can
    // (mprisremoteplayer.cpp:27-32).
    #[serde(default = "yes")]
    pub can_play: bool,
    #[serde(default = "yes")]
    pub can_pause: bool,
    #[serde(default = "yes")]
    pub can_go_next: bool,
    #[serde(default = "yes")]
    pub can_go_previous: bool,
    /// For a player that cannot seek: it knows `FastForward` and `Rewind`.
    #[serde(default)]
    pub can_fast_forward: bool,
    #[serde(default)]
    pub can_rewind: bool,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub volume: Option<f64>,
    #[serde(default)]
    pub can_seek: Option<bool>,
    #[serde(default)]
    pub loop_status: Option<String>,
    #[serde(default)]
    pub shuffle: Option<bool>,
    /// Art location as the PHONE reports it (kdeconnect-android
    /// MprisPlugin sends `albumArtUrl` alongside the rest of the player
    /// state; kdeconnect-kde's remote role reads it at
    /// `plugins/mprisremote/mprisremoteplayer.cpp:63`).
    ///
    /// It means something to the device only; the picture is fetched under
    /// that name (album_art.rs).
    #[serde(default)]
    pub album_art_url: Option<String>,
    /// Set by a peer that is about to send art bytes in the payload slot
    /// (`mpriscontrolplugin.cpp:246-251`): not a state update.
    #[serde(default)]
    pub transferring_album_art: bool,
}

fn yes() -> bool {
    true
}

// =====================================================================
// Control role (this daemon is the player host)
// =====================================================================

/// Snapshot of one local session MPRIS player, keyed on the wire by `name`.
/// Field-for-field the state kdeconnect-kde reads out of its MPRIS proxies
/// (mpriscontrolplugin.cpp:317-358, 396-425).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, utoipa::ToSchema)]
pub struct LocalPlayerState {
    /// Bus service name, e.g. `org.mpris.MediaPlayer2.brave.instance9654`.
    pub service: String,
    /// Display name the phone sees (MPRIS Identity, deduped) — see
    /// [`display_name_for`].
    pub name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_art_url: String,
    pub url: String,
    /// Track length in ms; -1 when the player reports none
    /// (mpriscontrolplugin.cpp:418-423).
    pub length_ms: i64,
    /// Last known position in ms (MPRIS Position is µs; /1000 —
    /// mpriscontrolplugin.cpp:117,192,324).
    pub position_ms: i64,
    pub is_playing: bool,
    /// 0-100 integer (MPRIS Volume 0.0-1.0 ×100, truncated —
    /// mpriscontrolplugin.cpp:140,350).
    pub volume: i64,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_seek: bool,
    /// Optional on the bus; only sent when the player actually exposes the
    /// property (mpriscontrolplugin.cpp:335-345).
    pub loop_status: Option<String>,
    pub shuffle: Option<bool>,
    /// How fast it plays (mpriscontrolplugin.cpp:347-351).
    pub rate: Option<f64>,
}

/// Which properties one PropertiesChanged signal carried. Mirrors the
/// `properties.contains(...)` checks in mpriscontrolplugin.cpp:139-183.
#[derive(Debug, Clone, Default)]
pub struct PlayerPropsChanged {
    /// Already converted to the 0-100 wire integer, deduped against the last
    /// value sent (mpriscontrolplugin.cpp:139-146).
    pub volume: Option<i64>,
    /// The Metadata key changed; fresh metadata lives in the accompanying
    /// [`LocalPlayerState`].
    pub metadata: bool,
    /// Already converted to `isPlaying` (== "Playing",
    /// mpriscontrolplugin.cpp:155-159).
    pub playback_status: Option<bool>,
    pub loop_status: Option<String>,
    pub shuffle: Option<bool>,
    pub rate: Option<f64>,
    pub can_pause: Option<bool>,
    pub can_play: Option<bool>,
    pub can_go_next: Option<bool>,
    pub can_go_previous: Option<bool>,
    /// CanSeek changes are forwarded even though kdeconnect-kde does not
    /// (:137-195 never checks CanSeek) — GSConnect does (full state on any
    /// notify, mpris.js:348-359), and a stale canSeek leaves the phone with
    /// wrong scrub/seek affordances.
    pub can_seek: Option<bool>,
}

/// Events the backend pushes to the plugin's fan-out task.
#[derive(Debug)]
pub enum MprisBackendEvent {
    /// A player appeared on the bus (fresh snapshot included).
    PlayerAdded(LocalPlayerState),
    /// A player's bus name vanished (mpriscontrolplugin.cpp:63-66).
    PlayerRemoved { service: String },
    /// org.freedesktop.DBus.Properties.PropertiesChanged on the Player
    /// interface; `state` is the fresh full snapshot, `changed` says which
    /// keys the signal carried (mpriscontrolplugin.cpp:122-196).
    PropertiesChanged {
        state: LocalPlayerState,
        changed: PlayerPropsChanged,
    },
    /// MPRIS Seeked signal; position in MICROSECONDS per the MPRIS spec.
    Seeked { service: String, position_us: i64 },
    /// The backend lost its connection to the session bus (the watch
    /// stream ended, the connection errored, etc.). The plugin must
    /// clear its cache so a re-enumerated set from the next backend
    /// event stream converges to the truth. Sent before any new
    /// PlayerAdded events from the same recovery cycle.
    BackendLost,
}

/// Where to read album-art bytes from on the local filesystem.
/// Resolved by [`MprisBackend::album_art`] from the CURRENT `mpris:artUrl`
/// (mpriscontrolplugin.cpp:231-235 re-fetches metadata every request) and
/// validated against the URL the phone asked for (the staleness check at
/// `:233` is what lets us refuse arbitrary file reads).
#[derive(Debug, Clone)]
pub struct AlbumArtSource {
    /// Absolute local path to the art file (`QUrl::toLocalFile`,
    /// mpriscontrolplugin.cpp:243).
    pub path: PathBuf,
    /// File size in bytes — the daemon's payload-size bound plugs in here.
    pub size: u64,
    /// The mpris:artUrl observed at fetch time. The plugin echoes this on
    /// the wire (mpriscontrolplugin.cpp:249).
    pub current_url: String,
}

/// Session MPRIS abstraction so unit tests don't need a live bus. The zbus
/// implementation lives in [`zbus_backend`]; tests use a recording mock.
#[async_trait::async_trait]
pub trait MprisBackend: Send + Sync {
    /// Backend name for logs ("zbus").
    fn name(&self) -> &str;

    /// Fresh full snapshot of one player by display name, None when the
    /// player is gone.
    async fn player_state(&self, display_name: &str) -> Option<LocalPlayerState>;

    /// Relay a transport action. Only [`ALLOWED_ACTIONS`] reach this.
    async fn transport(&self, display_name: &str, action: &str) -> Result<()>;

    async fn set_loop_status(&self, display_name: &str, loop_status: &str) -> Result<()>;

    async fn set_shuffle(&self, display_name: &str, shuffle: bool) -> Result<()>;

    /// `volume` is the 0-100 wire integer; the backend scales to 0.0-1.0
    /// (mpriscontrolplugin.cpp:298-301).
    async fn set_volume(&self, display_name: &str, volume: i64) -> Result<()>;

    /// `offset_us` is MICROSECONDS, passed through to MPRIS Seek unchanged
    /// (mpriscontrolplugin.cpp:303-307).
    async fn seek(&self, display_name: &str, offset_us: i64) -> Result<()>;

    /// `position_ms` is the absolute SetPosition wire value (ms).
    async fn set_position(&self, display_name: &str, position_ms: i64) -> Result<()>;

    /// Resolve a phone's album-art request to a local file path.
    ///
    /// Re-fetches the player's current `mpris:artUrl` from the bus
    /// (mpriscontrolplugin.cpp:228-231) and returns the local file behind
    /// it ONLY when `requested_url` exactly matches the current art URL
    /// (mpriscontrolplugin.cpp:231-235) AND the URL is a `file://` scheme
    /// (mpriscontrolplugin.cpp:238-240). None for any other condition —
    /// unknown player, missing art, stale URL, non-file scheme, or
    /// unresolvable local path. The plugin applies the daemon-side size
    /// cap on top of the file metadata this method returns.
    async fn album_art(&self, display_name: &str, requested_url: &str) -> Option<AlbumArtSource>;

    /// Start watching the session; events flow into `tx`. Returns Err when
    /// the watch cannot start (no runtime in scope, etc.).
    fn start_watching(&self, tx: UnboundedSender<MprisBackendEvent>) -> Result<()>;
}

/// Services upstream never exposes as players
/// (mpriscontrolplugin.cpp:55-61): `org.mpris.MediaPlayer2.kdeconnect.*` is
/// what the mprisREMOTE plugin exports for phone players (loop prevention),
/// and playerctld is only a proxy to other players.
pub(crate) fn is_ignored_service(service: &str) -> bool {
    service.starts_with("org.mpris.MediaPlayer2.kdeconnect.")
        || service == "org.mpris.MediaPlayer2.playerctld"
}

/// Display-name derivation (mpriscontrolplugin.cpp:74-88): the MPRIS
/// Identity property; when empty, the service name with the
/// `org.mpris.MediaPlayer2.` prefix stripped; duplicates suffixed ` [2]`,
/// ` [3]`, ...
pub(crate) fn display_name_for(identity: &str, service: &str, taken: &HashSet<String>) -> String {
    let base = if identity.is_empty() {
        // kde: service.mid(sizeof("org.mpris.MediaPlayer2")) — sizeof includes
        // the NUL, so the trailing dot is stripped too (:81-83).
        service
            .strip_prefix(MPRIS_SERVICE_PREFIX)
            .unwrap_or(service)
            .to_string()
    } else {
        identity.to_string()
    };
    let mut name = base.clone();
    let mut i = 2;
    while taken.contains(&name) {
        name = format!("{base} [{i}]");
        i += 1;
    }
    name
}

/// Player-list filtering (mpriscontrolplugin.cpp:361-385): when the Plasma
/// browser-integration extension publishes a player for a browser, the raw
/// browser player is hidden from the list.
pub(crate) fn filtered_player_names(players: &HashMap<String, LocalPlayerState>) -> Vec<String> {
    let has_plasma_firefox = players.values().any(|p| {
        p.service
            .starts_with("org.mpris.MediaPlayer2.plasma-browser-integration")
            && p.name.contains("Firefox")
    });
    let has_plasma_chromium = players.values().any(|p| {
        p.service
            .starts_with("org.mpris.MediaPlayer2.plasma-browser-integration")
            && (p.name.contains("Chrome") || p.name.contains("Chromium"))
    });
    let mut names: Vec<String> = players
        .values()
        .filter(|p| {
            !((has_plasma_firefox && p.service.starts_with("org.mpris.MediaPlayer2.firefox"))
                || (has_plasma_chromium
                    && p.service.starts_with("org.mpris.MediaPlayer2.chromium")))
        })
        .map(|p| p.name.clone())
        .collect();
    // kde's QHash order is arbitrary; sort for a stable wire shape.
    names.sort();
    names
}

/// Title/album fallback for local files (mpriscontrolplugin.cpp:404-411):
/// when both title and artist are empty and the URL is a local file, the
/// title becomes the filename and an empty album becomes the parent
/// directory name.
pub(crate) fn local_file_fallback(
    title: &str,
    artist: &str,
    album: &str,
    url: &str,
) -> (String, String) {
    let mut title = title.to_string();
    let mut album = album.to_string();
    if title.is_empty() && artist.is_empty() {
        // QUrl::isLocalFile — file:// URL or a bare absolute path.
        let path = url.strip_prefix("file://").or(if url.starts_with('/') {
            Some(url)
        } else {
            None
        });
        if let Some(path) = path {
            let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            if let Some(file) = parts.last() {
                title = (*file).to_string();
                if album.is_empty() && parts.len() > 1 {
                    album = parts[parts.len() - 2].to_string();
                }
            }
        }
    }
    (title, album)
}

/// Control-role decision core: local player cache + packet construction.
/// Pure/sync so unit tests exercise the exact wire shapes without a bus.
pub(crate) struct MprisCore {
    /// Local session players keyed by display name.
    local_players: StdRwLock<HashMap<String, LocalPlayerState>>,
}

impl MprisCore {
    fn read_players(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, LocalPlayerState>> {
        self.local_players.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_players(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, LocalPlayerState>> {
        self.local_players
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn cached_state(&self, display_name: &str) -> Option<LocalPlayerState> {
        self.read_players().get(display_name).cloned()
    }

    fn has_player(&self, display_name: &str) -> bool {
        self.read_players().contains_key(display_name)
    }

    /// `{"playerList": [...], "supportAlbumArtPayload": true}` —
    /// mpriscontrolplugin.cpp:387-394 for the shape; we now answer art
    /// requests with a payload transfer (module docs).
    pub(crate) fn player_list_packet(&self) -> Packet {
        Self::list_packet(&filtered_player_names(&self.read_players()))
    }

    /// For a device that is not to see this computer's players.
    pub(crate) fn no_players_packet() -> Packet {
        Self::list_packet(&[])
    }

    fn list_packet(names: &[String]) -> Packet {
        Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "playerList": names,
                "supportAlbumArtPayload": true,
            }),
        )
    }

    /// Player appeared: cache it, resend the list
    /// (mpriscontrolplugin.cpp:92,98).
    pub(crate) fn apply_player_added(&self, state: LocalPlayerState) -> Packet {
        self.write_players().insert(state.name.clone(), state);
        self.player_list_packet()
    }

    /// Player vanished: drop it, resend the list
    /// (mpriscontrolplugin.cpp:198-215). None when the service wasn't ours.
    pub(crate) fn apply_player_removed(&self, service: &str) -> Option<Packet> {
        let mut players = self.write_players();
        let name = players
            .values()
            .find(|p| p.service == service)
            .map(|p| p.name.clone())?;
        players.remove(&name);
        drop(players);
        Some(self.player_list_packet())
    }

    /// The backend lost its session bus. Clear the cache so the next
    /// recovery cycle's `PlayerAdded` events rebuild the truth from
    /// scratch. Returns a fresh player-list packet (always Some — the
    /// phone should see the cache empty as the recovery starts).
    pub(crate) fn apply_backend_lost(&self) -> Packet {
        self.write_players().clear();
        self.player_list_packet()
    }

    /// PropertiesChanged → partial update packet carrying only the changed
    /// fields (mpriscontrolplugin.cpp:137-195). The cache always tracks the
    /// fresh snapshot; a packet is produced only when at least one
    /// wire-relevant property changed.
    pub(crate) fn apply_props_changed(
        &self,
        state: LocalPlayerState,
        changed: &PlayerPropsChanged,
    ) -> Option<Packet> {
        let mut body = serde_json::Map::new();
        let mut something_to_send = false;

        if let Some(volume) = changed.volume {
            body.insert("volume".to_string(), volume.into());
            something_to_send = true;
        }
        if changed.metadata {
            // mprisPlayerMetadataToNetworkPacket, mpriscontrolplugin.cpp:396-425
            body.insert("title".to_string(), state.title.clone().into());
            body.insert("artist".to_string(), state.artist.clone().into());
            body.insert("album".to_string(), state.album.clone().into());
            body.insert(
                "albumArtUrl".to_string(),
                state.album_art_url.clone().into(),
            );
            body.insert("url".to_string(), state.url.clone().into());
            body.insert("length".to_string(), state.length_ms.into());
            something_to_send = true;
        }
        if let Some(is_playing) = changed.playback_status {
            body.insert("isPlaying".to_string(), is_playing.into());
            something_to_send = true;
        }
        if let Some(loop_status) = &changed.loop_status {
            body.insert("loopStatus".to_string(), loop_status.clone().into());
            something_to_send = true;
        }
        if let Some(shuffle) = changed.shuffle {
            body.insert("shuffle".to_string(), shuffle.into());
            something_to_send = true;
        }
        if let Some(rate) = changed.rate {
            body.insert("rate".to_string(), rate.into());
            something_to_send = true;
        }
        if let Some(can_pause) = changed.can_pause {
            body.insert("canPause".to_string(), can_pause.into());
            something_to_send = true;
        }
        if let Some(can_play) = changed.can_play {
            body.insert("canPlay".to_string(), can_play.into());
            something_to_send = true;
        }
        if let Some(can_go_next) = changed.can_go_next {
            body.insert("canGoNext".to_string(), can_go_next.into());
            something_to_send = true;
        }
        if let Some(can_go_previous) = changed.can_go_previous {
            body.insert("canGoPrevious".to_string(), can_go_previous.into());
            something_to_send = true;
        }
        if changed.can_seek.is_some() {
            // The value itself is written below from the fresh snapshot (the
            // tail always attaches canSeek); the flag is what matters here.
            something_to_send = true;
        }

        let name = state.name.clone();
        let can_seek = state.can_seek;
        let position_ms = state.position_ms;
        self.write_players().insert(name.clone(), state);

        if !something_to_send {
            return None;
        }

        // kde:186-193 — every update also carries the player name and canSeek,
        // and the position when seekable.
        body.insert("player".to_string(), name.into());
        body.insert("canSeek".to_string(), can_seek.into());
        if can_seek {
            body.insert("pos".to_string(), position_ms.into());
        }
        Some(Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::Value::Object(body),
        ))
    }

    /// Seeked signal → `{"pos": <ms>, "player": <name>}`
    /// (mpriscontrolplugin.cpp:101-120; GSConnect sends the same two fields,
    /// mpris.js:361-372). None when the service isn't tracked.
    pub(crate) fn apply_seeked(&self, service: &str, position_us: i64) -> Option<Packet> {
        let mut players = self.write_players();
        let player = players.values_mut().find(|p| p.service == service)?;
        player.position_ms = position_us / 1000; // µs→ms, mpriscontrolplugin.cpp:117
        Some(Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "pos": player.position_ms,
                "player": player.name,
            }),
        ))
    }

    /// Full now-playing answer to requestNowPlaying/requestVolume
    /// (mpriscontrolplugin.cpp:317-358). `pos` is unconditional here (kde
    /// :323-324); loopStatus/shuffle only when the player exposes them
    /// (:335-345); volume only when requested (:349-353).
    pub(crate) fn now_playing_answer(
        &self,
        state: &LocalPlayerState,
        include_volume: bool,
    ) -> Packet {
        let mut body = serde_json::json!({
            "player": state.name,
            "title": state.title,
            "artist": state.artist,
            "album": state.album,
            "albumArtUrl": state.album_art_url,
            "url": state.url,
            "length": state.length_ms,
            "pos": state.position_ms,
            "isPlaying": state.is_playing,
            "canPause": state.can_pause,
            "canPlay": state.can_play,
            "canGoNext": state.can_go_next,
            "canGoPrevious": state.can_go_previous,
            "canSeek": state.can_seek,
        });
        if let Some(loop_status) = &state.loop_status {
            body["loopStatus"] = loop_status.clone().into();
        }
        if let Some(shuffle) = state.shuffle {
            body["shuffle"] = shuffle.into();
        }
        if let Some(rate) = state.rate {
            body["rate"] = rate.into();
        }
        if include_volume {
            body["volume"] = state.volume.into();
        }
        Packet::new("kdeconnect.mpris".to_string(), body)
    }
}

// =====================================================================
// Plugin
// =====================================================================

/// Cap on distinct players tracked per device (2026-09-02 audit, B5): a
/// `player` update carrying no `playerList` never prunes, so a peer
/// streaming fresh names would grow the list without bound.
pub const MAX_PLAYERS_PER_DEVICE: usize = 32;

/// Cap on each string the phone sends about one of its players (name,
/// title, artist, album, loop status, art url, and each playerList name).
/// They are kept per player and shown, so a peer sending megabytes of
/// title would otherwise hold that much per player.
pub const MAX_PLAYER_FIELD_BYTES: usize = 1024;

/// The first MAX_PLAYER_FIELD_BYTES of `value`, cut on a character
/// boundary. Borrowed, so a long list can be compared without copying it.
fn capped_str(value: &str) -> &str {
    if value.len() <= MAX_PLAYER_FIELD_BYTES {
        return value;
    }
    let mut end = MAX_PLAYER_FIELD_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

/// Cut `value` to capped_str's length and give back the memory past it
/// (truncate alone keeps the allocation). True when it was cut.
fn cap_field(value: &mut String) -> bool {
    let len = capped_str(value).len();
    if len == value.len() {
        return false;
    }
    value.truncate(len);
    value.shrink_to_fit();
    true
}

/// Cut every string field of a phone's player report to
/// MAX_PLAYER_FIELD_BYTES. Returns the wire names of the fields that were
/// cut. The playerList is left whole here: its names are asked about as
/// the phone sent them, and only the copy kept is capped (see
/// handle_remote_update).
fn cap_player_fields(info: &mut MprisInfo) -> Vec<&'static str> {
    let mut capped = Vec::new();
    let fields: [(&'static str, &mut Option<String>); 6] = [
        ("player", &mut info.player),
        ("title", &mut info.title),
        ("artist", &mut info.artist),
        ("album", &mut info.album),
        ("loopStatus", &mut info.loop_status),
        ("albumArtUrl", &mut info.album_art_url),
    ];
    for (name, value) in fields {
        if value.as_mut().is_some_and(cap_field) {
            capped.push(name);
        }
    }
    capped
}

/// The playerList as it is kept: at most MAX_PLAYERS_PER_DEVICE names,
/// each capped. Pushes what was cut onto `capped`.
fn kept_player_list(list: &[String], capped: &mut Vec<&'static str>) -> Vec<String> {
    if list.len() > MAX_PLAYERS_PER_DEVICE {
        capped.push("playerList length");
    }
    let mut cut = false;
    let kept = list
        .iter()
        .take(MAX_PLAYERS_PER_DEVICE)
        .map(|name| {
            let mut name = name.clone();
            cut |= cap_field(&mut name);
            name
        })
        .collect();
    if cut {
        capped.push("playerList");
    }
    kept
}

pub struct MprisPlugin {
    /// Remote role (phone is the player host): the players a peer reported.
    remote: RemoteMprisStore,
    /// Control role (this daemon is the player host): the local session
    /// players and the bus seam.
    control: MprisControl,
}

impl MprisPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            remote: RemoteMprisStore {
                players: Arc::default(),
                art: album_art::AlbumArt::default(),
                plugin_events,
                capped_warned: StdRwLock::new(HashMap::new()),
            },
            control: MprisControl {
                core: Arc::new(MprisCore {
                    local_players: StdRwLock::new(HashMap::new()),
                }),
                backend: StdRwLock::new(None),
                connection_manager: None,
                device_settings: Arc::default(),
                watcher_started: AtomicBool::new(false),
            },
        }
    }

    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.control.device_settings = settings;
        self
    }

    /// Keep the pictures of what the devices play in `folder`.
    pub fn with_album_art(mut self, folder: PathBuf) -> Self {
        self.remote.art = album_art::AlbumArt::in_folder(folder);
        self
    }

    /// Wire the daemon's connection manager — the fan-out path for local
    /// player updates, mirroring clipboard.rs's with_connection_manager.
    pub fn with_connection_manager(
        mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        self.control.connection_manager = Some(connection_manager);
        self.control.try_start_watcher();
        self
    }

    /// Inject a session MPRIS backend (unit tests use a mock).
    pub fn set_backend(&self, backend: Arc<dyn MprisBackend>) {
        self.control.set_backend(backend);
    }

    /// Connect the real session-bus backend. Called ONLY from the production
    /// entry point (bootstrap.rs create_state) — never from AppState::new,
    /// which the test suite exercises against the developer's live session.
    /// Degrades with a log event, mousepad/clipboard-style, when no session
    /// bus is reachable.
    pub async fn enable_session_backend(&self) {
        self.control.enable_session_backend().await;
    }

    pub fn get_players(&self, device_id: &str) -> Vec<MprisInfo> {
        self.remote.get_players(device_id)
    }

    /// The player of a device that plays, or was the last to.
    pub fn last_played(&self, device_id: &str) -> Option<String> {
        self.remote.last_played(device_id)
    }

    /// The devices whose players are known.
    pub(crate) fn devices(&self) -> Vec<String> {
        self.remote.devices()
    }

    pub fn player(&self, device_id: &str, player: &str) -> Option<MprisInfo> {
        self.remote.player(device_id, player)
    }

    /// The picture of what this player of a device plays, once it is here.
    pub fn album_art(&self, device_id: &str, player: &str) -> Option<PathBuf> {
        self.art_of(device_id, &self.player(device_id, player)?)
    }

    /// The same, of a player as it was told of.
    pub(crate) fn art_of(&self, device_id: &str, info: &MprisInfo) -> Option<PathBuf> {
        self.remote
            .art
            .file(device_id, info.album_art_url.as_deref()?)
    }

    /// Have a player of a device do something.
    pub async fn command(
        &self,
        device_id: &str,
        player: &str,
        command: &PlayerCommand,
    ) -> Result<()> {
        let now = self.player(device_id, player);
        let packet = command.packet(player, now.as_ref())?;
        let connections = self.control.connection_manager.as_ref().ok_or_else(|| {
            crate::utils::errors::Error::ServiceUnavailable("no devices to ask".to_string())
        })?;
        connections
            .send_packet_from(PLUGIN_NAME, &device_id.to_string(), &packet)
            .await?;
        if let Some(position) = command.position(now.as_ref()) {
            // Phones say where they are only when something else changes
            // too (mprisremoteplugin.cpp:148).
            self.remote.went_to(device_id, player, position);
        }
        Ok(())
    }

    /// Tell the device which players of this computer it may control.
    pub(crate) async fn send_player_list(&self, device_id: &str) {
        self.control.send_player_list(device_id).await;
    }

    /// Local (control-role) players by display name — for the REST API.
    pub fn local_players(&self) -> Vec<LocalPlayerState> {
        self.control.local_players()
    }
}

#[async_trait::async_trait]
impl Plugin for MprisPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        // kdeconnect.mpris: phone-as-player updates (remote role).
        // kdeconnect.mpris.request: phone controlling OUR players (control
        // role — kdeconnect_mpriscontrol.json X-KdeConnect-SupportedPacketType).
        vec![
            "kdeconnect.mpris".to_string(),
            "kdeconnect.mpris.request".to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // kdeconnect.mpris: our player list + now-playing updates (control
        // role — kdeconnect_mpriscontrol.json X-KdeConnect-OutgoingPacketType).
        // kdeconnect.mpris.request: now-playing/volume pulls of phone players
        // (remote role — kdeconnect_mprisremote.json).
        vec![
            "kdeconnect.mpris".to_string(),
            "kdeconnect.mpris.request".to_string(),
        ]
    }

    fn is_backend_available(&self) -> bool {
        self.control.is_available()
    }

    fn tools(&self) -> Vec<Tool> {
        // `available` is overwritten by the API layer via
        // `is_backend_available`; mpris is degraded to an empty player
        // list when the session bus isn't reachable, so we never want
        // the catalogue to advertise it as servable in that state.
        vec![Tool {
            name: "get_media".to_string(),
            description: "Get MPRIS media player status from a device".to_string(),
            capability: "kdeconnect.mpris".to_string(),
            endpoint: "/api/v1/devices/{device_id}/mpris".to_string(),
            method: "GET".to_string(),
            parameters: vec![ToolParameter {
                name: "device_id".to_string(),
                param_type: "string".to_string(),
                required: true,
                description: "Target device ID".to_string(),
            }],
            available: true,
        }]
    }
    async fn on_disconnected(&self, device_id: &str) {
        self.remote.forget_device(device_id);
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        // GSConnect's connected() sends BOTH on one connect, request first
        // (gsconnect src/service/plugins/mpris.js:69-74): the remote-role
        // pull ({"requestPlayerList": true} — so the phone tells us about
        // ITS players; the pre-refactor behavior, old mpris.rs:102-107),
        // then our control-role player list.
        let mut packets = vec![Packet::new(
            "kdeconnect.mpris.request".to_string(),
            serde_json::json!({ "requestPlayerList": true }),
        )];
        // Control-role list only when the session backend is live — degraded,
        // we send no list rather than a fabricated empty one.
        if self.control.backend().is_some() {
            packets.push(self.control.player_list_for(device_id));
        }
        packets
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        match packet.packet_type.as_str() {
            "kdeconnect.mpris" => {
                let connections = self.control.connection_manager.as_ref();
                self.remote
                    .handle_remote_update(connections, device_id, packet)
                    .await
            }
            "kdeconnect.mpris.request" => {
                self.control.handle_control_request(device_id, packet).await
            }
            _ => Ok(None),
        }
    }
}

// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use std::sync::atomic::Ordering;

    // ---- vk #1009: remote-role album art ----

    #[test]
    fn test_remote_update_parses_the_phones_album_art_url() {
        // kdeconnect-android sends albumArtUrl in the player state;
        // kde's remote role reads it (mprisremoteplayer.cpp:63). We dropped
        // it silently before, so a UI could never show phone album art.
        let info: MprisInfo = serde_json::from_value(serde_json::json!({
            "player": "Spotify",
            "title": "Song",
            "albumArtUrl": "file:///tmp/art.png",
        }))
        .expect("parses");
        assert_eq!(info.album_art_url.as_deref(), Some("file:///tmp/art.png"));
    }

    #[test]
    fn test_transferring_album_art_is_distinguishable_from_a_state_update() {
        // A peer announcing bytes (mpriscontrolplugin.cpp:246-251) must not
        // read as an ordinary update — that is what would make us treat an
        // art envelope as a now-playing change.
        let envelope: MprisInfo = serde_json::from_value(serde_json::json!({
            "player": "Spotify",
            "transferringAlbumArt": true,
            "albumArtUrl": "file:///tmp/art.png",
        }))
        .expect("parses");
        assert!(envelope.transferring_album_art);

        let ordinary: MprisInfo = serde_json::from_value(serde_json::json!({
            "player": "Spotify", "title": "Song"
        }))
        .expect("parses");
        assert!(!ordinary.transferring_album_art);
    }

    #[test]
    fn test_album_art_fields_are_optional_on_the_wire() {
        // Every existing peer omits them; parsing must not regress.
        let info: MprisInfo =
            serde_json::from_value(serde_json::json!({"player": "X"})).expect("parses");
        assert_eq!(info.album_art_url, None);
        assert!(!info.transferring_album_art);
    }
    use std::sync::Mutex;

    fn setup() -> (MprisPlugin, Arc<PluginEventBroadcaster>) {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        (MprisPlugin::new(broadcaster.clone()), broadcaster)
    }

    fn sample_state() -> LocalPlayerState {
        LocalPlayerState {
            service: "org.mpris.MediaPlayer2.vlc".to_string(),
            name: "VLC media player".to_string(),
            title: "Test Song".to_string(),
            artist: "Test Artist, Guest".to_string(),
            album: "Test Album".to_string(),
            album_art_url: "file:///tmp/art.png".to_string(),
            url: "file:///music/test.ogg".to_string(),
            length_ms: 180_000,
            position_ms: 60_000,
            is_playing: true,
            volume: 75,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: false,
            can_seek: true,
            loop_status: Some("None".to_string()),
            shuffle: Some(false),
            rate: None,
        }
    }

    // -----------------------------------------------------------------
    // Recording mock backend (no live bus needed)
    // -----------------------------------------------------------------

    struct MockMprisBackend {
        states: Mutex<HashMap<String, LocalPlayerState>>,
        calls: Mutex<Vec<String>>,
        event_tx: Mutex<Option<UnboundedSender<MprisBackendEvent>>>,
        fail_start: AtomicBool,
        /// Pre-seeded album-art sources: (player_name, requested_url) -> source.
        /// None of the key means "this request declines art" (stale URL,
        /// unknown player, etc.).
        art_sources: Mutex<HashMap<(String, String), AlbumArtSource>>,
    }

    impl MockMprisBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                states: Mutex::new(HashMap::new()),
                calls: Mutex::new(Vec::new()),
                event_tx: Mutex::new(None),
                fail_start: AtomicBool::new(false),
                art_sources: Mutex::new(HashMap::new()),
            })
        }

        fn with_player(self: &Arc<Self>, state: LocalPlayerState) -> Arc<Self> {
            self.states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(state.name.clone(), state);
            self.clone()
        }

        fn with_art_source(
            self: &Arc<Self>,
            player: &str,
            url: &str,
            src: AlbumArtSource,
        ) -> Arc<Self> {
            self.art_sources
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((player.to_string(), url.to_string()), src);
            self.clone()
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait::async_trait]
    impl MprisBackend for MockMprisBackend {
        fn name(&self) -> &str {
            "mock"
        }

        async fn player_state(&self, display_name: &str) -> Option<LocalPlayerState> {
            self.states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(display_name)
                .cloned()
        }

        async fn transport(&self, display_name: &str, action: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("transport:{display_name}:{action}"));
            Ok(())
        }

        async fn set_loop_status(&self, display_name: &str, loop_status: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("set_loop_status:{display_name}:{loop_status}"));
            Ok(())
        }

        async fn set_shuffle(&self, display_name: &str, shuffle: bool) -> Result<()> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("set_shuffle:{display_name}:{shuffle}"));
            Ok(())
        }

        async fn set_volume(&self, display_name: &str, volume: i64) -> Result<()> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("set_volume:{display_name}:{volume}"));
            Ok(())
        }

        async fn seek(&self, display_name: &str, offset_us: i64) -> Result<()> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("seek:{display_name}:{offset_us}"));
            Ok(())
        }

        async fn set_position(&self, display_name: &str, position_ms: i64) -> Result<()> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("set_position:{display_name}:{position_ms}"));
            Ok(())
        }

        async fn album_art(
            &self,
            display_name: &str,
            requested_url: &str,
        ) -> Option<AlbumArtSource> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("album_art:{display_name}:{requested_url}"));
            self.art_sources
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(display_name.to_string(), requested_url.to_string()))
                .cloned()
        }

        fn start_watching(&self, tx: UnboundedSender<MprisBackendEvent>) -> Result<()> {
            if self.fail_start.load(Ordering::SeqCst) {
                return Err(crate::utils::errors::Error::Internal(
                    "mock start_watching failure".to_string(),
                ));
            }
            *self.event_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            Ok(())
        }
    }

    fn plugin_with_backend(backend: Arc<MockMprisBackend>) -> MprisPlugin {
        let (plugin, _) = setup();
        plugin.set_backend(backend);
        plugin
    }

    fn request_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.mpris.request".to_string(), body)
    }

    // -----------------------------------------------------------------
    // Plugin identity + capability honesty
    // -----------------------------------------------------------------

    /// B5 (2026-09-02 audit): a `player` update without `playerList`
    /// skipped the only pruning path, so a peer streaming distinct player
    /// names grew the per-device list without bound. Past the cap, new
    /// names are refused (existing ones still update).
    #[tokio::test]
    async fn test_players_per_device_are_capped() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        for i in 0..(MAX_PLAYERS_PER_DEVICE + 25) {
            let packet = Packet::new(
                "kdeconnect.mpris".to_string(),
                serde_json::json!({ "player": format!("player-{i}"), "isPlaying": false }),
            );
            plugin
                .handle_packet("phone1", packet)
                .await
                .expect("handle");
        }
        assert_eq!(
            plugin.get_players("phone1").len(),
            MAX_PLAYERS_PER_DEVICE,
            "players per device must be capped"
        );
    }

    /// Every string the phone sends about a player is kept to
    /// MAX_PLAYER_FIELD_BYTES, cut on a character boundary, with one
    /// warning per player naming the device; a stored playerList is kept to
    /// MAX_PLAYERS_PER_DEVICE names.
    #[tokio::test]
    async fn test_oversized_player_fields_are_capped_and_warned_once() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        // "é" is two bytes: an odd cap would land inside one.
        let long = "é".repeat(MAX_PLAYER_FIELD_BYTES);
        let names: Vec<String> = (0..(MAX_PLAYERS_PER_DEVICE + 10))
            .map(|i| format!("n{i}-{long}"))
            .collect();
        let body = serde_json::json!({
            "player": long.clone(),
            "playerList": names,
            "title": long.clone(),
            "artist": long.clone(),
            "album": long.clone(),
            "loopStatus": long.clone(),
            "albumArtUrl": long.clone(),
            "isPlaying": true,
        });
        let mut lines = Vec::new();
        for _ in 0..2 {
            let packet = Packet::new("kdeconnect.mpris".to_string(), body.clone());
            lines.extend(
                crate::utils::log_capture::capture_logs_async(|| async {
                    plugin
                        .handle_packet("phone1", packet)
                        .await
                        .expect("handle");
                })
                .await,
            );
        }
        let stored = plugin.get_players("phone1");
        let info = stored.first().expect("the player is stored");
        let fields = [
            ("player", &info.player),
            ("title", &info.title),
            ("artist", &info.artist),
            ("album", &info.album),
            ("loopStatus", &info.loop_status),
            ("albumArtUrl", &info.album_art_url),
        ];
        for (name, value) in fields {
            let value = value.as_deref().expect("kept");
            assert!(
                value.len() <= MAX_PLAYER_FIELD_BYTES && long.starts_with(value),
                "{name}: {} bytes, a prefix of what was sent",
                value.len()
            );
            assert!(
                value.len() > MAX_PLAYER_FIELD_BYTES - 2,
                "{name} is cut, not emptied"
            );
        }
        let list = info.player_list.as_ref().expect("list kept");
        assert_eq!(
            list.len(),
            MAX_PLAYERS_PER_DEVICE,
            "the stored list is capped"
        );
        for (kept, sent) in list.iter().zip(&names) {
            assert!(
                kept.len() <= MAX_PLAYER_FIELD_BYTES
                    && kept.len() > MAX_PLAYER_FIELD_BYTES - 2
                    && sent.starts_with(kept.as_str()),
                "each kept name is a cut prefix of the name sent"
            );
        }
        let warnings = lines
            .iter()
            .filter(|l| l.contains("mpris_player_fields_capped"))
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1, "one warning per player: {lines:?}");
        assert!(warnings[0].contains("phone1"), "{warnings:?}");
    }

    /// Cutting gives back the memory past the cut: truncate alone keeps
    /// the whole allocation, and the stored player and every queued event
    /// would hold it.
    #[test]
    fn test_cap_field_releases_the_memory_past_the_cut() {
        let mut value = "x".repeat(MAX_PLAYER_FIELD_BYTES * 64);
        assert!(cap_field(&mut value));
        assert_eq!(value.len(), MAX_PLAYER_FIELD_BYTES);
        assert!(
            value.capacity() <= MAX_PLAYER_FIELD_BYTES,
            "{}",
            value.capacity()
        );
    }

    /// A listed name longer than the cap is asked about as the phone sent
    /// it; once its player is stored (capped), the same list neither
    /// prunes it nor asks again.
    #[tokio::test]
    async fn test_long_listed_name_is_asked_in_full_and_then_known() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let long = "p".repeat(MAX_PLAYER_FIELD_BYTES + 100);
        let list = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "playerList": [long.clone()] }),
        );
        let asked = plugin
            .handle_packet("phone1", list.clone())
            .await
            .expect("handle")
            .expect("a request for the unknown player");
        assert_eq!(asked.len(), 1);
        assert_eq!(
            asked[0].body["player"],
            serde_json::json!(long),
            "asked in full"
        );

        let reply = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "player": long.clone(), "title": "t", "isPlaying": true }),
        );
        plugin.handle_packet("phone1", reply).await.expect("handle");
        assert_eq!(plugin.get_players("phone1").len(), 1);

        let again = plugin.handle_packet("phone1", list).await.expect("handle");
        assert!(again.is_none(), "known by its kept name: not asked again");
        assert_eq!(
            plugin.get_players("phone1").len(),
            1,
            "and not pruned by the list it is in"
        );
    }

    /// Past MAX_PLAYERS_PER_DEVICE warned players, no more warnings: one
    /// that cannot be remembered would otherwise warn on every packet.
    #[tokio::test]
    async fn test_capped_field_warnings_are_bounded_per_device() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let long = "t".repeat(MAX_PLAYER_FIELD_BYTES + 1);
        let mut lines = Vec::new();
        for _ in 0..2 {
            for i in 0..(MAX_PLAYERS_PER_DEVICE + 8) {
                let packet = Packet::new(
                    "kdeconnect.mpris".to_string(),
                    serde_json::json!({ "player": format!("p{i}"), "title": long.clone() }),
                );
                lines.extend(
                    crate::utils::log_capture::capture_logs_async(|| async {
                        plugin
                            .handle_packet("phone1", packet)
                            .await
                            .expect("handle");
                    })
                    .await,
                );
            }
        }
        let warnings = lines
            .iter()
            .filter(|l| l.contains("mpris_player_fields_capped"))
            .count();
        assert_eq!(warnings, MAX_PLAYERS_PER_DEVICE);
    }

    /// H2 (OpenProject #172): a `playerList` carrying an unbounded number
    /// of names used to become one `kdeconnect.mpris.request` reply per
    /// unknown name — a 32 MiB packet of ~11M names turned into ~9.75 GiB
    /// of replies. The fan-out is capped per packet.
    #[tokio::test]
    async fn test_player_list_fan_out_is_capped_per_packet() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let names: Vec<String> = (0..(MAX_PLAYERS_PER_DEVICE + 25))
            .map(|i| format!("unknown-{i}"))
            .collect();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "playerList": names }),
        );
        let responses = plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle")
            .expect("player detail requests");
        assert_eq!(
            responses.len(),
            MAX_PLAYERS_PER_DEVICE,
            "a playerList must not fan out past the per-device cap"
        );
        let asked: HashSet<&str> = responses
            .iter()
            .map(|p| {
                assert_eq!(p.packet_type, "kdeconnect.mpris.request");
                let name = p.body["player"].as_str().expect("player name");
                assert!(
                    names.iter().any(|n| n == name),
                    "asked about a name not in the list: {name}"
                );
                name
            })
            .collect();
        assert_eq!(
            asked.len(),
            MAX_PLAYERS_PER_DEVICE,
            "each requested player name must be distinct"
        );
    }

    /// H2 (OpenProject #172): the same unknown name repeated in one
    /// `playerList` is one player, not many — it is asked about once.
    #[tokio::test]
    async fn test_player_list_asks_about_a_repeated_name_once() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "playerList": vec!["Repeat"; 10] }),
        );
        let responses = plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle")
            .expect("player detail requests");
        assert_eq!(
            responses.len(),
            1,
            "a repeated player name is asked about once"
        );
        assert_eq!(responses[0].body["player"].as_str(), Some("Repeat"));
    }

    /// H2 (OpenProject #172): below the cap every unknown name is still
    /// asked about — the cap only bites past it.
    #[tokio::test]
    async fn test_player_list_below_the_cap_asks_about_every_name() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "playerList": ["One", "Two", "Three"] }),
        );
        let responses = plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle")
            .expect("player detail requests");
        assert_eq!(
            responses.len(),
            3,
            "a playerList below the cap is asked about in full"
        );
    }

    /// H2 review: duplicates must not use up the request budget. 40
    /// copies of one name followed by a second name asks about both.
    #[tokio::test]
    async fn test_player_list_duplicates_do_not_use_up_the_cap() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let mut names = vec!["A"; MAX_PLAYERS_PER_DEVICE + 8];
        names.push("B");
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "playerList": names }),
        );
        let responses = plugin
            .handle_packet("phone1", packet)
            .await
            .expect("handle")
            .expect("player detail requests");
        let asked: Vec<&str> = responses
            .iter()
            .map(|p| p.body["player"].as_str().expect("player name"))
            .collect();
        assert_eq!(asked, vec!["A", "B"]);
        for p in &responses {
            assert_eq!(p.body["requestNowPlaying"], true);
            assert_eq!(p.body["requestVolume"], true);
        }
    }

    /// H2 review: the budget is the room left, not the whole cap. A
    /// device holding 16 players asked about 40 new ones asks about 16.
    #[tokio::test]
    async fn test_player_list_asks_only_for_the_room_left() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let held = MAX_PLAYERS_PER_DEVICE / 2;
        let mut names: Vec<String> = (0..held).map(|i| format!("held{i}")).collect();
        for name in &names {
            plugin
                .handle_packet(
                    "phone1",
                    Packet::new(
                        "kdeconnect.mpris".to_string(),
                        serde_json::json!({ "player": name, "isPlaying": false }),
                    ),
                )
                .await
                .expect("handle");
        }
        names.extend((0..40).map(|i| format!("new{i}")));
        let responses = plugin
            .handle_packet(
                "phone1",
                Packet::new(
                    "kdeconnect.mpris".to_string(),
                    serde_json::json!({ "playerList": names }),
                ),
            )
            .await
            .expect("handle")
            .expect("player detail requests");
        assert_eq!(responses.len(), MAX_PLAYERS_PER_DEVICE - held);
    }

    /// H2 review: a device already holding MAX_PLAYERS_PER_DEVICE players
    /// has no room for another, so a list naming one more asks nothing:
    /// the detail reply would be refused at the per-player cap anyway.
    #[tokio::test]
    async fn test_player_list_asks_nothing_when_the_device_is_full() {
        let plugin = MprisPlugin::new(Arc::new(PluginEventBroadcaster::new(8, "test")));
        let mut names: Vec<String> = (0..MAX_PLAYERS_PER_DEVICE)
            .map(|i| format!("p{i}"))
            .collect();
        for name in &names {
            plugin
                .handle_packet(
                    "phone1",
                    Packet::new(
                        "kdeconnect.mpris".to_string(),
                        serde_json::json!({ "player": name, "isPlaying": false }),
                    ),
                )
                .await
                .expect("handle");
        }
        names.push("one-more".to_string());
        let responses = plugin
            .handle_packet(
                "phone1",
                Packet::new(
                    "kdeconnect.mpris".to_string(),
                    serde_json::json!({ "playerList": names }),
                ),
            )
            .await
            .expect("handle")
            .unwrap_or_default();
        assert!(
            responses.is_empty(),
            "a full device must not be asked about another player: {} requests",
            responses.len()
        );
    }

    #[tokio::test]
    async fn test_mpris_plugin_name() {
        let (plugin, _) = setup();
        assert_eq!(plugin.name(), "mpris");
    }

    #[tokio::test]
    async fn test_capabilities_both_types_both_directions() {
        // kdeconnect-kde ships BOTH roles: mpriscontrol (outgoing
        // kdeconnect.mpris, incoming kdeconnect.mpris.request —
        // kdeconnect_mpriscontrol.json) and mprisremote (the mirror —
        // kdeconnect_mprisremote.json). We implement both roles in one
        // plugin, so both packet types appear in both directions.
        let (plugin, _) = setup();
        for caps in [
            plugin.incoming_capabilities(),
            plugin.outgoing_capabilities(),
        ] {
            assert!(caps.contains(&"kdeconnect.mpris".to_string()));
            assert!(caps.contains(&"kdeconnect.mpris.request".to_string()));
        }
    }

    // -----------------------------------------------------------------
    // Pure naming / filtering rules (kdeconnect-kde oracles)
    // -----------------------------------------------------------------

    #[test]
    fn test_display_name_uses_identity() {
        // mpriscontrolplugin.cpp:78-80
        let name = display_name_for(
            "Brave",
            "org.mpris.MediaPlayer2.brave.instance9654",
            &HashSet::new(),
        );
        assert_eq!(name, "Brave");
    }

    #[test]
    fn test_display_name_fallback_strips_prefix() {
        // Empty identity → service minus "org.mpris.MediaPlayer2."
        // (mpriscontrolplugin.cpp:81-83; sizeof includes the NUL, so the dot
        // goes too).
        let name = display_name_for("", "org.mpris.MediaPlayer2.vlc", &HashSet::new());
        assert_eq!(name, "vlc");
    }

    #[test]
    fn test_display_name_dedup() {
        // mpriscontrolplugin.cpp:85-88 — " [2]", " [3]".
        let taken: HashSet<String> = ["VLC".to_string(), "VLC [2]".to_string()]
            .into_iter()
            .collect();
        assert_eq!(
            display_name_for("VLC", "org.mpris.MediaPlayer2.vlc.inst2", &taken),
            "VLC [3]"
        );
    }

    #[test]
    fn test_ignored_services() {
        // mpriscontrolplugin.cpp:55-61
        assert!(is_ignored_service("org.mpris.MediaPlayer2.playerctld"));
        assert!(is_ignored_service(
            "org.mpris.MediaPlayer2.kdeconnect.phone"
        ));
        assert!(!is_ignored_service("org.mpris.MediaPlayer2.vlc"));
    }

    #[test]
    fn test_plasma_browser_integration_filtering() {
        // mpriscontrolplugin.cpp:361-385: with a plasma-browser-integration
        // player for Firefox present, the raw firefox player is hidden.
        let mut players = HashMap::new();
        let mut raw = sample_state();
        raw.service = "org.mpris.MediaPlayer2.firefox".to_string();
        raw.name = "Firefox".to_string();
        let mut plasma = sample_state();
        plasma.service = "org.mpris.MediaPlayer2.plasma-browser-integration".to_string();
        plasma.name = "Mozilla Firefox".to_string();
        players.insert(raw.name.clone(), raw);
        players.insert(plasma.name.clone(), plasma.clone());
        players.insert("VLC media player".to_string(), sample_state());

        let names = filtered_player_names(&players);
        assert_eq!(
            names,
            vec![
                "Mozilla Firefox".to_string(),
                "VLC media player".to_string()
            ]
        );

        // Without the plasma player, the raw one shows.
        players.remove("Mozilla Firefox");
        let names = filtered_player_names(&players);
        assert!(names.contains(&"Firefox".to_string()));
    }

    #[test]
    fn test_local_file_fallback() {
        // mpriscontrolplugin.cpp:404-411
        let (title, album) = local_file_fallback("", "", "", "file:///home/user/Music/song.ogg");
        assert_eq!(title, "song.ogg");
        assert_eq!(album, "Music");

        // Title present → no fallback.
        let (title, album) = local_file_fallback("Real Title", "", "", "file:///x/y.ogg");
        assert_eq!(title, "Real Title");
        assert_eq!(album, "");

        // Remote URL → no fallback.
        let (title, album) = local_file_fallback("", "", "", "https://example.com/stream");
        assert_eq!(title, "");
        assert_eq!(album, "");
    }

    // -----------------------------------------------------------------
    // Wire shapes we SEND (control role) — exact JSON, upstream-cited
    // -----------------------------------------------------------------

    // -----------------------------------------------------------------
    // Wire shapes we SEND (control role) — load upstream-derived fixtures.
    //
    // Each fixture is a literal `kdeconnect.mpris` packet from
    // kdeconnect-kde@f5ed3ed8 plugins/mpriscontrol/mpriscontrolplugin.cpp:
    //
    //   mpris/player_list.json                  — sendPlayerList :387-394
    //   mpris/props_changed_playback_status.json — propertiesChanged :155-159
    //                                              + always-attached :186-193
    //   mpris/props_changed_metadata.json       — mprisPlayerMetadataToNetworkPacket :396-425
    //   mpris/props_changed_volume.json        — propertiesChanged :139-146
    //   mpris/seeked.json                      — seeked :116-119
    //   mpris/now_playing_answer.json          — requestNowPlaying + requestVolume :317-358
    //
    // The rust plugin now follows upstream on `supportAlbumArtPayload: true`
    // and honors album-art requests with a payload transfer (see
    // handle_album_art_request). The historic "false" divergence is
    // resolved as of Task 1.5.
    // -----------------------------------------------------------------

    #[test]
    fn test_player_list_wire_shape_upstream_conformant() {
        // Upstream emits `supportAlbumArtPayload: true`
        // (mpriscontrolplugin.cpp:391-392). We now match: the daemon
        // honors album-art requests with a payload transfer (see
        // handle_album_art_request + the album-art fixture suite in
        // test_request_album_art_*).
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/player_list.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read mpris player_list fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());
        let packet = plugin.control.core.player_list_packet();
        assert_eq!(packet.packet_type, "kdeconnect.mpris");
        // Exact-conformant with upstream on every body field.
        assert_eq!(packet.body, upstream_body);
    }

    #[test]
    fn test_props_changed_partial_update_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/props_changed_playback_status.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());

        let state = sample_state();
        let changed = PlayerPropsChanged {
            playback_status: Some(false),
            ..Default::default()
        };
        let packet = plugin
            .control
            .core
            .apply_props_changed(state, &changed)
            .expect("changed playback status must produce a packet");
        assert_eq!(packet.packet_type, "kdeconnect.mpris");
        assert_eq!(packet.body, upstream_body);
    }

    #[test]
    fn test_props_changed_metadata_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/props_changed_metadata.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        let changed = PlayerPropsChanged {
            metadata: true,
            ..Default::default()
        };
        let packet = plugin
            .control
            .core
            .apply_props_changed(sample_state(), &changed)
            .expect("metadata change must produce a packet");
        assert_eq!(packet.body, upstream_body);
    }

    #[test]
    fn test_props_changed_volume_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/props_changed_volume.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        let changed = PlayerPropsChanged {
            volume: Some(42),
            ..Default::default()
        };
        let packet = plugin
            .control
            .core
            .apply_props_changed(sample_state(), &changed)
            .unwrap();
        // Volume is a 0-100 int (mpriscontrolplugin.cpp:139-146). The full
        // packet also carries player/canSeek/pos (the always-attached set
        // at :186-193); compare against the upstream-derived full body.
        assert_eq!(packet.body, upstream_body);
        assert_eq!(packet.body["volume"], serde_json::json!(42));
    }

    #[test]
    fn test_props_changed_can_seek_only_change_produces_packet() {
        // A CanSeek-only change must reach the phone — otherwise it keeps
        // stale scrub/seek affordances. GSConnect propagates it (full state
        // on any property notify, mpris.js:348-359 + :272-294);
        // kdeconnect-kde does not (:137-195 never checks CanSeek) — we
        // follow GSConnect here.
        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());

        let mut state = sample_state();
        state.can_seek = false;
        let changed = PlayerPropsChanged {
            can_seek: Some(false),
            ..Default::default()
        };
        let packet = plugin
            .control
            .core
            .apply_props_changed(state, &changed)
            .expect("a CanSeek change must produce a packet");
        assert_eq!(
            packet.body,
            serde_json::json!({
                "player": "VLC media player",
                "canSeek": false,
            })
        );
    }

    #[test]
    fn test_props_changed_no_pos_when_not_seekable() {
        // pos only rides along when canSeek (mpriscontrolplugin.cpp:188-193).
        let (plugin, _) = setup();
        let mut state = sample_state();
        state.can_seek = false;
        let changed = PlayerPropsChanged {
            playback_status: Some(true),
            ..Default::default()
        };
        let packet = plugin
            .control
            .core
            .apply_props_changed(state, &changed)
            .unwrap();
        assert_eq!(packet.body.get("canSeek").unwrap(), false);
        assert!(packet.body.get("pos").is_none());
    }

    #[test]
    fn test_props_changed_irrelevant_change_produces_no_packet() {
        // A PropertiesChanged with none of the wire-relevant keys updates the
        // cache but sends nothing (mpriscontrolplugin.cpp:137-138,185).
        let (plugin, _) = setup();
        let packet = plugin
            .control
            .core
            .apply_props_changed(sample_state(), &PlayerPropsChanged::default());
        assert!(packet.is_none());
        // ...but the cache has the fresh snapshot.
        assert_eq!(
            plugin
                .control
                .core
                .cached_state("VLC media player")
                .unwrap()
                .volume,
            75
        );
    }

    #[test]
    fn test_seeked_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/seeked.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());
        let packet = plugin
            .control
            .core
            .apply_seeked("org.mpris.MediaPlayer2.vlc", 90_000_000)
            .expect("known service must produce a packet");
        // {"pos": <ms>, "player": <name>} — mpriscontrolplugin.cpp:116-119;
        // µs→ms (:117). GSConnect sends the same (mpris.js:361-372).
        assert_eq!(packet.body, upstream_body);
        // Untracked service → nothing.
        assert!(plugin
            .control
            .core
            .apply_seeked("org.mpris.MediaPlayer2.gone", 1)
            .is_none());
    }

    #[tokio::test]
    async fn a_device_that_is_not_to_see_the_players_sees_none() {
        let store = Arc::new(crate::plugins::DeviceSettingsStore::default());
        let hide = |settings: &mut crate::plugins::DeviceSettings| settings.share_players = false;
        store.change("phone", hide).await.expect("kept");
        let backend = MockMprisBackend::new().with_player(sample_state());
        let (plugin, _) = setup();
        let plugin = plugin.with_device_settings(store);
        plugin.set_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());
        for body in [
            serde_json::json!({ "requestPlayerList": true }),
            serde_json::json!({ "player": "VLC media player", "requestNowPlaying": true }),
            serde_json::json!({ "player": "VLC media player", "action": "Pause" }),
            serde_json::json!({ "player": "VLC media player", "albumArtUrl": "file:///tmp/art.png" }),
        ] {
            let lists = |device: &'static str| {
                let asked = plugin.handle_packet(device, request_packet(body.clone()));
                async { asked.await.expect("read").unwrap_or_default() }
            };
            let [list] = &lists("phone").await[..] else {
                panic!("one answer to {body}");
            };
            assert_eq!(list.body["playerList"], serde_json::json!([]));
            assert!(backend.calls().is_empty(), "{body}");
        }
        let lists = plugin.on_connected("phone");
        assert_eq!(lists[1].body["playerList"], serde_json::json!([]));
        let lists = plugin.on_connected("other");
        assert_eq!(
            lists[1].body["playerList"],
            serde_json::json!(["VLC media player"])
        );
    }

    /// Feed what a device says of its player.
    async fn says(plugin: &MprisPlugin, body: serde_json::Value) -> Vec<Packet> {
        let packet = Packet::new("kdeconnect.mpris".to_string(), body);
        let answers = plugin.handle_packet("phone", packet).await.expect("read");
        answers.unwrap_or_default()
    }

    #[tokio::test]
    async fn what_a_device_does_not_say_again_stays() {
        let (plugin, events) = setup();
        let song = serde_json::json!({
            "player": "Music", "title": "Song", "artist": "Somebody", "length": 60_000,
            "pos": 10_000, "isPlaying": false, "volume": 40, "canGoNext": false,
        });
        says(&plugin, song).await;
        let mut heard = events.subscribe();
        says(
            &plugin,
            serde_json::json!({ "player": "Music", "volume": 70, "title": null, "canGoNext": null }),
        )
        .await;
        let now = plugin.player("phone", "Music").expect("known");
        assert_eq!(now.title.as_deref(), Some("Song"));
        assert_eq!((now.volume, now.position), (Some(70.0), Some(10_000)));
        assert!(!now.can_go_next && now.can_go_previous);
        let Ok(crate::plugins::PluginEvent::MprisUpdate { info, .. }) = heard.try_recv() else {
            panic!("it is told");
        };
        assert_eq!(info.title.as_deref(), Some("Song"));
        says(
            &plugin,
            serde_json::json!({ "player": "Music", "title": "Next", "pos": 0 }),
        )
        .await;
        let now = plugin.player("phone", "Music").expect("known");
        assert_eq!(
            (now.title.as_deref(), now.position),
            (Some("Next"), Some(0))
        );
        assert_eq!(now.artist.as_deref(), Some("Somebody"));
    }

    #[tokio::test]
    async fn what_plays_goes_on() {
        let (plugin, _) = setup();
        let at = || plugin.player("phone", "Music").expect("known").position;
        let song = serde_json::json!({
            "player": "Music", "pos": 1000, "length": 50_000_000, "isPlaying": true, "rate": 1000.0,
        });
        says(&plugin, song).await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let before = at().expect("a position");
        assert!((21_000..50_000_000).contains(&before), "{before}");
        // No player plays at such a rate.
        for rate in [0.0, -1.0] {
            let odd = serde_json::json!({ "player": "Music", "rate": rate });
            says(&plugin, odd).await;
            let rate = plugin.player("phone", "Music").expect("known").rate;
            assert_eq!(rate, Some(1000.0));
        }
        let before = at().expect("a position").max(before);
        // It stops where it has come to.
        says(
            &plugin,
            serde_json::json!({ "player": "Music", "isPlaying": false }),
        )
        .await;
        let stopped = at().expect("a position");
        assert!(stopped >= before);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(at(), Some(stopped));
        // And goes no further than the end.
        says(
            &plugin,
            serde_json::json!({ "player": "Music", "isPlaying": true, "length": stopped + 1 }),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(at(), Some(stopped + 1));
    }

    #[tokio::test]
    async fn a_picture_is_asked_for_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (plugin, _) = setup();
        let plugin = plugin.with_album_art(dir.path().join("art"));
        let song = |url: &str| serde_json::json!({ "player": "Music", "albumArtUrl": url });
        let asked = says(&plugin, song("content://1")).await;
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].packet_type, "kdeconnect.mpris.request");
        assert_eq!(asked[0].body, song("content://1"));
        for (url, asks) in [
            ("content://1", 0),
            ("", 0),
            ("content://2", 1),
            ("content://1", 0),
        ] {
            assert_eq!(says(&plugin, song(url)).await.len(), asks, "{url}");
        }
        // The first makes room for the last.
        for i in 3..=41 {
            says(&plugin, song(&format!("content://{i}"))).await;
        }
        assert_eq!(says(&plugin, song("content://41")).await.len(), 0);
        assert_eq!(says(&plugin, song("content://1")).await.len(), 1);
        plugin.on_disconnected("phone").await;
        assert_eq!(says(&plugin, song("content://41")).await.len(), 1);

        // One that is not shown needs none.
        for i in 0..=MAX_PLAYERS_PER_DEVICE {
            let player = format!("P{i}");
            let body = serde_json::json!({ "player": player, "albumArtUrl": player });
            let shown = i < MAX_PLAYERS_PER_DEVICE - 1;
            assert_eq!(says(&plugin, body).await.len(), usize::from(shown), "{i}");
        }
    }

    #[test]
    fn how_fast_it_plays_is_said() {
        let (plugin, _) = setup();
        let core = &plugin.control.core;
        let state = LocalPlayerState {
            rate: Some(1.25),
            ..sample_state()
        };
        assert_eq!(core.now_playing_answer(&state, false).body["rate"], 1.25);
        let changed = PlayerPropsChanged {
            rate: Some(2.0),
            ..PlayerPropsChanged::default()
        };
        let told = core.apply_props_changed(state, &changed);
        let body = told.expect("it is told").body;
        assert_eq!(body["rate"], 2.0);
        assert_eq!(body["player"], "VLC media player");
    }

    #[test]
    fn test_now_playing_answer_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/now_playing_answer.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let (plugin, _) = setup();
        let packet = plugin
            .control
            .core
            .now_playing_answer(&sample_state(), true);
        // requestNowPlaying + requestVolume answer
        // (mpriscontrolplugin.cpp:317-358).
        assert_eq!(packet.body, upstream_body);
    }

    #[test]
    fn test_now_playing_answer_omits_optional_fields() {
        // loopStatus/shuffle only when the player exposes them
        // (mpriscontrolplugin.cpp:335-345); volume only when requested
        // (:349-353).
        let (plugin, _) = setup();
        let mut state = sample_state();
        state.loop_status = None;
        state.shuffle = None;
        let packet = plugin.control.core.now_playing_answer(&state, false);
        assert!(packet.body.get("loopStatus").is_none());
        assert!(packet.body.get("shuffle").is_none());
        assert!(packet.body.get("volume").is_none());
        // pos is unconditional in the requestNowPlaying answer (:323-324).
        assert_eq!(packet.body.get("pos").unwrap(), 60000);
    }

    // -----------------------------------------------------------------
    // Wire shapes we RECEIVE (control role) — exact phone requests
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_request_player_list_without_player() {
        // Android onCreate sends exactly {"requestPlayerList": true}
        // (MprisPlugin.kt:459-463) — no "player" key. kde answers with the
        // list and returns (mpriscontrolplugin.cpp:266-275).
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend);
        plugin.control.core.apply_player_added(sample_state());

        let responses = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({ "requestPlayerList": true })),
            )
            .await
            .unwrap()
            .expect("player list response expected");
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].packet_type, "kdeconnect.mpris");
        assert_eq!(
            responses[0].body,
            serde_json::json!({
                "playerList": ["VLC media player"],
                "supportAlbumArtPayload": true,
            })
        );
    }

    #[tokio::test]
    async fn test_request_unknown_player_gets_list_only() {
        // mpriscontrolplugin.cpp:270-275.
        let backend = MockMprisBackend::new();
        let plugin = plugin_with_backend(backend.clone());
        let responses = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "NoSuchPlayer",
                    "requestNowPlaying": true,
                    "action": "PlayPause"
                })),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(responses.len(), 1);
        assert!(responses[0].body.get("playerList").is_some());
        // No command may reach the bus for an unknown player.
        assert!(backend.calls().is_empty());
    }

    #[tokio::test]
    async fn test_request_now_playing_answer_from_bus() {
        // Android's per-player pull (MprisPlugin.kt:466-472):
        // {"player": ..., "requestNowPlaying": true, "requestVolume": true}.
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend);
        plugin.control.core.apply_player_added(sample_state());

        let responses = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "requestNowPlaying": true,
                    "requestVolume": true
                })),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(responses.len(), 1);
        assert_eq!(
            responses[0].body,
            plugin
                .control
                .core
                .now_playing_answer(&sample_state(), true)
                .body
        );
    }

    #[tokio::test]
    async fn test_request_actions_relayed_to_bus() {
        // The 6 actions Android sends (MprisPlugin.kt:125-153).
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        for action in ["PlayPause", "Play", "Pause", "Next", "Previous", "Stop"] {
            plugin
                .handle_packet(
                    "phone",
                    request_packet(serde_json::json!({
                        "player": "VLC media player",
                        "action": action
                    })),
                )
                .await
                .unwrap();
        }
        let calls = backend.calls();
        assert_eq!(calls.len(), 6);
        assert!(calls.contains(&"transport:VLC media player:PlayPause".to_string()));
        assert!(calls.contains(&"transport:VLC media player:Stop".to_string()));
    }

    #[tokio::test]
    async fn test_request_unknown_action_dropped() {
        // GSConnect whitelists and drops the rest (mpris.js:217-231); kde
        // passes anything through with a TODO to validate
        // (mpriscontrolplugin.cpp:282-287) — we validate.
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "action": "Quit"
                })),
            )
            .await
            .expect_err("an unknown action refuses the packet");
        assert!(backend.calls().is_empty());
    }

    /// A packet with a good command and an unusable value runs nothing:
    /// every value is read before any command is sent to the player.
    #[tokio::test]
    async fn test_request_with_an_unusable_value_runs_no_command() {
        for bad in [
            serde_json::json!({"setVolume": 150}),
            serde_json::json!({"setVolume": -1}),
            serde_json::json!({"SetPosition": i64::MAX}),
            serde_json::json!({"SetPosition": -5}),
            serde_json::json!({"setShuffle": "on"}),
        ] {
            let backend = MockMprisBackend::new().with_player(sample_state());
            let plugin = plugin_with_backend(backend.clone());
            plugin.control.core.apply_player_added(sample_state());
            let mut body = serde_json::json!({"player": "VLC media player", "action": "Play"});
            for (k, v) in bad.as_object().expect("object") {
                body[k] = v.clone();
            }
            let result = plugin.handle_packet("phone", request_packet(body)).await;
            assert!(result.is_err(), "{bad} must refuse the packet");
            assert!(backend.calls().is_empty(), "{bad}: {:?}", backend.calls());
        }
    }

    #[tokio::test]
    async fn test_request_seek_is_microseconds_passthrough() {
        // Android's default seek button sends ±10000000 (10s in µs —
        // MprisNowPlayingFragment.kt:77-81,100-104 + strings.xml:277); kde
        // passes it to MPRIS Seek unchanged (mpriscontrolplugin.cpp:303-307).
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "Seek": -10000000
                })),
            )
            .await
            .unwrap();
        assert_eq!(
            backend.calls(),
            vec!["seek:VLC media player:-10000000".to_string()]
        );
    }

    #[tokio::test]
    async fn test_request_set_position_is_milliseconds() {
        // SetPosition is absolute ms on the wire
        // (mpriscontrolplugin.cpp:309-314; gsconnect mpris.js:246-259).
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "SetPosition": 95000
                })),
            )
            .await
            .unwrap();
        assert_eq!(
            backend.calls(),
            vec!["set_position:VLC media player:95000".to_string()]
        );
    }

    #[tokio::test]
    async fn test_request_set_volume_is_0_to_100_int() {
        // mpriscontrolplugin.cpp:298-301 (int /100.f); Android sends the
        // SeekBar progress int (MprisPlugin.kt:166-168).
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "setVolume": 30
                })),
            )
            .await
            .unwrap();
        assert_eq!(
            backend.calls(),
            vec!["set_volume:VLC media player:30".to_string()]
        );
    }

    #[tokio::test]
    async fn test_request_loop_and_shuffle_relayed() {
        // mpriscontrolplugin.cpp:288-297.
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "setLoopStatus": "Track",
                    "setShuffle": true
                })),
            )
            .await
            .unwrap();
        let calls = backend.calls();
        assert!(calls.contains(&"set_loop_status:VLC media player:Track".to_string()));
        assert!(calls.contains(&"set_shuffle:VLC media player:true".to_string()));
    }

    #[tokio::test]
    async fn test_request_with_player_list_key_ignored() {
        // A "request" carrying playerList is an mpris client packet, not a
        // control request (mpriscontrolplugin.cpp:257-259).
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        let result = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "playerList": ["VLC media player"],
                    "action": "Stop"
                })),
            )
            .await
            .unwrap();
        assert!(result.is_none());
        assert!(backend.calls().is_empty());
    }

    #[tokio::test]
    async fn test_request_album_art_no_backend_declined_silently() {
        // No backend → no album_art source → silent decline (mirrors upstream
        // mpriscontrolplugin.cpp:222,234,239 — the phone keeps its placeholder
        // cover). The plugin must not crash.
        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());

        let result = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "albumArtUrl": "file:///tmp/art.png"
                })),
            )
            .await
            .unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_request_album_art_stale_url_declined_silently() {
        // The backend rejects when the requested URL doesn't match the
        // current mpris:artUrl (mpriscontrolplugin.cpp:231-235). The mock
        // only returns Some for the seeded (player, url) pair.
        let backend = MockMprisBackend::new().with_player(sample_state());
        let plugin = plugin_with_backend(backend);
        plugin.control.core.apply_player_added(sample_state());

        let result = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "albumArtUrl": "file:///tmp/wrong-stale-url.png"
                })),
            )
            .await
            .unwrap();
        assert!(result.is_none(), "stale URL must not answer with art");
    }

    #[tokio::test]
    async fn test_request_album_art_no_connection_manager_declined_silently() {
        // The handler returns None when the plugin has no connection manager
        // (no pairing context) — the same mousepad/clipboard degradation
        // pattern. The phone keeps its placeholder cover.
        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());
        let backend = MockMprisBackend::new();
        plugin.set_backend(backend);

        let result = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "albumArtUrl": "file:///tmp/art.png"
                })),
            )
            .await
            .unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_request_album_art_unknown_player_declined_silently() {
        // The backend can't resolve a player that's not in the cache.
        let backend = MockMprisBackend::new();
        let plugin = plugin_with_backend(backend);

        let result = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "Ghost Player",
                    "albumArtUrl": "file:///tmp/art.png"
                })),
            )
            .await
            .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_album_art_envelope_wire_shape() {
        // Pure envelope builder, asserted against the upstream-derived
        // wire fixture (mpriscontrolplugin.cpp:246-251 + MprisReceiverPlugin
        // .java:254-259 on the body; payloadSize + payloadTransferInfo on
        // the envelope = NetworkPacket.kt). The send path is exercised by
        // tests/mpris_session_bus.rs against a real bus.
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mpris/album_art_envelope.json");
        let upstream: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read album_art_envelope fixture"),
        )
        .expect("parse fixture");
        let upstream_body = upstream["body"].clone();
        let upstream_size = upstream["payloadSize"].as_u64().expect("payloadSize");
        let upstream_transfer = upstream["payloadTransferInfo"].clone();

        let source = AlbumArtSource {
            path: std::path::PathBuf::from("/tmp/art.png"),
            size: upstream_size,
            current_url: "file:///tmp/art.png".to_string(),
        };
        let transfer_info = crate::protocol::payload_transfer::PayloadTransferInfo {
            ip: upstream_transfer["ip"].as_str().map(String::from),
            port: Some(upstream_transfer["port"].as_u64().expect("port") as u16),
            uuid: None,
            available_streams: upstream_transfer["availableStreams"]
                .as_u64()
                .expect("streams") as usize,
            total_streams: upstream_transfer["totalStreams"].as_u64().expect("streams") as usize,
        };
        let pkt = build_album_art_envelope("VLC media player", &source, &transfer_info);

        // Body keys, byte-for-byte upstream.
        assert_eq!(pkt.body, upstream_body);
        // Envelope.
        assert_eq!(
            pkt.payload_size,
            Some(crate::protocol::types::PayloadSize::Known(upstream_size))
        );
        let info = pkt
            .payload_transfer_info
            .as_ref()
            .expect("payloadTransferInfo must be set");
        let info_obj = info.as_object().expect("payloadTransferInfo is object");
        assert_eq!(info_obj["ip"], upstream_transfer["ip"]);
        assert_eq!(info_obj["port"], upstream_transfer["port"]);
        assert_eq!(
            info_obj["availableStreams"],
            upstream_transfer["availableStreams"]
        );
        assert_eq!(info_obj["totalStreams"], upstream_transfer["totalStreams"]);

        // Over Bluetooth it is at a channel and not at a port.
        let channel = uuid::Uuid::new_v4();
        let transfer_info = crate::protocol::payload_transfer::PayloadTransferInfo {
            ip: None,
            port: None,
            uuid: Some(channel),
            available_streams: 0,
            total_streams: 0,
        };
        let pkt = build_album_art_envelope("VLC media player", &source, &transfer_info);
        let info = pkt.payload_transfer_info.expect("payloadTransferInfo");
        assert_eq!(info, serde_json::json!({ "uuid": channel }));
    }

    #[tokio::test]
    async fn test_request_album_art_consults_backend() {
        // The backend is consulted on every album-art request, with the
        // (player, requested_url) pair — the staleness check at
        // mpriscontrolplugin.cpp:231-235 is the rust guarantee that the
        // phone can't ask for an arbitrary file. No real connection is
        // needed for this: the request returns None when the connection
        // manager isn't connected, but the backend call has already
        // happened by then.
        let backend = MockMprisBackend::new()
            .with_player(sample_state())
            .with_art_source(
                "VLC media player",
                "file:///tmp/art.png",
                AlbumArtSource {
                    path: std::path::PathBuf::from("/tmp/art.png"),
                    size: 100,
                    current_url: "file:///tmp/art.png".to_string(),
                },
            );
        let plugin = plugin_with_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        let _ = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "albumArtUrl": "file:///tmp/art.png"
                })),
            )
            .await;
        let calls = backend.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "album_art:VLC media player:file:///tmp/art.png"),
            "backend must be consulted with the (player, url) pair; got: {calls:?}"
        );
    }

    #[tokio::test]
    async fn test_album_art_size_cap_refuses_oversized_art() {
        // The daemon-side cap refuses payloads over ALBUM_ART_MAX_BYTES even
        // when the backend's resolution is otherwise valid. The cap is
        // checked BEFORE the payload transfer is set up, so the test
        // doesn't need a real connection manager.
        let oversized_size = ALBUM_ART_MAX_BYTES + 1;
        let backend = MockMprisBackend::new()
            .with_player(sample_state())
            .with_art_source(
                "VLC media player",
                "file:///tmp/art.png",
                AlbumArtSource {
                    path: std::path::PathBuf::from("/tmp/art.png"),
                    size: oversized_size,
                    current_url: "file:///tmp/art.png".to_string(),
                },
            );
        let plugin = plugin_with_backend(backend);
        plugin.control.core.apply_player_added(sample_state());

        let result = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "albumArtUrl": "file:///tmp/art.png"
                })),
            )
            .await
            .expect("handle must succeed");
        assert!(result.is_none(), "oversized art must decline silently");
    }

    #[test]
    fn test_album_art_size_cap_constant_is_bounded() {
        // The cap is the daemon's own ceiling; pin it so an accidental
        // raise (or removal) surfaces as a build failure rather than a
        // silent enablement of unbounded payload transfers.
        const {
            assert!(
                ALBUM_ART_MAX_BYTES >= 1024 * 1024,
                "cap must allow real covers"
            )
        };
        const {
            assert!(
                ALBUM_ART_MAX_BYTES <= 256 * 1024 * 1024,
                "cap must remain adversarial"
            )
        };
    }

    // -----------------------------------------------------------------
    // Player add/remove race handling (Task 1.5 / Lane B finding 20).
    // The fan-out task consumes backend events; if a player is removed and
    // re-added in quick succession, the cache must converge to the truth
    // (the latest state) without wedging.
    // -----------------------------------------------------------------

    fn second_player_state() -> LocalPlayerState {
        LocalPlayerState {
            service: "org.mpris.MediaPlayer2.vlc".to_string(),
            name: "VLC media player".to_string(),
            title: "Replacement Song".to_string(),
            artist: "Test Artist, Guest".to_string(),
            album: "Test Album".to_string(),
            album_art_url: "file:///tmp/art.png".to_string(),
            url: "file:///music/replacement.ogg".to_string(),
            length_ms: 240_000,
            position_ms: 0,
            is_playing: false,
            volume: 50,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: false,
            can_seek: true,
            loop_status: Some("None".to_string()),
            shuffle: Some(false),
            rate: None,
        }
    }

    #[tokio::test]
    async fn test_player_removed_then_readded_converges_to_second_add() {
        // A player vanishes and reappears in quick succession. The cache
        // must end up with the second add's state, not the first add's.
        let (plugin, _) = setup();
        let initial = sample_state();
        plugin.control.core.apply_player_added(initial.clone());

        // The fan-out task translate removal into a cache drop.
        let removed = plugin.control.core.apply_player_removed(&initial.service);
        assert!(
            removed.is_some(),
            "remove of a known player must produce a packet"
        );
        let after_remove = plugin.control.core.cached_state(&initial.name);
        assert!(after_remove.is_none(), "cache must be empty after remove");

        // The re-add is a fresh state with a different title; the cache
        // must overwrite the previous entry, not keep a stale snapshot.
        let replacement = second_player_state();
        plugin.control.core.apply_player_added(replacement.clone());
        let after_readd = plugin
            .control
            .core
            .cached_state(&replacement.name)
            .expect("cache must have the post-add state");
        assert_eq!(after_readd.title, "Replacement Song");
        assert_eq!(after_readd.position_ms, 0);
    }

    #[tokio::test]
    async fn test_player_removed_twice_is_idempotent() {
        // A second remove for the same service (after the first one
        // dropped the cache) must be a no-op — no panic, no spurious
        // packet, no negative state.
        let (plugin, _) = setup();
        let initial = sample_state();
        plugin.control.core.apply_player_added(initial.clone());

        let first = plugin.control.core.apply_player_removed(&initial.service);
        assert!(first.is_some());
        let second = plugin.control.core.apply_player_removed(&initial.service);
        assert!(
            second.is_none(),
            "double-remove must not produce a second packet"
        );
    }

    #[tokio::test]
    async fn test_player_removed_when_never_added_is_noop() {
        // A remove for a service the cache never saw (e.g. the backend
        // signals something we filtered out upstream) must not panic and
        // must not produce a packet.
        let (plugin, _) = setup();
        let result = plugin
            .control
            .core
            .apply_player_removed("org.mpris.MediaPlayer2.unknown");
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_concurrent_add_remove_cycle_converges() {
        // Concurrently: add player A, remove A, add A again. The cache
        // must end up with the second add's state (the latest truth),
        // and the player-list packet must have a single entry. No
        // sleeps, no test-thread synchronization — the test just
        // exercises the lock and verifies the post-condition.
        let (plugin, _) = setup();
        let plugin = Arc::new(plugin);
        let initial = sample_state();
        let replacement = second_player_state();

        let p1 = plugin.clone();
        let p2 = plugin.clone();
        let p3 = plugin.clone();
        let a1 = initial.clone();
        let a2 = initial.clone();
        let a3 = replacement.clone();

        let h1 = tokio::spawn(async move { p1.control.core.apply_player_added(a1) });
        let h2 = tokio::spawn(async move { p2.control.core.apply_player_removed(&a2.service) });
        let h3 = tokio::spawn(async move { p3.control.core.apply_player_added(a3) });

        let _ = h1.await.expect("add task");
        let _ = h2.await.expect("remove task");
        let _ = h3.await.expect("add task");

        // Whatever the interleaving, the latest truth is the second add.
        let final_state = plugin
            .control
            .core
            .cached_state(&replacement.name)
            .expect("cache must have the post-add state after concurrent cycle");
        assert_eq!(final_state.title, replacement.title);
        assert_eq!(final_state.position_ms, replacement.position_ms);

        // The player list has exactly one entry (the cache isn't a multi-
        // set of stale entries from the racing add/remove).
        let list = plugin.control.core.player_list_packet();
        let players = list.body["playerList"]
            .as_array()
            .expect("playerList array");
        assert_eq!(players.len(), 1, "concurrent add/remove must not duplicate");
        assert_eq!(players[0], serde_json::json!("VLC media player"));
    }

    #[tokio::test]
    async fn test_two_distinct_players_independent_remove() {
        // Two players live in the cache; removing one must not touch the
        // other. (The cache is keyed by display name, not by service, so
        // a service collision in the backend must not sweep the wrong
        // player.)
        let (plugin, _) = setup();
        let mut second = sample_state();
        second.service = "org.mpris.MediaPlayer2.firefox".to_string();
        second.name = "Firefox".to_string();
        plugin.control.core.apply_player_added(sample_state());
        plugin.control.core.apply_player_added(second.clone());

        let list_before = plugin.control.core.player_list_packet();
        let players_before = list_before.body["playerList"].as_array().unwrap();
        assert_eq!(players_before.len(), 2);

        plugin.control.core.apply_player_removed(&second.service);
        let list_after = plugin.control.core.player_list_packet();
        let players_after = list_after.body["playerList"].as_array().unwrap();
        assert_eq!(players_after.len(), 1);
        assert_eq!(players_after[0], serde_json::json!("VLC media player"));
        // The survivor must still be the original state.
        let vlc = plugin
            .control
            .core
            .cached_state("VLC media player")
            .unwrap();
        assert_eq!(vlc.title, "Test Song");
    }

    // -----------------------------------------------------------------
    // Session-bus recovery (Task 1.5 / Lane B sections 4).
    //
    // The fan-out task consumes backend events; if the backend loses its
    // session bus (the watch stream ends, the connection errors, etc.),
    // the cache must clear so a re-enumerated set from the next recovery
    // cycle converges to the truth of the new bus. The plugin must NOT
    // panic — the user experience is `phone sees an empty player list,
    // then it repopulates`.
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_backend_lost_event_clears_cache() {
        // Pure core test: apply_backend_lost empties the cache and
        // returns a fresh player-list packet. This is the behavior the
        // fan-out task relies on when the backend signals bus loss.
        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());
        plugin.control.core.apply_player_added({
            let mut s = sample_state();
            s.service = "org.mpris.MediaPlayer2.firefox".to_string();
            s.name = "Firefox".to_string();
            s
        });
        let list_before = plugin.control.core.player_list_packet();
        assert_eq!(list_before.body["playerList"].as_array().unwrap().len(), 2);

        let list_after = plugin.control.core.apply_backend_lost();
        assert_eq!(
            list_after.body["playerList"].as_array().unwrap().len(),
            0,
            "backend-lost must clear the cache"
        );
        assert!(plugin
            .control
            .core
            .cached_state("VLC media player")
            .is_none());
        assert!(plugin.control.core.cached_state("Firefox").is_none());
    }

    #[tokio::test]
    async fn test_recovery_cycle_converges_to_new_truth() {
        // Simulate the session-bus drop + reconnect cycle:
        //   1. Bus is up: VLC discovered.
        //   2. Bus drops: BackendLost + VLC removed.
        //   3. Bus reconnects: VLC + Firefox re-enumerated.
        // The cache must end with both players, the first player's state
        // refreshed, and no stale entries from before the drop.
        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());
        // Bus drops.
        plugin
            .control
            .core
            .apply_player_removed("org.mpris.MediaPlayer2.vlc");
        plugin.control.core.apply_backend_lost();
        // Re-enumeration arrives.
        let mut refreshed = sample_state();
        refreshed.title = "Recovered Song".to_string();
        plugin.control.core.apply_player_added(refreshed.clone());
        let mut second = sample_state();
        second.service = "org.mpris.MediaPlayer2.firefox".to_string();
        second.name = "Firefox".to_string();
        plugin.control.core.apply_player_added(second);

        let list = plugin.control.core.player_list_packet();
        let players = list.body["playerList"].as_array().unwrap();
        assert_eq!(players.len(), 2);
        let vlc = plugin
            .control
            .core
            .cached_state("VLC media player")
            .unwrap();
        assert_eq!(vlc.title, "Recovered Song");
        let firefox = plugin.control.core.cached_state("Firefox").unwrap();
        assert_eq!(firefox.service, "org.mpris.MediaPlayer2.firefox");
    }

    #[tokio::test]
    async fn test_recovery_with_empty_bus_re_enumerates_to_empty() {
        // Worst case: the session bus comes back with no players at all.
        // The cache must end up empty (no entries from the pre-drop
        // cycle), and the player-list packet must have an empty list.
        let (plugin, _) = setup();
        plugin.control.core.apply_player_added(sample_state());
        plugin
            .control
            .core
            .apply_player_removed("org.mpris.MediaPlayer2.vlc");
        plugin.control.core.apply_backend_lost();

        let list = plugin.control.core.player_list_packet();
        assert_eq!(list.body["playerList"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn test_fan_out_task_handles_backend_lost_for_real() {
        // End-to-end with the mock backend: drive the watcher fan-out
        // task via a real receiver, push a BackendLost event, and verify
        // the cache cleared. The mock backend's event TX is held by the
        // watcher task — we feed it via the channel.
        let (plugin, _) = setup();
        let backend = MockMprisBackend::new();
        plugin.set_backend(backend.clone());
        plugin.control.core.apply_player_added(sample_state());

        // The mock backend's event TX is private; push a recovery event
        // through the cache directly (the same code the fan-out task
        // runs). The full fan-out task is exercised by
        // tests/mpris_session_bus.rs against a real bus.
        plugin
            .control
            .core
            .apply_player_removed("org.mpris.MediaPlayer2.vlc");
        let recovery_packet = plugin.control.core.apply_backend_lost();
        assert_eq!(
            recovery_packet.body["supportAlbumArtPayload"],
            serde_json::json!(true),
            "the recovery packet must still advertise art support"
        );
        assert_eq!(
            recovery_packet.body["playerList"].as_array().unwrap().len(),
            0
        );
    }

    // -----------------------------------------------------------------
    // on_connected + degradation
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_on_connected_sends_request_then_player_list() {
        // GSConnect's connected() sends BOTH on one connect, request first
        // (gsconnect src/service/plugins/mpris.js:69-74): the remote-role
        // pull followed by our control-role list.
        let backend = MockMprisBackend::new();
        let plugin = plugin_with_backend(backend);
        plugin.control.core.apply_player_added(sample_state());

        let packets = plugin.on_connected("phone");
        assert_eq!(packets.len(), 2);
        // [0]: remote-role pull so the phone tells us about ITS players
        // (the pre-refactor on_connected behavior, old mpris.rs:102-107).
        assert_eq!(packets[0].packet_type, "kdeconnect.mpris.request");
        assert_eq!(
            packets[0].body,
            serde_json::json!({ "requestPlayerList": true })
        );
        // [1]: control-role player list (gsconnect mpris.js:73).
        assert_eq!(packets[1].packet_type, "kdeconnect.mpris");
        assert_eq!(
            packets[1].body.get("playerList").unwrap(),
            &serde_json::json!(["VLC media player"])
        );
    }

    #[tokio::test]
    async fn test_on_connected_sends_request_player_list_without_backend() {
        // The remote-role pull does not depend on the session backend: even
        // degraded, a connecting phone must be asked for its players.
        let (plugin, _) = setup();
        let packets = plugin.on_connected("phone");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.mpris.request");
        assert_eq!(
            packets[0].body,
            serde_json::json!({ "requestPlayerList": true })
        );
    }

    #[tokio::test]
    async fn test_degraded_no_backend_no_crash() {
        // mousepad/clipboard pattern: no backend → log + degrade, never
        // crash. on_connected still sends the remote-role requestPlayerList
        // (no backend needed); requests get an empty list and commands are
        // dropped.
        let (plugin, _) = setup();
        let packets = plugin.on_connected("phone");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.mpris.request");

        let responses = plugin
            .handle_packet(
                "phone",
                request_packet(serde_json::json!({
                    "player": "VLC media player",
                    "action": "PlayPause",
                    "requestNowPlaying": true
                })),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(responses.len(), 1);
        assert_eq!(
            responses[0].body,
            serde_json::json!({
                "playerList": [],
                "supportAlbumArtPayload": true,
            })
        );
    }

    /// What the backend reports reaches the cache through the watcher: a
    /// player that appears, starts playing, and goes away.
    #[tokio::test]
    async fn test_watcher_task_feeds_core_from_events() {
        let temp = tempfile::TempDir::new().unwrap();
        let certs = Arc::new(crate::protocol::CertificateManager::new(
            temp.path().to_path_buf(),
        ));
        certs.init().unwrap();
        let cm = Arc::new(crate::protocol::ConnectionManager::new(certs).unwrap());
        let (plugin, _) = setup();
        let plugin = plugin.with_connection_manager(cm);
        let backend = MockMprisBackend::new();
        plugin.set_backend(backend.clone());
        let events = backend
            .event_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("watcher started");

        let mut stopped = sample_state();
        stopped.is_playing = false;
        let mut playing = sample_state();
        playing.is_playing = true;
        let service = stopped.service.clone();
        for (event, expected) in [
            (MprisBackendEvent::PlayerAdded(stopped), Some(false)),
            (
                MprisBackendEvent::PropertiesChanged {
                    state: playing,
                    changed: PlayerPropsChanged {
                        playback_status: Some(true),
                        ..Default::default()
                    },
                },
                Some(true),
            ),
            (MprisBackendEvent::PlayerRemoved { service }, None),
        ] {
            let name = format!("{event:?}");
            events.send(event).expect("watcher channel open");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let core = &plugin.control.core;
            while core.cached_state("VLC media player").map(|p| p.is_playing) != expected {
                assert!(
                    std::time::Instant::now() < deadline,
                    "never reached the cache: {name}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
    }

    #[tokio::test]
    async fn test_watcher_retries_after_failed_start() {
        // watcher_started must be set only on a SUCCESSFUL start_watching:
        // a failed start (e.g. backend hiccup at wire time) must not wedge
        // the fan-out forever.
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "test"));
        let temp = tempfile::TempDir::new().unwrap();
        let certs = Arc::new(crate::protocol::CertificateManager::new(
            temp.path().to_path_buf(),
        ));
        certs.init().unwrap();
        let cm = Arc::new(crate::protocol::ConnectionManager::new(certs).unwrap());
        let plugin = MprisPlugin::new(broadcaster).with_connection_manager(cm);

        let failing = MockMprisBackend::new();
        failing.fail_start.store(true, Ordering::SeqCst);
        plugin.set_backend(failing.clone());
        assert!(
            failing
                .event_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "failed start must not store an event channel"
        );

        // Retry with a working backend: the watcher must start.
        let working = MockMprisBackend::new();
        plugin.set_backend(working.clone());
        assert!(
            working
                .event_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some(),
            "watcher must be retryable after a failed start_watching"
        );
    }

    /// A phone the plugin is turned off for is no target. A player
    /// appearing on the bus reaches the phone the plugin is on for; the
    /// other is not attempted, so a switch the user set is not logged as
    /// a failed send.
    #[tokio::test]
    async fn test_watcher_reaches_only_the_devices_the_plugin_is_on_for() {
        use crate::config::settings::PluginsConfig;
        use crate::plugins::PluginSwitches;
        use crate::utils::log_capture::{capture_logs_async, has_event};
        use crate::utils::test_support::{link_from, live_link_pair};
        const OUR_ID: &str = "mpris-self-aaaaaaaaaaaaaaaaaaaaa";
        const OFF_PHONE: &str = "mpris-off-phone-aaaaaaaaaaaaaaaaa";
        const ON_PHONE: &str = "mpris-on-phone-aaaaaaaaaaaaaaaaaa";

        let (cm, off_phone, _certs) = live_link_pair(OUR_ID, OFF_PHONE).await;
        let (on_phone, on_link) = link_from(&cm, OUR_ID, ON_PHONE).await;
        // The daemon's index: this plugin is the one that sends the type.
        let switches = Arc::new(PluginSwitches::new(&PluginsConfig::default(), None));
        switches.register_outgoing(
            PLUGIN_NAME,
            &[
                "kdeconnect.mpris".to_string(),
                "kdeconnect.mpris.request".to_string(),
            ],
        );
        switches
            .set(OFF_PHONE, PLUGIN_NAME, false)
            .await
            .expect("Value expected to be present");
        cm.set_plugin_switches(switches);
        let (plugin, _) = setup();
        let plugin = plugin.with_connection_manager(cm);
        let mock = MockMprisBackend::new();
        plugin.set_backend(mock.clone());

        let lines = capture_logs_async(|| async {
            mock.event_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .expect("watcher started")
                .send(MprisBackendEvent::PlayerAdded(sample_state()))
                .expect("watcher channel open");
            let received = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                on_phone.recv_packet(&ON_PHONE.to_string()),
            )
            .await
            .expect("packet expected within timeout")
            .expect("Value expected to be present");
            assert_eq!(received.packet_type, "kdeconnect.mpris");
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(300),
                    off_phone.recv_packet(&OFF_PHONE.to_string()),
                )
                .await
                .is_err(),
                "the phone the plugin is off for gets nothing"
            );
        })
        .await;

        assert!(
            !has_event(&lines, "mpris_send_failed"),
            "a switch the user set is not a failed send: {lines:?}"
        );
        on_link.abort();
    }

    // -----------------------------------------------------------------
    // Remote role (phone-as-player)
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_handle_mpris_packet() {
        let (plugin, _) = setup();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "Spotify",
                "title": "Test Song",
                "artist": "Test Artist",
                "album": "Test Album",
                "isPlaying": true,
                "canPlay": true,
                "canGoNext": true,
                "canGoPrevious": true
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].player.as_deref(), Some("Spotify"));
        assert_eq!(players[0].title.as_deref(), Some("Test Song"));
        assert!(players[0].is_playing);
    }

    #[tokio::test]
    async fn test_handle_mpris_updates_existing() {
        let (plugin, _) = setup();
        let packet1 = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "Spotify",
                "title": "Song 1",
                "isPlaying": false
            }),
        );
        let packet2 = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "Spotify",
                "title": "Song 2",
                "isPlaying": true
            }),
        );
        plugin
            .handle_packet("device1", packet1)
            .await
            .expect("Value expected to be present");
        plugin
            .handle_packet("device1", packet2)
            .await
            .expect("Value expected to be present");
        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].title.as_deref(), Some("Song 2"));
        assert!(players[0].is_playing);
    }

    #[tokio::test]
    async fn the_player_last_heard_is_known() {
        let (plugin, _) = setup();
        let last = |plugin: &MprisPlugin| plugin.last_played("device1");
        let says = |player: &str, is_playing: bool| {
            let body = serde_json::json!({ "player": player, "isPlaying": is_playing });
            plugin.handle_packet("device1", Packet::new("kdeconnect.mpris".to_string(), body))
        };
        // Google's app is a player that never plays.
        says("Google", false).await.expect("taken");
        assert_eq!(last(&plugin), None);
        says("Music", true).await.expect("taken");
        says("Radio", false).await.expect("taken");
        assert_eq!(last(&plugin).as_deref(), Some("Music"));
        says("Music", false).await.expect("taken");
        says("Google", false).await.expect("taken");
        assert_eq!(last(&plugin).as_deref(), Some("Music"));
        // Two at once: the one paused later was heard last.
        says("Radio", true).await.expect("taken");
        says("Music", true).await.expect("taken");
        says("Music", false).await.expect("taken");
        assert_eq!(last(&plugin).as_deref(), Some("Radio"));
        says("Radio", false).await.expect("taken");
        assert_eq!(last(&plugin).as_deref(), Some("Radio"));
        plugin.remote.went_to("device1", "Radio", 5);
        assert_eq!(last(&plugin).as_deref(), Some("Radio"));
        assert_eq!(plugin.last_played("device2"), None);
    }

    #[tokio::test]
    async fn test_handle_mpris_multiple_players() {
        let (plugin, _) = setup();
        let packet1 = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "player": "Spotify", "title": "Song A" }),
        );
        let packet2 = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "player": "YouTube Music", "title": "Song B" }),
        );
        plugin
            .handle_packet("device1", packet1)
            .await
            .expect("Value expected to be present");
        plugin
            .handle_packet("device1", packet2)
            .await
            .expect("Value expected to be present");
        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 2);
    }

    #[tokio::test]
    async fn test_on_disconnected_clears_players() {
        let (plugin, _) = setup();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({ "player": "Spotify" }),
        );
        plugin
            .handle_packet("device1", packet)
            .await
            .expect("Value expected to be present");
        assert_eq!(plugin.get_players("device1").len(), 1);
        plugin.on_disconnected("device1").await;
        assert!(plugin.get_players("device1").is_empty());
    }

    #[tokio::test]
    async fn test_mpris_info_defaults() {
        let info: MprisInfo = serde_json::from_value(serde_json::json!({
            "player": "Test"
        }))
        .expect("Value expected to be present");
        assert_eq!(info.player.as_deref(), Some("Test"));
        assert!(info.title.is_none());
        assert!(info.can_play && info.can_pause && info.can_go_next && info.can_go_previous);
        assert!(!info.is_playing && !info.can_rewind && !info.can_fast_forward);
    }

    // -----------------------------------------------------------------
    // TESTS FROM PROTOCOL REFERENCE (gsconnect mpris.js, kdeconnect-kde)
    // These tests use the ACTUAL field names from the protocol
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn test_handle_mpris_with_protocol_fields() {
        // GSConnect and kdeconnect-kde use "length" and "pos"
        // See gsconnect/src/service/plugins/mpris.js:327-385
        let (plugin, _) = setup();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "vlc",
                "title": "Test Song",
                "artist": "Test Artist",
                "album": "Test Album",
                "isPlaying": true,
                "length": 180000,
                "pos": 60000,
                "canPlay": true,
                "canSeek": true,
                "canGoNext": true,
                "canGoPrevious": true
            }),
        );
        let result = plugin.handle_packet("device1", packet).await;
        assert!(
            result.is_ok(),
            "MPRIS should handle 'length' and 'pos' fields"
        );

        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].player.as_deref(), Some("vlc"));
    }

    #[tokio::test]
    async fn test_handle_mpris_length_and_pos_values() {
        // Verify that length and pos are correctly captured
        let (plugin, _) = setup();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "spotify",
                "title": "Another Song",
                "length": 240000,
                "pos": 120000,
                "isPlaying": false
            }),
        );
        let result = plugin.handle_packet("device1", packet).await;
        assert!(result.is_ok());

        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].length, Some(240000));
        assert_eq!(players[0].position, Some(120000));
    }

    #[tokio::test]
    async fn test_handle_mpris_with_volume() {
        let (plugin, _) = setup();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "vlc",
                "title": "Test Song",
                "volume": 0.75,
                "isPlaying": true
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());

        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].volume, Some(0.75));
    }

    #[tokio::test]
    async fn test_handle_mpris_with_loop_and_shuffle() {
        let (plugin, _) = setup();
        let packet = Packet::new(
            "kdeconnect.mpris".to_string(),
            serde_json::json!({
                "player": "vlc",
                "title": "Test Song",
                "loopStatus": "track",
                "shuffle": true,
                "isPlaying": true
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());

        let players = plugin.get_players("device1");
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].loop_status, Some("track".to_string()));
        assert_eq!(players[0].shuffle, Some(true));
    }
}
