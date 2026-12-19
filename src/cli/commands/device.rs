//! What a device says of itself, and what it is asked to do
//!
//! Single Responsibility: its battery, signal, calls, contacts and commands
//! on the command line, and keys, locking and commands sent to it.

use std::io::{Read, Write};

use serde_json::json;

use super::{device_path, envelope_data, list_in, output, resolve_device_id, say};
use crate::cli::client::{percent_encode, ApiClient};
use crate::cli::{CliError, Keys};

pub(super) fn lock(
    client: &ApiClient,
    device_id: &str,
    lock: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let action = if lock { "lock" } else { "unlock" };
    let path = format!("{}/lock", device_path(&device_id));
    let body = client.post_json(&path, &json!({ "action": action }))?;
    say(
        json,
        &body,
        &if lock {
            tr!("Asked {device_id} to lock.", device_id)
        } else {
            tr!("Asked {device_id} to unlock.", device_id)
        },
        out,
    )
}

pub(super) fn monitor(
    client: &ApiClient,
    device_id: &str,
    stop: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/virtualmonitor", device_path(&device_id));
    if stop {
        let body = client.delete(&path)?;
        return say(
            json,
            &body,
            &tr!("{device_id} is no longer a monitor.", device_id),
            out,
        );
    }
    let body = client.post_empty(&path)?;
    let done = tr!(
        "Asked {device_id} to be a monitor. A popup says it if that fails.",
        device_id
    );
    say(json, &body, &done, out)
}

pub(super) fn battery(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device = device_path(&resolve_device_id(client, device_id)?);
    let body = client.get(&format!("{device}/battery"))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let battery = envelope_data(&body)?;
    let charge = battery["current_charge"].as_i64();
    let Some(charge) = charge.filter(|charge| *charge >= 0) else {
        writeln!(out, "{}", tr!("It has not said."))?;
        return Ok(());
    };
    let charging = battery["is_charging"] == true;
    let time = battery["seconds_left"].as_u64().map(output::format_uptime);
    let line = match (charging, time) {
        (false, None) => format!("{charge}%"),
        (true, None) => tr!("{charge}%, charging", charge),
        (false, Some(time)) => tr!("{charge}%, {time} until empty", charge, time),
        (true, Some(time)) => tr!("{charge}%, charging, {time} until full", charge, time),
    };
    writeln!(out, "{line}")?;
    Ok(())
}

pub(super) fn signal(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device = device_path(&resolve_device_id(client, device_id)?);
    let body = client.get(&format!("{device}/connectivity"))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let sims = list_in(&envelope_data(&body)?, "sims")?;
    if sims.is_empty() {
        writeln!(out, "{}", tr!("It has not said."))?;
    }
    for sim in sims {
        let text = |key: &str| output::one_line(sim[key].as_str().unwrap_or_default());
        let (strength, kind) = (&sim["signal_strength"], text("network_type"));
        let strength = tr!("{strength} of 4", strength);
        writeln!(out, "{strength}  {kind}  {}", text("name"))?;
    }
    Ok(())
}

pub(super) fn calls(
    client: &ApiClient,
    device_id: &str,
    mute: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device = device_path(&resolve_device_id(client, device_id)?);
    if mute {
        let body = client.post_empty(&format!("{device}/telephony/mute"))?;
        return say(json, &body, tr!("Asked it to stop ringing."), out);
    }
    let body = client.get(&format!("{device}/telephony"))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let calls = list_in(&envelope_data(&body)?, "calls")?;
    if calls.is_empty() {
        writeln!(out, "{}", tr!("None."))?;
    }
    for call in calls {
        let text = |key: &str| call[key].as_str().filter(|text| !text.is_empty());
        let who = text("contactName").or(text("phoneNumber"));
        let event = match text("event").unwrap_or("unknown") {
            "missedCall" => tr!("missed"),
            event => event,
        };
        let date = output::local_time(call["receivedAt"].as_i64().unwrap_or_default());
        let (event, who) = (
            output::one_line(event),
            output::one_line(who.unwrap_or(tr!("unknown"))),
        );
        writeln!(out, "{date}  {event}  {who}")?;
    }
    Ok(())
}

pub(super) fn contacts(
    client: &ApiClient,
    device_id: &str,
    search: Option<&str>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device = device_path(&resolve_device_id(client, device_id)?);
    let body = client.get(&format!("{device}/contacts"))?;
    let mut contacts = list_in(&envelope_data(&body)?, "contacts")?;
    let wanted = search.unwrap_or_default().to_lowercase();
    contacts.retain(|contact| {
        let name = contact["name"].as_str().unwrap_or_default();
        let parts = ["phoneNumbers", "emails"].map(|key| contact[key].as_array());
        let parts = parts.into_iter().flatten().flatten();
        let mut parts = parts.filter_map(|part| part.as_str()).chain([name]);
        parts.any(|part| part.to_lowercase().contains(&wanted))
    });
    if json {
        writeln!(out, "{}", json!({ "contacts": contacts }))?;
        return Ok(());
    }
    if contacts.is_empty() {
        writeln!(out, "{}", tr!("None."))?;
    }
    contacts.sort_by_key(|c| c["name"].as_str().unwrap_or_default().to_lowercase());
    for contact in contacts {
        let name = contact["name"].as_str().unwrap_or(tr!("(no name)"));
        let parts = ["phoneNumbers", "emails"].map(|key| contact[key].as_array());
        let parts = parts.into_iter().flatten().flatten();
        let parts: Vec<_> = parts.filter_map(|part| part.as_str()).collect();
        let (name, parts) = (output::one_line(name), output::one_line(&parts.join(", ")));
        writeln!(out, "{name}  {parts}")?;
    }
    Ok(())
}

