//! MPRIS remote role (phone is the player host).
//!
//! Single Responsibility: hold the players a peer phone reported, per
//! device, and ask for the details the wire needs. This state belongs to
//! the remote role only; the control role lives in `control.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Instant;

use tracing::{info, warn};

use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::types::Packet;
use crate::protocol::ConnectionManager;
use crate::utils::errors::Result;

use super::album_art::AlbumArt;
use super::{cap_player_fields, capped_str, kept_player_list};
use super::{MprisInfo, MAX_PLAYERS_PER_DEVICE, MAX_PLAYER_FIELD_BYTES};

/// A player as it was told of at that time.
pub(super) struct Known {
    info: MprisInfo,
    at: Instant,
    /// When it was last known to play.
    played: Option<Instant>,
}

impl Known {
    /// `before` is what was known of the same player.
    fn new(info: MprisInfo, before: Option<&Self>) -> Self {
        let at = Instant::now();
        let played = if info.is_playing {
            Some(at)
        } else {
            before.and_then(Self::last_played)
        };
        Self { info, at, played }
    }

    fn last_played(&self) -> Option<Instant> {
        if self.info.is_playing {
            return Some(Instant::now());
        }
        self.played
    }

    /// As it is now: what plays goes on (mprisremoteplayer.cpp:139-146).
    fn now(&self) -> MprisInfo {
        let mut info = self.info.clone();
        if let Some(position) = info.position.filter(|_| info.is_playing) {
            let elapsed = self.at.elapsed().as_secs_f64() * 1000.0;
            let gone_on = (elapsed * info.rate.unwrap_or(1.0)) as i64;
            let end = info.length.filter(|end| *end > 0).unwrap_or(i64::MAX);
            info.position = Some(position.saturating_add(gone_on).min(end.max(position)));
        }
        info
    }

    /// This with what `body` says. The first packet about a player says
    /// everything, the later ones may say only what is new
    /// (mprisremoteplayer.cpp:66-137).
    fn then(&self, body: &serde_json::Value, device_id: &str) -> Result<MprisInfo> {
        let mut all = serde_json::to_value(self.now())?;
        if let (Some(all), Some(new)) = (all.as_object_mut(), body.as_object()) {
            // Nothing is not said, and a rate that is none is what there was.
            let says = |(key, value): &(&String, &serde_json::Value)| match key.as_str() {
                "rate" => value.as_f64().is_some_and(|rate| rate > 0.0),
                _ => !value.is_null(),
            };
            let new = new.iter().filter(says);
            all.extend(new.map(|(key, value)| (key.clone(), value.clone())));
            all.remove("playerList");
        }
        crate::plugins::peer_value::display_body(device_id, &all)
    }
}

/// The remote role's state: the players a peer phone reported.
pub(super) struct RemoteMprisStore {
    /// Remote-role store: phone players per device.
    pub(super) players: Arc<StdRwLock<HashMap<String, Vec<Known>>>>,
    /// The pictures of what they play.
    pub(super) art: AlbumArt,
    pub(super) plugin_events: Arc<PluginEventBroadcaster>,
    /// Players already warned about for an oversized field, per device, so
    /// a phone that keeps sending one is reported once, not per update.
    /// At most MAX_PLAYERS_PER_DEVICE names per device; cleared on
    /// disconnect.
    pub(super) capped_warned: StdRwLock<HashMap<String, HashSet<String>>>,
}

impl RemoteMprisStore {
    pub(super) fn get_players(&self, device_id: &str) -> Vec<MprisInfo> {
        let players = self.players.read().unwrap_or_else(|e| e.into_inner());
        let players = players.get(device_id).into_iter().flatten();
        players.map(Known::now).collect()
    }

    pub(super) fn player(&self, device_id: &str, player: &str) -> Option<MprisInfo> {
        let mut players = self.get_players(device_id).into_iter();
        players.find(|known| known.player.as_deref() == Some(player))
    }

    /// The player of a device that plays, or was the last to.
    pub(super) fn last_played(&self, device_id: &str) -> Option<String> {
        let players = self.players.read().unwrap_or_else(|e| e.into_inner());
        let of_device = players.get(device_id).into_iter().flatten();
        let (_, last) = of_device
            .filter_map(|known| Some((known.last_played()?, known)))
            .max_by_key(|(at, _)| *at)?;
        last.info.player.clone()
    }

