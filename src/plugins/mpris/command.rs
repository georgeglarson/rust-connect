//! What can be asked of a player on a device
//!
//! Single Responsibility: check it, and write it as the device reads it
//! (mprisremoteplugin.cpp:111-150).

use serde::Deserialize;
use utoipa::ToSchema;

use super::MprisInfo;
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};

/// What phones and computers know (MprisReceiverPlugin.kt:104-113).
const ACTIONS: [&str; 8] = [
    "PlayPause",
    "Play",
    "Pause",
    "Stop",
    "Next",
    "Previous",
    "FastForward",
    "Rewind",
];

/// Everything given is done.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayerCommand {
    /// `PlayPause`, `Play`, `Pause`, `Stop`, `Next`, `Previous`,
    /// `FastForward` or `Rewind`.
    pub action: Option<String>,
    /// So many milliseconds on, or back if negative.
    pub seek_ms: Option<i64>,
    /// To this many milliseconds from the start.
    pub position_ms: Option<i64>,
    /// 0 to 100.
    pub volume: Option<i64>,
    /// `None`, `Track` or `Playlist`.
    pub loop_status: Option<String>,
    pub shuffle: Option<bool>,
}

impl PlayerCommand {
    pub(crate) fn action(action: &str) -> Self {
        Self {
            action: Some(action.to_string()),
            ..Self::default()
        }
    }

    /// Where the player is to go on, if it is to go somewhere. Phones know
    /// positions only, and no steps (MprisReceiverPlugin.kt:87-92).
    pub(super) fn position(&self, now: Option<&MprisInfo>) -> Option<i64> {
        let end = now.and_then(|now| now.length).filter(|end| *end > 0);
        let there = match (self.position_ms, self.seek_ms) {
            (Some(position), _) => position,
            (None, Some(step)) => now?.position?.saturating_add(step),
            (None, None) => return None,
        };
        Some(there.clamp(0, end.unwrap_or(i64::MAX)))
    }

    pub(super) fn packet(&self, player: &str, now: Option<&MprisInfo>) -> Result<Packet> {
        let refused = |why: &str| Err(Error::InvalidRequest(why.to_string()));
        let mut body = serde_json::Map::new();
        if let Some(action) = &self.action {
            if !ACTIONS.contains(&action.as_str()) {
                return refused("not an action: PlayPause, Play, Pause, Stop, Next, Previous, FastForward or Rewind");
            }
            body.insert("action".to_string(), action.clone().into());
        }
        if let Some(position) = self.position(now) {
            body.insert("SetPosition".to_string(), position.into());
        } else if let Some(step) = self.seek_ms {
            // In microseconds, unlike the position (mpriscontrolplugin.cpp:303).
            body.insert("Seek".to_string(), step.saturating_mul(1000).into());
        }
        if let Some(volume) = self.volume {
            if !(0..=100).contains(&volume) {
                return refused("volume is a number from 0 to 100");
            }
            body.insert("setVolume".to_string(), volume.into());
        }
        if let Some(status) = &self.loop_status {
            if !["None", "Track", "Playlist"].contains(&status.as_str()) {
                return refused("loop_status is None, Track or Playlist");
            }
            body.insert("setLoopStatus".to_string(), status.clone().into());
        }
        if let Some(shuffle) = self.shuffle {
            body.insert("setShuffle".to_string(), shuffle.into());
        }
        if body.is_empty() {
            return refused("nothing to do: give an action, position, volume, loop or shuffle");
        }
        body.insert("player".to_string(), player.into());
        Ok(Packet::new(
            "kdeconnect.mpris.request".to_string(),
            body.into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn asks(command: serde_json::Value, now: Option<serde_json::Value>) -> Option<String> {
        let command: PlayerCommand = serde_json::from_value(command).ok()?;
        let now: Option<MprisInfo> = now.map(|now| serde_json::from_value(now).unwrap());
        let packet = command.packet("Music", now.as_ref()).ok()?;
        assert_eq!(packet.packet_type, "kdeconnect.mpris.request");
        assert_eq!(packet.body["player"], "Music");
        let mut body = packet.body;
        body.as_object_mut().unwrap().remove("player");
        Some(body.to_string())
    }

    #[test]
    fn what_is_asked_is_written_as_the_device_reads_it() {
        let at = |pos: i64| Some(json!({ "pos": pos, "length": 60_000 }));
        for (command, now, expected) in [
            (json!({ "action": "Next" }), None, r#"{"action":"Next"}"#),
            (json!({ "volume": 100 }), None, r#"{"setVolume":100}"#),
            (
                json!({ "loop_status": "Track", "shuffle": true }),
                None,
                r#"{"setLoopStatus":"Track","setShuffle":true}"#,
            ),
            (json!({ "position_ms": 5 }), at(0), r#"{"SetPosition":5}"#),
            (
                json!({ "position_ms": 70_000 }),
                at(0),
                r#"{"SetPosition":60000}"#,
            ),
            (
                json!({ "seek_ms": 10_000 }),
                at(20_000),
                r#"{"SetPosition":30000}"#,
            ),
            (
                json!({ "seek_ms": -30_000 }),
                at(20_000),
                r#"{"SetPosition":0}"#,
            ),
            // Where it is, is not known.
            (json!({ "seek_ms": 10 }), None, r#"{"Seek":10000}"#),
        ] {
            assert_eq!(asks(command, now).as_deref(), Some(expected));
        }
        for nonsense in [
            json!({}),
            json!({ "action": "Explode" }),
            json!({ "volume": 101 }),
            json!({ "volume": -1 }),
            json!({ "loop_status": "Forever" }),
            json!({ "Action": "Next" }),
        ] {
            assert_eq!(asks(nonsense.clone(), at(0)), None, "{nonsense}");
        }
    }
}
