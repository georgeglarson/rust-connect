//! What plays on a device
//!
//! Single Responsibility: kdeconnect-kde's `mprisremote` plugin.

use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use axum::extract::Path;
use zbus::fdo;

use super::object::{differing, number, Asked, Member, Object, Properties, Said, Value};
use super::{done, texts, Of};
use crate::api::extractors::ApiJson;
use crate::api::handlers;
use crate::plugins::mpris::{MprisInfo, PlayerCommand};
use crate::protocol::types::Packet;
use crate::utils::file_url;
use Member::{Method, Property, Setting, Signal};

/// It says `propertiesChanged` with [`super::plugin_news`].
pub(super) struct Players {
    of: Of,
    /// The player the properties are about.
    chosen: Mutex<String>,
}

impl Players {
    pub(super) const CHANGED: &'static str = "propertiesChanged";

    pub(super) fn new(of: Of) -> Self {
        let chosen = Mutex::default();
        Self { of, chosen }
    }

    /// The names of all, and what the chosen one is at. One that is gone is
    /// followed by the first (mprisremoteplugin.cpp:74-78).
    fn now(&self) -> (Vec<String>, String, Option<MprisInfo>) {
        let mut players = self.of.state.plugins.mpris.get_players(&self.of.id);
        players.retain(|player| player.player.is_some());
        players.sort_by(|a, b| a.player.cmp(&b.player));
        let names: Vec<String> = players.iter().filter_map(|p| p.player.clone()).collect();
        let mut chosen = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
        if !names.contains(&chosen) {
            *chosen = names.first().cloned().unwrap_or_default();
        }
        let at = names.iter().position(|name| *name == *chosen);
        (names, chosen.clone(), at.map(|at| players.swap_remove(at)))
    }

    async fn command(&self, command: PlayerCommand) -> fdo::Result<Option<Value>> {
        let (state, Path(device)) = self.of.at();
        let (_, player, _) = self.now();
        if player.is_empty() {
            return Err(fdo::Error::Failed("Nothing plays there".into()));
        }
        let at = Path((device, player));
        done(handlers::mpris_action(state, at, ApiJson(command)).await)
    }
}

fn int(number: Option<i64>) -> Value {
    Value::from(i32::try_from(number.unwrap_or(0)).unwrap_or(i32::MAX))
}

#[async_trait]
impl Object for Players {
    const NAME: &'static str = "org.kde.kdeconnect.device.mprisremote";
    const MEMBERS: &'static [Member] = &[
        Setting("volume", "i"),
        Property("length", "i"),
        Property("isPlaying", "b"),
        Setting("position", "i"),
        Property("rate", "d"),
        Property("playerList", "as"),
        Setting("player", "s"),
        Property("title", "s"),
        Property("artist", "s"),
        Property("album", "s"),
        Property("canSeek", "b"),
        Property("canFastForward", "b"),
        Property("canRewind", "b"),
        Property("localAlbumArtUrl", "s"),
        Method("seek", "i", ""),
        Method("requestPlayerList", "", ""),
        Method("sendAction", "s", ""),
        Signal(Self::CHANGED, ""),
        Signal("rateChanged", "d"),
    ];

    async fn properties(&self) -> Properties {
        let (names, chosen, now) = self.now();
        let art = self.of.state.plugins.mpris.album_art(&self.of.id, &chosen);
        let is = |what: fn(&MprisInfo) -> bool| Value::from(now.as_ref().is_some_and(what));
        let text = |what: fn(&MprisInfo) -> &Option<String>| {
            let text = now.as_ref().and_then(|now| what(now).clone());
            Value::from(text.unwrap_or_default())
        };
        let at = |what: fn(&MprisInfo) -> Option<i64>| int(now.as_ref().and_then(what));
        // What it is taken for until it says so (mprisremoteplayer.cpp:33).
        let volume = now.as_ref().map(|now| now.volume.unwrap_or(50.0) as i64);
        let rate = now.as_ref().and_then(|now| now.rate);
        vec![
            ("volume", int(volume)),
            ("length", at(|now| now.length)),
            ("isPlaying", is(|now| now.is_playing)),
            ("position", at(|now| now.position)),
            ("rate", Value::from(rate.unwrap_or(1.0))),
            ("playerList", texts(names)),
            ("player", Value::from(chosen)),
            ("title", text(|now| &now.title)),
            ("artist", text(|now| &now.artist)),
            ("album", text(|now| &now.album)),
            ("canSeek", is(|now| now.can_seek == Some(true))),
            ("canFastForward", is(|now| now.can_fast_forward)),
            ("canRewind", is(|now| now.can_rewind)),
            (
                "localAlbumArtUrl",
                Value::from(art.map(|art| file_url::of(&art)).unwrap_or_default()),
            ),
        ]
    }

    async fn set(&self, property: &str, value: Value) -> fdo::Result<()> {
        if property == "player" {
            let player = String::try_from(value)?;
            let packet = Packet::new(
                "kdeconnect.mpris.request".to_string(),
                serde_json::json!({ "player": player, "requestNowPlaying": true, "requestVolume": true }),
            );
            {
                let mut chosen = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
                if std::mem::replace(&mut *chosen, player) == *chosen {
                    return Ok(());
                }
            }
            self.of
                .shared
                .say(&self.of.id, Self::NAME, (Self::CHANGED, Vec::new()));
            return self.of.sends("mpris", &packet).await.map(drop);
        }
        let to = number(&value);
        let command = match property {
            "volume" => PlayerCommand {
                volume: to,
                ..PlayerCommand::default()
            },
            _ => PlayerCommand {
                position_ms: to,
                ..PlayerCommand::default()
            },
        };
        self.command(command).await.map(drop)
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        match method {
            "requestPlayerList" => {
                let (state, device) = self.of.at();
                done(handlers::request_mpris(state, device).await)
            }
            "seek" => {
                // In microseconds, as the device gets it.
                let seek_ms = asked.number(0).map(|by| by / 1000);
                let command = PlayerCommand {
                    seek_ms,
                    ..PlayerCommand::default()
                };
                self.command(command).await
            }
            _ => self.command(PlayerCommand::action(&asked.text(0))).await,
        }
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = differing(before, now, &[("rate", "rateChanged")]);
        told.into_iter()
            .map(|(s, value)| (s, vec![value]))
            .collect()
    }
}