    pub(super) fn devices(&self) -> Vec<String> {
        let players = self.players.read().unwrap_or_else(|e| e.into_inner());
        players.keys().cloned().collect()
    }

    /// The player goes on from there.
    pub(super) fn went_to(&self, device_id: &str, player: &str, position: i64) {
        let info = {
            let mut players = self.players.write().unwrap_or_else(|e| e.into_inner());
            let mut of_device = players.get_mut(device_id).into_iter().flatten();
            let Some(known) = of_device.find(|k| k.info.player.as_deref() == Some(player)) else {
                return;
            };
            let info = MprisInfo {
                position: Some(position),
                ..known.info.clone()
            };
            *known = Known::new(info, Some(known));
            known.info.clone()
        };
        self.plugin_events.broadcast(PluginEvent::MprisUpdate {
            device_id: device_id.to_string(),
            info,
        });
    }

    // -----------------------------------------------------------------
    // Remote role: phone is the player host (pre-existing logic).
    // -----------------------------------------------------------------

    /// Warn that a player's fields were cut, once per player and device.
    fn warn_capped_once(&self, device_id: &str, player: &str, capped: &[&str]) {
        let mut warned = self
            .capped_warned
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let players = warned.entry(device_id.to_string()).or_default();
        // Once the set is full, a player it cannot remember is not warned
        // about at all: warning without remembering would warn on every
        // packet.
        if players.contains(player) || players.len() >= MAX_PLAYERS_PER_DEVICE {
            return;
        }
        players.insert(player.to_string());
        warn!(
            device_id = %device_id,
            player = ?player,
            fields = ?capped,
            max_bytes = MAX_PLAYER_FIELD_BYTES,
            event = "mpris_player_fields_capped",
            "Cut oversized player fields sent by the phone"
        );
    }

    /// A picture comes: whoever shows the player hears once it is here.
    fn take_album_art(
        &self,
        connections: &Arc<ConnectionManager>,
        device_id: &str,
        player: Option<String>,
        packet: Packet,
    ) {
        let (events, device) = (self.plugin_events.clone(), device_id.to_string());
        let players = self.players.clone();
        let fetched = move || {
            let players = players.read().unwrap_or_else(|e| e.into_inner());
            let mut of_device = players.get(&device).into_iter().flatten();
            if let Some(known) = of_device.find(|known| known.info.player == player) {
                events.broadcast(PluginEvent::MprisUpdate {
                    device_id: device.clone(),
                    info: known.now(),
                });
            }
        };
        self.art
            .arrives(connections.clone(), device_id, packet, fetched);
    }

