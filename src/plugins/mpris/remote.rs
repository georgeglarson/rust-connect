//! MPRIS remote role (phone is the player host) — pre-existing, unchanged.
//!
//! Single Responsibility: hold the players a peer phone reported, per
//! device, and ask for the details the wire needs. This state belongs to
//! the remote role only; the control role lives in `control.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::{info, warn};

use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::{cap_player_fields, capped_str, kept_player_list};
use super::{MprisInfo, MAX_PLAYERS_PER_DEVICE, MAX_PLAYER_FIELD_BYTES};

/// The remote role's state: the players a peer phone reported.
pub(super) struct RemoteMprisStore {
    /// Remote-role store: phone players per device (pre-existing).
    pub(super) players: Arc<StdRwLock<HashMap<String, Vec<MprisInfo>>>>,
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
        players.get(device_id).cloned().unwrap_or_default()
    }

    pub(super) fn all_players(&self) -> HashMap<String, Vec<MprisInfo>> {
        self.players
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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

    pub(super) async fn handle_remote_update(
        &self,
        device_id: &str,
        packet: Packet,
    ) -> Result<Option<Vec<Packet>>> {
        // Display-only: the phone's player state is shown
        // (plugins::peer_value).
        let mut info: MprisInfo =
            crate::plugins::peer_value::display_body(device_id, &packet.body)?;
        let mut capped = cap_player_fields(&mut info);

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
                    if let Some(name) = &p.player {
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
                        .any(|p| p.player.as_deref() == Some(kept_name))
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
            if let Some(player_name) = &info.player {
                let list = players.entry(device_id.to_string()).or_default();
                if let Some(pos) = list
                    .iter()
                    .position(|p| p.player.as_deref() == Some(player_name.as_str()))
                {
                    list[pos] = info.clone();
                } else if list.len() < MAX_PLAYERS_PER_DEVICE {
                    list.push(info.clone());
                } else {
                    // B5 (2026-09-02 audit): without a `playerList` there is
                    // no pruning, so unknown names past the cap are refused.
                    warn!(
                        device_id = %device_id,
                        player = %player_name,
                        event = "mpris_player_cap",
                        "Refusing a new player past the per-device cap"
                    );
                }
            }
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
        if let Ok(mut players) = self.players.write() {
            players.remove(device_id);
        }
        self.capped_warned
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id);
    }
}
