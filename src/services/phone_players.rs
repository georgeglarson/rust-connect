//! What plays on the devices, as players of this desktop
//!
//! Single Responsibility: have each player of a device on the session bus,
//! so that media keys, the panel and the lock screen control it as they do
//! a program here (mprisremoteplayermediaplayer2player.cpp).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::broadcast::error::RecvError;
use tracing::warn;
use zbus::object_server::SignalEmitter;
use zbus::wire::{ObjectPath, Variant};

use crate::app::AppState;
use crate::plugins::events::PluginEvent;
use crate::plugins::mpris::{MprisInfo, PlayerCommand, PLUGIN_NAME};

const PATH: &str = "/org/mpris/MediaPlayer2";

/// KDE Connect's name for them, which tells players here from players there
/// (mprisremoteplayer.cpp:42).
const NAME: &str = "org.mpris.MediaPlayer2.kdeconnect.mpris_";

/// A device says where it is when it feels like it: less than this off is
/// where it was expected.
const JUMP_MS: i64 = 1500;

/// Device and player.
type Which = (String, String);

/// Until shutdown: have the players there are.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    let connect = || zbus::connection::Builder::session();
    tokio::spawn(async move { follow(&state, connect).await });
}

async fn follow<C>(state: &Arc<AppState>, connect: C)
where
    C: Fn() -> zbus::connection::Builder<'static>,
{
    let mut events = state.plugin_events.subscribe();
    let mut devices = state.broadcaster.subscribe();
    let mut shown: HashMap<Which, zbus::Connection> = HashMap::new();
    loop {
        tokio::select! {
            () = state.shutdown.cancelled() => return,
            event = events.recv() => match event {
                Ok(PluginEvent::MprisUpdate { .. }) | Err(RecvError::Lagged(_)) => {}
                Ok(_) => continue,
                Err(RecvError::Closed) => return,
            },
            // It came, went, was renamed or is to be left out.
            event = devices.recv() => if matches!(event, Err(RecvError::Closed)) {
                return;
            },
        }
        let there = players(state).await;
        let gone =
            |which: &Which, bus: &zbus::Connection| bus.is_closed() || !there.contains_key(which);
        let over: Vec<_> = shown.extract_if(|which, bus| gone(which, bus)).collect();
        for (_, bus) in over {
            let _ = bus.close().await;
        }
        for (which, now) in there {
            let done = match shown.get(&which) {
                Some(bus) => update(bus, now).await,
                None => match show(state, &which, now, &connect).await {
                    Ok(bus) => {
                        shown.insert(which, bus);
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
            };
            if let Err(error) = done {
                warn!(error = %error, event = "phone_player_not_shown", "Could not show a device's player on the desktop");
            }
        }
    }
}

/// Every player that is to be shown, as it is now.
async fn players(state: &AppState) -> HashMap<Which, Now> {
    let mpris = &state.plugins.mpris;
    let mut players = HashMap::new();
    for device_id in mpris.devices() {
        if !state.device_settings.get(&device_id).show_players
            || !state.plugin_switches.is_enabled(PLUGIN_NAME, &device_id)
            || !state.connection_manager.is_connected(&device_id).await
            || !state.pairing_handler.is_paired(&device_id).await
        {
            continue;
        }
        let Ok(device) = state.registry.get(&device_id).await else {
            continue;
        };
        for info in mpris.get_players(&device_id) {
            let Some(player) = info.player.clone() else {
                continue;
            };
            let art = mpris.art_of(&device_id, &info);
            let now = Now {
                identity: format!("{player} - {}", device.name),
                art: art.map(|file| file_url(&file)),
                info,
                track: 0,
                at: Instant::now(),
            };
            players.insert((device_id.clone(), player), now);
        }
    }
    players
}

fn file_url(file: &std::path::Path) -> String {
    let parts = file.to_string_lossy();
    let parts = parts.split('/').map(crate::cli::client::percent_encode);
    format!("file://{}", parts.collect::<Vec<_>>().join("/"))
}

async fn show<C>(
    state: &Arc<AppState>,
    (device_id, player): &Which,
    now: Now,
    connect: &C,
) -> zbus::Result<zbus::Connection>
where
    C: Fn() -> zbus::connection::Builder<'static>,
{
    let name = format!("{NAME}{}", uuid::Uuid::new_v4().simple());
    let root = Root(now.identity.clone());
    let player = Player {
        state: state.clone(),
        device_id: device_id.clone(),
        player: player.clone(),
        now,
    };
    connect()
        .serve_at(PATH, root)
        .serve_at(PATH, player)
        .name(name)
        .build()
        .await
}

/// Have the player say what changed.
async fn update(bus: &zbus::Connection, mut now: Now) -> zbus::Result<()> {
    let server = bus.object_server();
    let root = server.interface::<_, Root>(PATH).await?;
    if root.get().await.0 != now.identity {
        root.get_mut().await.0.clone_from(&now.identity);
        root.get()
            .await
            .identity_changed(root.signal_emitter())
            .await?;
    }
    let player = server.interface::<_, Player>(PATH).await?;
    let to = player.signal_emitter();
    let before = {
        let known = &mut player.get_mut().await.now;
        now.track = known.track + u64::from(!known.is_same_track(&now));
        std::mem::replace(known, now)
    };
    let player = player.get().await;
    let (was, is) = (&before.info, &player.now.info);
    if before.metadata() != player.now.metadata() {
        player.metadata_changed(to).await?;
    }
    if was.is_playing != is.is_playing {
        player.playback_status_changed(to).await?;
    }
    if was.rate != is.rate {
        player.rate_changed(to).await?;
    }
    if was.volume != is.volume {
        player.volume_changed(to).await?;
    }
    if was.loop_status != is.loop_status {
        player.loop_status_changed(to).await?;
    }
    if was.shuffle != is.shuffle {
        player.shuffle_changed(to).await?;
    }
    if was.can_go_next != is.can_go_next {
        player.can_go_next_changed(to).await?;
    }
    if was.can_go_previous != is.can_go_previous {
        player.can_go_previous_changed(to).await?;
    }
    if was.can_play != is.can_play {
        player.can_play_changed(to).await?;
    }
    if was.can_pause != is.can_pause {
        player.can_pause_changed(to).await?;
    }
    if was.can_seek != is.can_seek {
        player.can_seek_changed(to).await?;
    }
    let position = is.position.unwrap_or(0);
    if before.position().abs_diff(position) > JUMP_MS.unsigned_abs() || was.title != is.title {
        Player::seeked(to, position.saturating_mul(1000)).await?;
    }
    Ok(())
}

/// A player as it was at that time.
struct Now {
    info: MprisInfo,
    /// Counts what has played.
    track: u64,
    identity: String,
    /// Where the picture of what plays is.
    art: Option<String>,
    at: Instant,
}

impl Now {
    fn is_same_track(&self, other: &Self) -> bool {
        let names = |now: &Self| {
            let info = &now.info;
            [&info.title, &info.artist, &info.album].map(Clone::clone)
        };
        names(self) == names(other)
    }

    fn track_id(&self) -> ObjectPath<'static> {
        let id = format!("/org/rust_connect/track/{}", self.track);
        ObjectPath::from_string_unchecked(id)
    }

    /// Where it is by now, as far as was known then.
    fn position(&self) -> i64 {
        let position = self.info.position.unwrap_or(0);
        if !self.info.is_playing {
            return position;
        }
        let gone_on = self.at.elapsed().as_secs_f64() * 1000.0 * self.info.rate.unwrap_or(1.0);
        position.saturating_add(gone_on as i64)
    }

    fn metadata(&self) -> HashMap<&'static str, Variant<'static>> {
        let mut metadata = HashMap::from([("mpris:trackid", Variant::from(self.track_id()))]);
        let info = &self.info;
        if let Some(length) = info.length.filter(|length| *length > 0) {
            metadata.insert("mpris:length", length.saturating_mul(1000).into());
        }
        let said = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        if let Some(title) = said(&info.title) {
            metadata.insert("xesam:title", title.into());
        }
        if let Some(artist) = said(&info.artist) {
            metadata.insert("xesam:artist", vec![artist].into());
        }
        if let Some(album) = said(&info.album) {
            metadata.insert("xesam:album", album.into());
        }
        if let Some(art) = said(&self.art) {
            metadata.insert("mpris:artUrl", art.into());
        }
        metadata
    }
}

/// The program the player is of.
struct Root(String);

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}
    fn quit(&self) {}
    #[zbus(property)]
    fn identity(&self) -> &str {
        &self.0
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    state: Arc<AppState>,
    device_id: String,
    player: String,
    now: Now,
}