    pub(super) async fn handle_remote_update(
        &self,
        connections: Option<&Arc<ConnectionManager>>,
        device_id: &str,
        packet: Packet,
    ) -> Result<Option<Vec<Packet>>> {
        // Display-only: the phone's player state is shown
        // (plugins::peer_value).
        let mut info: MprisInfo =
            crate::plugins::peer_value::display_body(device_id, &packet.body)?;
        info.rate = info.rate.filter(|rate| *rate > 0.0);
        let mut capped = cap_player_fields(&mut info);
        if info.transferring_album_art {
            if let Some(connections) = connections {
                self.take_album_art(connections, device_id, info.player, packet);
            }
            return Ok(None);
        }

        info!(
            device_id = %device_id,
            player = ?info.player,
            player_list_len = ?info.player_list.as_ref().map(Vec::len),
            title = ?info.title,
            artist = ?info.artist,
            playing = info.is_playing,
            event = "mpris_update",
            "Received MPRIS update"
        );

        let mut responses = Vec::new();

        if let Ok(mut players) = self.players.write() {
            // Handle player list update
            if let Some(list) = &info.player_list {
                let device_players = players.entry(device_id.to_string()).or_default();

                // Remove players not in the new list. Stored names are
                // capped, so each listed name is compared as it is kept.
                device_players.retain(|p| {
                    if let Some(name) = &p.info.player {
                        list.iter().any(|listed| capped_str(listed) == name)
                    } else {
                        false
                    }
                });

                // For any player name we don't have details for, request
                // details. H2 (OpenProject #172): a peer can send a
                // playerList with an unbounded number of names and every
                // unknown name became one reply packet — a 32 MiB packet of
                // ~11M names turned into ~9.75 GiB of replies. Each unknown
                // name is asked about once per packet, and only as many as the device
                // has room for: a detail reply for a player past
                // MAX_PLAYERS_PER_DEVICE would be refused by the per-player
                // cap below anyway.
                let budget = MAX_PLAYERS_PER_DEVICE.saturating_sub(device_players.len());
                let mut unknown: HashSet<&str> = HashSet::new();
                let mut asked = 0usize;
                let mut skipped = 0usize;
                for player_name in list {
                    // A player is known by its name as kept (capped); the
                    // request asks with the name the phone sent, so the
                    // phone can match it.
                    let kept_name = capped_str(player_name);
                    if device_players
                        .iter()
                        .any(|p| p.info.player.as_deref() == Some(kept_name))
                    {
                        continue;
                    }
                    // Past the budget nothing more is asked, so the set
                    // stops growing: a 32 MiB list must not become a
                    // millions-entry table under the players lock. Names
                    // counted here may repeat.
                    if asked >= budget {
                        if !unknown.contains(kept_name) {
                            skipped += 1;
                        }
                        continue;
                    }
                    // A name repeated in this packet is one player.
                    if !unknown.insert(kept_name) {
                        continue;
                    }
                    asked += 1;
                    responses.push(Packet::new(
                        "kdeconnect.mpris.request".to_string(),
                        serde_json::json!({
                            "player": player_name,
                            "requestNowPlaying": true,
                            "requestVolume": true,
                        }),
                    ));
                }
                if skipped > 0 {
                    warn!(
                        device_id = %device_id,
                        skipped,
                        cap = MAX_PLAYERS_PER_DEVICE,
                        event = "mpris_player_list_capped",
                        "Not requesting details for players past the per-device cap"
                    );
                }
            }

            // The list has been used to prune and ask; what is kept of it
            // (on the stored player, and in the event) is capped like the
            // players themselves.
            if let Some(list) = info.player_list.take() {
                info.player_list = Some(kept_player_list(&list, &mut capped));
            }

            // Handle individual player update
            if let Some(player_name) = info.player.clone() {
                let list = players.entry(device_id.to_string()).or_default();
                if let Some(known) = list
                    .iter_mut()
                    .find(|known| known.info.player.as_deref() == Some(player_name.as_str()))
                {
                    let list_sent = info.player_list.take();
                    info = known.then(&packet.body, device_id)?;
                    cap_player_fields(&mut info);
                    info.player_list = list_sent;
                    *known = Known::new(info.clone(), Some(known));
                } else if list.len() < MAX_PLAYERS_PER_DEVICE {
                    list.push(Known::new(info.clone(), None));
                } else {
                    // B5 (2026-09-02 audit): without a `playerList` there is
                    // no pruning, so unknown names past the cap are refused.
                    warn!(
                        device_id = %device_id,
                        player = ?player_name,
                        event = "mpris_player_cap",
                        "Refusing a new player past the per-device cap"
                    );
                    // Nobody shows it, so nobody needs its picture.
                    info.album_art_url = None;
                }
            }
        }

        if let (Some(player), Some(url)) = (&info.player, &info.album_art_url) {
            responses.extend(self.art.ask(device_id, player, url));
        }

        if !capped.is_empty() {
            self.warn_capped_once(device_id, info.player.as_deref().unwrap_or(""), &capped);
        }

        self.plugin_events.broadcast(PluginEvent::MprisUpdate {
            device_id: device_id.to_string(),
            info,
        });

        if responses.is_empty() {
            Ok(None)
        } else {
            Ok(Some(responses))
        }
    }

    /// Forget a device's players and the warnings it earned.
    pub(super) fn forget_device(&self, device_id: &str) {
        self.art.forget(device_id);
        let mut players = self.players.write().unwrap_or_else(|e| e.into_inner());
        players.remove(device_id);
        self.capped_warned
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id);
    }
}