/// `run <device> [command]`: the commands it offers, or one of them run.
pub(super) fn run(
    client: &ApiClient,
    device_id: &str,
    command: Option<&str>,
    edit: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let path = format!(
        "{}/remotecommands",
        device_path(&resolve_device_id(client, device_id)?)
    );
    if edit {
        let body = client.post_empty(&format!("{path}/edit"))?;
        return say(
            json,
            &body,
            tr!("Its list of commands opens on its own screen."),
            out,
        );
    }
    let body = client.get(&path)?;
    let data = envelope_data(&body)?;
    let commands = data["commands"]
        .as_object()
        .ok_or_else(|| CliError::Api("daemon reply has no commands".to_string()))?;
    let name = |key: &str| commands[key]["name"].as_str().unwrap_or_default();
    let Some(wanted) = command else {
        if json {
            writeln!(out, "{body}")?;
            return Ok(());
        }
        if commands.is_empty() {
            writeln!(out, "{}", tr!("It offers none."))?;
        }
        let mut keys: Vec<&String> = commands.keys().collect();
        keys.sort_by_key(|key| name(key).to_lowercase());
        for key in keys {
            let what = commands[key]["command"].as_str().unwrap_or_default();
            let (shown, what) = (output::one_line(name(key)), output::one_line(what));
            writeln!(out, "{}  {shown}: {what}", output::one_line(key))?;
        }
        return Ok(());
    };
    let key = match commands.keys().find(|key| *key == wanted) {
        Some(key) => key,
        None => {
            let same = |key: &&String| name(key).eq_ignore_ascii_case(wanted);
            let found: Vec<&String> = commands.keys().filter(same).collect();
            match found[..] {
                [key] => key,
                [] => {
                    return Err(CliError::Usage(tr!(
                        "it offers no command '{wanted}'",
                        wanted
                    )))
                }
                _ => {
                    let why = tr!(
                        "several are called '{wanted}': use the key from the list",
                        wanted
                    );
                    return Err(CliError::Usage(why));
                }
            }
        }
    };
    let body = client.post_empty(&format!("{path}/{}/trigger", percent_encode(key)))?;
    say(
        json,
        &body,
        &tr!("Asked for {name}.", name = output::one_line(name(key))),
        out,
    )
}

/// The keys that write nothing, by the numbers KDE Connect has for them.
const SPECIAL: [(&str, i32); 25] = [
    ("backspace", 1),
    ("tab", 2),
    ("left", 4),
    ("up", 5),
    ("right", 6),
    ("down", 7),
    ("page-up", 8),
    ("page-down", 9),
    ("home", 10),
    ("end", 11),
    ("enter", 12),
    ("delete", 13),
    ("escape", 14),
    ("f1", 21),
    ("f2", 22),
    ("f3", 23),
    ("f4", 24),
    ("f5", 25),
    ("f6", 26),
    ("f7", 27),
    ("f8", 28),
    ("f9", 29),
    ("f10", 30),
    ("f11", 31),
    ("f12", 32),
];

pub(in crate::cli) fn special_keys() -> [&'static str; 25] {
    SPECIAL.map(|(name, _)| name)
}

pub(super) fn keys(
    client: &ApiClient,
    device_id: &str,
    keys: &Keys,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let text = match keys.text.as_deref() {
        Some("-") => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            Some(text)
        }
        text => text.map(str::to_string),
    };
    if keys.key.is_empty() && text.as_deref().unwrap_or_default().is_empty() {
        return Err(CliError::Usage(tr!("there is nothing to type").to_string()));
    }
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/remotekeyboard/keypress", device_path(&device_id));
    let press = |key: &str, special: i32| {
        let press = json!({
            "key": key, "special_key": special, "shift": keys.shift, "ctrl": keys.ctrl,
            "alt": keys.alt, "super_key": keys.super_key,
        });
        client.post_json(&path, &press)
    };
    let special = |name: &str| SPECIAL.iter().find(|(known, _)| *known == name);
    let mut body = String::new();
    // A new line is a key of its own.
    for (nth, line) in text.iter().flat_map(|text| text.split('\n')).enumerate() {
        if nth > 0 {
            body = press("", 12)?;
        }
        if !line.is_empty() {
            body = press(line, 0)?;
        }
    }
    for (_, number) in keys.key.iter().filter_map(|name| special(name)) {
        body = press("", *number)?;
    }
    say(json, &body, &tr!("Typed on {device_id}.", device_id), out)
}