impl Player {
    async fn ask(&self, command: PlayerCommand) -> zbus::fdo::Result<()> {
        let mpris = &self.state.plugins.mpris;
        let asked = mpris.command(&self.device_id, &self.player, &command).await;
        asked.map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn act(&self, action: &str) -> zbus::fdo::Result<()> {
        self.ask(PlayerCommand::action(action)).await
    }
}

/// A device that does not say how it is cannot change it (Android's has
/// neither), and would not say so.
fn told_of<T>(what: &Option<T>) -> zbus::fdo::Result<()> {
    let cannot = || zbus::fdo::Error::NotSupported("The device's player cannot do that".into());
    what.as_ref().map(|_| ()).ok_or_else(cannot)
}

/// Positions and lengths are in microseconds here, and in milliseconds on
/// the way to the device.
#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    async fn play(&self) -> zbus::fdo::Result<()> {
        self.act("Play").await
    }
    async fn pause(&self) -> zbus::fdo::Result<()> {
        self.act("Pause").await
    }
    async fn play_pause(&self) -> zbus::fdo::Result<()> {
        self.act("PlayPause").await
    }
    async fn stop(&self) -> zbus::fdo::Result<()> {
        self.act("Stop").await
    }
    async fn next(&self) -> zbus::fdo::Result<()> {
        self.act("Next").await
    }
    async fn previous(&self) -> zbus::fdo::Result<()> {
        self.act("Previous").await
    }
    async fn seek(&self, offset: i64) -> zbus::fdo::Result<()> {
        self.ask(PlayerCommand {
            seek_ms: Some(offset / 1000),
            ..PlayerCommand::default()
        })
        .await
    }
    /// For `track` only: by now another one may play.
    async fn set_position(&self, track: ObjectPath<'_>, position: i64) -> zbus::fdo::Result<()> {
        if track != self.now.track_id() {
            return Ok(());
        }
        self.ask(PlayerCommand {
            position_ms: Some(position / 1000),
            ..PlayerCommand::default()
        })
        .await
    }
    fn open_uri(&self, _uri: &str) {}

    #[zbus(signal)]
    async fn seeked(to: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        if self.now.info.is_playing {
            "Playing"
        } else {
            "Paused"
        }
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<&'static str, Variant<'static>> {
        self.now.metadata()
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        let mpris = &self.state.plugins.mpris;
        let now = mpris.player(&self.device_id, &self.player);
        let position = now.and_then(|now| now.position).unwrap_or(0);
        position.saturating_mul(1000)
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.now.info.rate.unwrap_or(1.0)
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        self.rate().min(1.0)
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        self.rate().max(1.0)
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        (self.now.info.volume.unwrap_or(100.0) / 100.0).max(0.0)
    }
    #[zbus(property)]
    async fn set_volume(&self, volume: f64) -> zbus::fdo::Result<()> {
        self.ask(PlayerCommand {
            volume: Some((volume * 100.0).round().clamp(0.0, 100.0) as i64),
            ..PlayerCommand::default()
        })
        .await
    }
    #[zbus(property)]
    fn loop_status(&self) -> String {
        let status = self.now.info.loop_status.clone();
        let known = |status: &String| matches!(status.as_str(), "Track" | "Playlist");
        status.filter(known).unwrap_or_else(|| "None".to_string())
    }
    #[zbus(property)]
    async fn set_loop_status(&self, status: String) -> zbus::fdo::Result<()> {
        told_of(&self.now.info.loop_status)?;
        self.ask(PlayerCommand {
            loop_status: Some(status),
            ..PlayerCommand::default()
        })
        .await
    }
    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.now.info.shuffle.unwrap_or(false)
    }
    #[zbus(property)]
    async fn set_shuffle(&self, shuffle: bool) -> zbus::fdo::Result<()> {
        told_of(&self.now.info.shuffle)?;
        self.ask(PlayerCommand {
            shuffle: Some(shuffle),
            ..PlayerCommand::default()
        })
        .await
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.now.info.can_go_next
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.now.info.can_go_previous
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.now.info.can_play
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.now.info.can_pause
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.now.info.can_seek.unwrap_or(false)
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::time::Duration;

    use futures::StreamExt;
    use zbus::fdo::DBusProxy;

    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::types::{Device, DeviceEvent, DeviceType};
    use crate::plugins::desktop_popup::fake::Desktop;
    use crate::plugins::plugin::Plugin;
    use crate::plugins::DeviceSettingsChange;
    use crate::protocol::types::Packet;
    use crate::services::device_settings::change_device_settings;

    async fn says(state: &AppState, body: serde_json::Value) {
        let packet = Packet::new("kdeconnect.mpris".to_string(), body);
        let mpris = &state.plugins.mpris;
        mpris.handle_packet(PEER_ID, packet).await.unwrap();
    }

    /// The players on the desktop, once there are so many.
    async fn names(bus: &zbus::Connection, count: usize) -> Vec<String> {
        let dbus = DBusProxy::new(bus).await.unwrap();
        for _ in 0..3000 {
            let names = dbus.list_names().await.unwrap();
            let names = names.iter().map(ToString::to_string);
            let names: Vec<_> = names.filter(|name| name.starts_with(NAME)).collect();
            if names.len() == count {
                return names;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {count} players");
    }

    async fn proxy(bus: &zbus::Connection, name: &str, of: &str) -> zbus::Proxy<'static> {
        let of = format!("org.mpris.MediaPlayer2{of}");
        let proxy = zbus::proxy::Builder::new(bus)
            .destination(name.to_string())
            .path(PATH)
            .interface(of)
            .cache_properties(zbus::proxy::CacheProperties::No);
        proxy.build().await.unwrap()
    }

    #[tokio::test]
    async fn what_plays_on_a_device_is_a_player_here() {
        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let device = Device::new(
            PEER_ID.to_string(),
            "Phone".to_string(),
            DeviceType::Phone,
            8,
        );
        state.registry.add(device).await.unwrap();
        let desktop = Desktop::start().await;
        let address = desktop.address().to_string();
        let following = tokio::spawn({
            let state = state.clone();
            let connect = move || zbus::connection::Builder::address(address.as_str());
            async move { follow(&state, connect).await }
        });
        while state.plugin_events.subscriber_count() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        says(&state, serde_json::json!({
            "player": "Music", "title": "Song", "artist": "Somebody", "length": 60_000,
            "pos": 10_000, "isPlaying": false, "volume": 40, "canSeek": true, "canGoNext": false,
        })).await;

        let bus = desktop.connect().await;
        let name = names(&bus, 1).await.remove(0);
        let root = proxy(&bus, &name, "").await;
        let identity: String = root.get_property("Identity").await.unwrap();
        assert_eq!(identity, "Music - Phone");
        let player = proxy(&bus, &name, ".Player").await;
        let status: String = player.get_property("PlaybackStatus").await.unwrap();
        let position: i64 = player.get_property("Position").await.unwrap();
        let volume: f64 = player.get_property("Volume").await.unwrap();
        assert_eq!(
            (status.as_str(), position, volume),
            ("Paused", 10_000_000, 0.4)
        );
        for (what, expected) in [
            ("CanGoNext", false),
            ("CanGoPrevious", true),
            ("CanSeek", true),
        ] {
            assert_eq!(
                player.get_property::<bool>(what).await.unwrap(),
                expected,
                "{what}"
            );
        }
        let metadata: HashMap<String, zbus::wire::OwnedVariant> =
            player.get_property("Metadata").await.unwrap();
        let length = i64::try_from(metadata["mpris:length"].try_clone().unwrap()).unwrap();
        assert_eq!(length, 60_000_000);

        // What is done here is asked of the device.
        let asked = || async {
            let us = OUR_ID.to_string();
            let asked = tokio::time::timeout(Duration::from_secs(30), peer.recv_packet(&us));
            let packet = asked.await.unwrap().unwrap();
            assert_eq!(packet.packet_type, "kdeconnect.mpris.request");
            let mut body = packet.body;
            assert_eq!(body["player"], "Music");
            body.as_object_mut().unwrap().remove("player");
            body
        };
        for (method, action) in [
            ("Play", "Play"),
            ("Pause", "Pause"),
            ("PlayPause", "PlayPause"),
            ("Stop", "Stop"),
            ("Next", "Next"),
            ("Previous", "Previous"),
        ] {
            player.call_method(method, &()).await.unwrap();
            assert_eq!(asked().await, serde_json::json!({ "action": action }));
        }
        player.call_method("Seek", &5_000_000i64).await.unwrap();
        assert_eq!(asked().await, serde_json::json!({ "SetPosition": 15_000 }));
        let track = || async {
            let metadata: HashMap<String, zbus::wire::OwnedVariant> =
                player.get_property("Metadata").await.unwrap();
            let track = metadata["mpris:trackid"].try_clone().unwrap();
            zbus::wire::OwnedObjectPath::try_from(track).unwrap()
        };
        let first = track().await;
        let other = zbus::wire::OwnedObjectPath::try_from("/track").unwrap();
        for track in [&other, &first] {
            player
                .call_method("SetPosition", &(track, 20_000_000i64))
                .await
                .unwrap();
        }
        assert_eq!(asked().await, serde_json::json!({ "SetPosition": 20_000 }));
        player.set_property("Volume", 0.55).await.unwrap();
        assert_eq!(asked().await, serde_json::json!({ "setVolume": 55 }));
        assert!(player.set_property("LoopStatus", "Track").await.is_err());
        assert!(player.set_property("Shuffle", true).await.is_err());
        says(
            &state,
            serde_json::json!({ "player": "Music", "loopStatus": "None", "shuffle": false }),
        )
        .await;
        while player.set_property("LoopStatus", "Track").await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            asked().await,
            serde_json::json!({ "setLoopStatus": "Track" })
        );
        player.set_property("Shuffle", true).await.unwrap();
        // What no player of this desktop could be.
        says(
            &state,
            serde_json::json!({ "player": "Music", "loopStatus": "Forever", "volume": -5 }),
        )
        .await;
        while player.get_property::<f64>("Volume").await.unwrap() != 0.0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let status: String = player.get_property("LoopStatus").await.unwrap();
        assert_eq!(status, "None");
        assert_eq!(asked().await, serde_json::json!({ "setShuffle": true }));

        // What changes there is told here.
        let dbus = zbus::fdo::PropertiesProxy::builder(&bus)
            .destination(name.clone())
            .path(PATH)
            .build()
            .await
            .unwrap();
        let mut changes = dbus.receive_properties_changed().await.unwrap();
        let mut jumps = player.receive_signal("Seeked").await.unwrap();
        says(
            &state,
            serde_json::json!({ "player": "Music", "isPlaying": true, "pos": 20_000 }),
        )
        .await;
        let change = tokio::time::timeout(Duration::from_secs(30), changes.next());
        let change = change.await.unwrap().unwrap();
        let change = change.args().unwrap();
        let changed: Vec<_> = change.changed_properties().keys().collect();
        assert_eq!(changed, [&"PlaybackStatus"]);
        says(
            &state,
            serde_json::json!({ "player": "Music", "pos": 50_000 }),
        )
        .await;
        let jump = tokio::time::timeout(Duration::from_secs(30), jumps.next());
        let to: i64 = jump.await.unwrap().unwrap().body().deserialize().unwrap();
        assert!((50_000_000..60_000_000).contains(&to), "{to}");

        // The next song is another track.
        assert_eq!(track().await, first);
        says(
            &state,
            serde_json::json!({ "player": "Music", "title": "Next" }),
        )
        .await;
        while track().await == first {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Renamed, turned off and on again, and gone.
        let renamed = |device: &mut Device| {
            device.name = "Mine".to_string();
            Ok(())
        };
        let device_id = PEER_ID.to_string();
        state.registry.modify(&device_id, renamed).await.unwrap();
        says(
            &state,
            serde_json::json!({ "player": "Music", "volume": 1 }),
        )
        .await;
        let mut identity = String::new();
        while identity != "Music - Mine" {
            identity = root.get_property("Identity").await.unwrap();
        }
        for show in [false, true] {
            let change = DeviceSettingsChange {
                show_players: Some(show),
                ..DeviceSettingsChange::default()
            };
            change_device_settings(&state, &device_id, change)
                .await
                .unwrap();
            names(&bus, usize::from(show)).await;
        }
        says(&state, serde_json::json!({ "player": "Radio" })).await;
        names(&bus, 2).await;
        says(&state, serde_json::json!({ "playerList": ["Radio"] })).await;
        names(&bus, 1).await;
        state.pairing_handler.paired_handle().write().await.clear();
        state
            .broadcaster
            .broadcast(DeviceEvent::Unpaired { device_id });
        names(&bus, 0).await;
        following.abort();
        server.abort();
    }

    #[test]
    fn a_file_is_named_as_a_url_is() {
        let file = std::path::Path::new("/home/a b/50%.png");
        assert_eq!(file_url(file), "file:///home/a%20b/50%25.png");
    }
}
