//! Players and loudness on the command line
//!
//! Single Responsibility: what plays on a device, and the outputs of another
//! computer: show them, and change one.

use std::io::Write;

use serde_json::json;

use super::{device_path, envelope_data, list_in, match_one, output, resolve_device_id, say};
use crate::cli::client::{percent_encode, ApiClient};
use crate::cli::{CliError, OutputChange, PlayerAction, PlayerChange};

pub(super) fn media(
    client: &ApiClient,
    device_id: &str,
    change: &PlayerChange,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device = device_path(&resolve_device_id(client, device_id)?);
    let body = client.get(&format!("{device}/mpris"))?;
    let data = envelope_data(&body)?;
    let players = list_in(&data, "players")?;
    let request = request(change);
    if request == json!({}) {
        if json {
            writeln!(out, "{body}")?;
            return Ok(());
        }
        if players.is_empty() {
            writeln!(out, "{}", tr!("Nothing plays there."))?;
        }
        for player in &players {
            show(player, out)?;
        }
        return Ok(());
    }
    let name = |p: &serde_json::Value| p["player"].as_str().unwrap_or_default().to_string();
    let player = match &change.player {
        Some(wanted) => {
            let names: Vec<String> = players.iter().map(name).collect();
            match_one(names.iter().map(String::as_str), wanted)?.to_string()
        }
        None => meant(&players, &data["last_played"])
            .map(name)
            .ok_or_else(|| CliError::Usage(tr!("nothing plays there").to_string()))?,
    };
    let path = format!("{device}/mpris/{}/action", percent_encode(&player));
    let body = client.post_json(&path, &request)?;
    say(
        json,
        &body,
        &format!("Sent to {}.", output::one_line(&player)),
        out,
    )
}

/// The player that is meant when none is named: the one that can be heard,
/// else the last one that could be. Phones have players that never play, as
/// Google's app is.
fn meant<'a>(
    players: &'a [serde_json::Value],
    last_played: &serde_json::Value,
) -> Option<&'a serde_json::Value> {
    let first = |is: &dyn Fn(&serde_json::Value) -> bool| players.iter().find(|p| is(p));
    first(&|p| p["isPlaying"] == true)
        .or_else(|| first(&|p| p["player"].is_string() && p["player"] == *last_played))
        .or_else(|| first(&|p| p["title"].as_str().is_some_and(|title| !title.is_empty())))
        .or(players.first())
}

fn request(change: &PlayerChange) -> serde_json::Value {
    let ms = |seconds: f64| json!((seconds * 1000.0).round() as i64);
    let mut request = json!({});
    if let Some(action) = change.action {
        request["action"] = json!(match action {
            PlayerAction::PlayPause => "PlayPause",
            PlayerAction::Play => "Play",
            PlayerAction::Pause => "Pause",
            PlayerAction::Stop => "Stop",
            PlayerAction::Next => "Next",
            PlayerAction::Previous => "Previous",
        });
    }
    if let Some(seconds) = change.seek {
        request["seek_ms"] = ms(seconds);
    }
    if let Some(seconds) = change.position {
        request["position_ms"] = ms(seconds);
    }
    if let Some(volume) = change.volume {
        request["volume"] = json!(volume);
    }
    if let Some(repeat) = &change.repeat {
        request["loop_status"] = json!(match repeat.as_str() {
            "track" => "Track",
            "list" => "Playlist",
            _ => "None",
        });
    }
    if let Some(shuffle) = change.shuffle {
        request["shuffle"] = json!(shuffle);
    }
    request
}

fn show(player: &serde_json::Value, out: &mut impl Write) -> Result<(), CliError> {
    let text = |key: &str| output::one_line(player[key].as_str().unwrap_or_default());
    let state = if player["isPlaying"] == true {
        tr!("plays")
    } else {
        tr!("paused")
    };
    let song: Vec<String> = [text("artist"), text("title")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    writeln!(out, "{}  {state}  {}", text("player"), song.join(" - "))?;
    let mut more = Vec::new();
    let clock = |ms: i64| format!("{}:{:02}", ms / 60_000, ms / 1000 % 60);
    if let Some(end) = player["length"].as_i64().filter(|end| *end > 0) {
        let at = player["pos"].as_i64().unwrap_or(0).max(0);
        more.push(tr!(
            "{time} of {length}",
            time = clock(at),
            length = clock(end)
        ));
    }
    // A Mac says -1 for a player that has none.
    if let Some(volume) = player["volume"].as_f64().filter(|volume| *volume >= 0.0) {
        more.push(tr!("volume {volume}", volume));
    }
    if !more.is_empty() {
        writeln!(out, "    {}", more.join(", "))?;
    }
    Ok(())
}

pub(super) fn volume(
    client: &ApiClient,
    device_id: &str,
    change: &OutputChange,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/volume", device_path(&device_id));
    let body = client.get(&path)?;
    let outputs = list_in(&envelope_data(&body)?, "outputs")?;
    let name = |o: &serde_json::Value| o["name"].as_str().unwrap_or_default().to_string();
    let most = |o: &serde_json::Value| o["maxVolume"].as_i64().unwrap_or(65_536).max(1);
    if change.level.is_none() && change.mute.is_none() && !change.r#use {
        if json {
            writeln!(out, "{body}")?;
            return Ok(());
        }
        if outputs.is_empty() {
            writeln!(
                out,
                "{}",
                tr!("It tells of no outputs. Computers do, phones do not.")
            )?;
        }
        for output in &outputs {
            let level = output["volume"].as_i64().unwrap_or(0) as f64 * 100.0 / most(output) as f64;
            let muted = if output["muted"] == true {
                format!("  {}", tr!("muted"))
            } else {
                String::new()
            };
            let used = if output["enabled"] == true {
                format!("  {}", tr!("in use"))
            } else {
                String::new()
            };
            let about = output["description"].as_str().unwrap_or_default();
            let (name, about) = (output::one_line(&name(output)), output::one_line(about));
            writeln!(out, "{name}  {level:.0}%{muted}{used}  {about}")?;
        }
        return Ok(());
    }
    let chosen = match &change.output {
        Some(wanted) => {
            let names: Vec<String> = outputs.iter().map(name).collect();
            let wanted = match_one(names.iter().map(String::as_str), wanted)?;
            outputs.iter().find(|o| name(o) == wanted)
        }
        None => outputs
            .iter()
            .find(|o| o["enabled"] == true)
            .or(outputs.first()),
    };
    let chosen =
        chosen.ok_or_else(|| CliError::Usage(tr!("it tells of no outputs").to_string()))?;
    let mut request = json!({ "name": name(chosen) });
    if let Some(level) = change.level {
        request["volume"] = json!((i128::from(level) * i128::from(most(chosen)) / 100) as i64);
    }
    if let Some(mute) = change.mute {
        request["muted"] = json!(mute);
    }
    if change.r#use {
        request["enabled"] = json!(true);
    }
    let body = client.post_json(&path, &request)?;
    say(json, &body, &tr!("Sent to {device_id}.", device_id), out)
}
