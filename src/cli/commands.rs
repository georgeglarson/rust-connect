//! CLI command implementations
//!
//! Single Responsibility: implement the client-mode subcommands — the
//! requests they make against the running daemon and the output they
//! write. The clap surface, the error type and the client-option
//! resolution stay in `super`.

pub mod browser;
mod complete;
mod device;
mod files;
mod messages;
mod notifications;
pub mod open;
mod report;
mod share;
mod sound;

use std::io::Write;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use serde_json::json;

use super::client::{self, ApiClient, ClientConfig};
use super::output::{self, format_uptime, DeviceRow};
use super::{Cli, CliError, ClipboardAction, Command, CommandsChange, DeviceList};
use crate::config::settings::is_of_this_computer;
use crate::plugins::{DeviceSettingsChange, NotifyAppChange};
use crate::services::browsers::Folders;
use crate::services::finding::{Computer, ComputerChange};
use crate::services::shortcuts::ShortcutsState;
use crate::services::update_check::{Checked, Update};
pub(super) use device::special_keys;

/// Android closes its pairing window after ~30s; poll a little past it.
const PAIR_TIMEOUT: Duration = Duration::from_secs(35);
const PAIR_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// A daemon reply that does not carry the device list is a MALFORMED
/// reply, not an empty device list — the two must not look the same to
/// the user.
const NO_DEVICES_LIST: &str = "daemon reply has no \"devices\" list";
/// A daemon reply that does not carry the device count is malformed for
/// the same reason.
const NO_TOTAL: &str = "daemon reply has no \"total\"";
/// A daemon reply without the number of devices a clipboard reached must
/// not be reported as "sent to 0 devices": that reads like a successful
/// send that reached nobody.
const NO_DEVICES_COUNT: &str = "daemon reply has no \"devices\" count";
/// A daemon reply to `plugins <device>` without the plugin list.
const NO_PLUGINS_LIST: &str = "daemon reply has no \"plugins\" list";
/// A daemon reply whose plugin row carries no name, no on/off state or no
/// source — there is nothing that could be printed as a row.
const MALFORMED_PLUGIN_SWITCH: &str =
    "daemon reply has a plugin row without a name, state or source";

/// Entry point for client mode: resolve settings, build the HTTP client,
/// dispatch the subcommand. Output goes to `out` so tests can capture it.
pub fn run(cli: &Cli, command: &Command, out: &mut impl Write) -> Result<(), CliError> {
    // Nothing for the daemon, which is the one that asks.
    if let Command::RememberFiles { files } = command {
        return Ok(crate::plugins::share::recent::add(files)?);
    }
    if let Command::SidePanel { root, folders } = command {
        return Ok(crate::plugins::sftp::side_panel::write(root, folders)?);
    }
    if let Command::BrowserSetup { on, data_dir } = command {
        let Some(folders) = Folders::of_user(data_dir.clone()) else {
            return Ok(());
        };
        return Ok(folders.set(*on)?);
    }
    if let Command::Complete { words } = command {
        return complete::complete(cli, words, out);
    }
    if let Command::Completion { shell } = command {
        return Ok(write!(out, "{}", complete::script(*shell))?);
    }
    let asked = cli.clone();
    let connect = move || client_for(&asked);
    if let Command::Open { items, device } = command {
        let mut desktop = open::Desktop::default();
        return open::open(&connect, items, device.as_deref(), &mut desktop, out);
    }
    if let Command::BrowserHost = command {
        let mut desktop = open::Desktop::default();
        return browser::host(connect, std::io::stdin(), out, &mut desktop);
    }
    let client = connect()?;
    execute(&client, command, cli.json, out)
}

fn client_for(cli: &Cli) -> Result<ApiClient, CliError> {
    let opts = cli.resolve_client_opts()?;
    // The browser starts it with the address the daemon had when it started.
    // By now that can be another computer's, which must not get the key.
    if matches!(cli.command, Some(Command::BrowserHost)) && !is_of_this_computer(&opts.api_url) {
        let why = "the daemon is set to an address this computer does not have";
        return Err(CliError::Usage(why.to_string()));
    }
    Ok(ApiClient::new(ClientConfig {
        base_url: opts.api_url,
        api_key: opts.api_key,
    }))
}

/// Dispatch a client subcommand against a prepared client.
pub fn execute(
    client: &ApiClient,
    command: &Command,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match command {
        Command::Status => cmd_status(client, json, out),
        Command::Devices(list) => cmd_devices(client, list, json, out),
        Command::Id => cmd_id(client, json, out),
        Command::Search => cmd_search(client, json, out),
        Command::Found => cmd_found(client, json, out),
        Command::CheckForUpdates => cmd_check_for_updates(client, json, out),
        Command::Computer {
            name,
            visible,
            tray,
            shortcuts,
            lan,
            bluetooth,
            browser,
            update_check,
            alert,
            add_address,
            remove_address,
        } => {
            let change = ComputerChange {
                name: name.clone(),
                visible: *visible,
                addresses: None,
                add_addresses: add_address.clone(),
                remove_addresses: remove_address.clone(),
                tray: *tray,
                shortcuts: *shortcuts,
                lan: *lan,
                bluetooth: *bluetooth,
                browser: *browser,
                update_check: *update_check,
                alerts: (!alert.is_empty()).then(|| {
                    let alerts = alert.iter().cloned();
                    alerts.map(|(kind, alert)| (kind, alert.into())).collect()
                }),
            };
            cmd_computer(client, &change, json, out)
        }
        Command::Pair {
            device_id,
            cancel: true,
            ..
        } => cmd_cancel_pairing(client, device_id, json, out),
        Command::Pair { device_id, yes, .. } => cmd_pair(client, device_id, *yes, json, out),
        Command::Encryption { device_id } => cmd_encryption(client, device_id, json, out),
        Command::Unpair { device_id } => cmd_unpair(client, device_id, json, out),
        Command::Ping { device_id, message } => {
            cmd_ping(client, device_id, message.as_deref(), json, out)
        }
        Command::Lock { device_id } => device::lock(client, device_id, true, json, out),
        Command::Unlock { device_id } => device::lock(client, device_id, false, json, out),
        Command::Monitor { device_id, stop } => {
            device::monitor(client, device_id, *stop, json, out)
        }
        Command::Battery { device_id } => device::battery(client, device_id, json, out),
        Command::Signal { device_id } => device::signal(client, device_id, json, out),
        Command::Calls { device_id, mute } => device::calls(client, device_id, *mute, json, out),
        Command::Contacts { device_id, search } => {
            device::contacts(client, device_id, search.as_deref(), json, out)
        }
        Command::Notifications { device_id, action } => {
            notifications::run(client, device_id, action.as_ref(), json, out)
        }
        Command::Notify {
            device_id,
            title,
            text,
            app,
        } => notifications::notify(client, device_id, title, text, app, json, out),
        Command::Run {
            device_id,
            command,
            edit,
        } => device::run(client, device_id, command.as_deref(), *edit, json, out),
        Command::Type(keys) => device::keys(client, &keys.device_id, keys, json, out),
        Command::Media { device_id, change } => sound::media(client, device_id, change, json, out),
        Command::Volume { device_id, change } => {
            sound::volume(client, device_id, change, json, out)
        }
        // `run` has done them, without a daemon or before there was one.
        Command::Completion { .. }
        | Command::Complete { .. }
        | Command::Open { .. }
        | Command::BrowserSetup { .. }
        | Command::BrowserHost => Ok(()),
        Command::Ring { device_id } => cmd_ring(client, device_id, json, out),
        Command::Plugins { device_id } => cmd_plugins(client, device_id, json, out),
        Command::Plugin {
            device_id,
            name,
            enabled,
        } => cmd_plugin(client, device_id, name, *enabled, json, out),
        Command::Settings { device_id, change } => {
            cmd_settings(client, device_id, change, json, out)
        }
        Command::NotifyApps {
            device_id,
            app,
            change,
        } => cmd_notify_apps(client, device_id, app.as_deref(), change, json, out),
        Command::Commands { device_id, change } => {
            cmd_commands(client, device_id, change.as_ref(), json, out)
        }
        Command::Share {
            device_id,
            text: Some(text),
            ..
        } => share::text(client, device_id, text, json, out),
        Command::Share {
            device_id,
            files,
            open,
            text: None,
        } => share::send(client, device_id, files, *open, json, out),
        Command::Messages { device_id, action } => {
            messages::run(client, device_id, action.as_ref(), json, out)
        }
        Command::Transfers { cancel } => share::transfers(client, *cancel, json, out),
        Command::Browse { device_id, folder } => {
            files::mount(client, device_id, folder.as_deref(), true, json, out)
        }
        Command::Mount { device_id } => files::mount(client, device_id, None, false, json, out),
        Command::Unmount { device_id } => files::unmount(client, device_id, json, out),
        Command::RememberFiles { files } => Ok(crate::plugins::share::recent::add(files)?),
        Command::SidePanel { root, folders } => {
            Ok(crate::plugins::sftp::side_panel::write(root, folders)?)
        }
        Command::Report { action } => report::run(client, action, json, out),
        Command::Clipboard { action } => cmd_clipboard(client, action.as_ref(), json, out),
    }
}

/// Extract `data` from the `{status, data, metadata}` envelope; responses
/// without an envelope (health) pass through whole.
fn envelope_data(body: &str) -> Result<serde_json::Value, CliError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| CliError::Api(format!("invalid JSON from daemon: {e}")))?;
    Ok(value.get("data").cloned().unwrap_or(value))
}

/// The list called `field` in an answer. One without it is no empty list.
fn list_in(data: &serde_json::Value, field: &str) -> Result<Vec<serde_json::Value>, CliError> {
    let list = data[field].as_array().cloned();
    list.ok_or_else(|| CliError::Api(format!("daemon reply has no {field}")))
}

/// The one of `names` that is `wanted`, also in another case, or the only
/// one it is a part of.
fn match_one<'a>(names: impl Iterator<Item = &'a str>, wanted: &str) -> Result<&'a str, CliError> {
    let names: Vec<&str> = names.collect();
    if let Some(name) = names.iter().find(|name| **name == wanted) {
        return Ok(name);
    }
    let part = wanted.trim().to_lowercase();
    let has = |name: &&&str| !part.is_empty() && name.to_lowercase().contains(&part);
    let found: Vec<&&str> = names.iter().filter(has).collect();
    // "vlc" is VLC, not also VLC [2].
    let whole: Vec<&&str> = found
        .iter()
        .copied()
        .filter(|name| name.to_lowercase() == part)
        .collect();
    let found = if whole.len() == 1 { whole } else { found };
    match found[..] {
        [name] => Ok(name),
        [] => Err(CliError::Usage(tr!("nothing matches '{wanted}'", wanted))),
        _ => Err(CliError::Usage(tr!(
            "'{wanted}' matches more than one",
            wanted
        ))),
    }
}

/// What came of it: the daemon's answer with `--json`, else `words`.
fn say(json: bool, body: &str, words: &str, out: &mut impl Write) -> Result<(), CliError> {
    writeln!(out, "{}", if json { body } else { words })?;
    Ok(())
}

fn device_path(device_id: &str) -> String {
    // IDs resolved from the daemon are wire-format-safe, but percent-encode
    // anyway — a hand-typed ID must not reshape the request path.
    format!(
        "/api/v1/devices/{}",
        crate::cli::client::percent_encode(device_id)
    )
}

/// Fetch the full device list, following pagination — the API defaults to
/// 50 devices per page, so a bare first-page GET can silently drop devices.
/// Returns a data-shaped object: { "devices": [...], "total": N }.
fn fetch_all_devices(client: &ApiClient) -> Result<serde_json::Value, CliError> {
    const PAGE_SIZE: usize = 100;
    let mut all: Vec<serde_json::Value> = Vec::new();
    let mut page = 1;
    loop {
        let body = client.get(&format!("/api/v1/devices?page={page}&limit={PAGE_SIZE}"))?;
        let data = envelope_data(&body)?;
        let batch = data
            .get("devices")
            .and_then(|d| d.as_array())
            .cloned()
            .ok_or_else(|| CliError::Api(NO_DEVICES_LIST.to_string()))?;
        let total = data
            .get("total")
            .and_then(|t| t.as_u64())
            .and_then(|t| usize::try_from(t).ok())
            .ok_or_else(|| CliError::Api(NO_TOTAL.to_string()))?;
        let batch_len = batch.len();
        all.extend(batch);
        if all.len() >= total || batch_len < PAGE_SIZE {
            return Ok(json!({ "devices": all, "total": total }));
        }
        page += 1;
    }
}

/// Resolve a CLI device argument to a full device ID: a device's ID, its
/// name in any case, or the start of its ID, which is all that `devices`
/// prints.
fn resolve_device_id(client: &ApiClient, wanted: &str) -> Result<String, CliError> {
    let devices = list_in(&fetch_all_devices(client)?, "devices")?;
    let text = |device: &'_ serde_json::Value, key: &str| {
        device[key].as_str().unwrap_or_default().to_string()
    };
    let devices: Vec<(String, String)> = devices
        .iter()
        .map(|device| (text(device, "id"), text(device, "name")))
        .collect();
    match_device_id(&devices, wanted)
}

/// Pure matching behind `resolve_device_id`, on each device's ID and name.
/// An empty argument, ambiguity and no match are usage errors.
fn match_device_id(devices: &[(String, String)], wanted: &str) -> Result<String, CliError> {
    // "" is a prefix of every id: with one device known, an empty argument
    // would pick it.
    if wanted.trim().is_empty() {
        return Err(CliError::Usage(
            tr!("a device name or id is required").to_string(),
        ));
    }
    if devices.iter().any(|(id, _)| id == wanted) {
        return Ok(wanted.to_string());
    }
    let name = wanted.to_lowercase();
    let by_name = devices.iter().filter(|(_, n)| n.to_lowercase() == name);
    let by_start = devices.iter().filter(|(id, _)| id.starts_with(wanted));
    for matches in [by_name.collect::<Vec<_>>(), by_start.collect()] {
        match matches[..] {
            [] => {}
            [(id, _)] => return Ok(id.clone()),
            _ => {
                let ids: Vec<&str> = matches.iter().map(|(id, _)| id.as_str()).collect();
                return Err(CliError::Usage(tr!(
                    "'{wanted}' is ambiguous — matches: {devices}",
                    wanted,
                    devices = ids.join(", ")
                )));
            }
        }
    }
    Err(CliError::Usage(tr!("no device matches '{wanted}'", wanted)))
}

fn cmd_status(client: &ApiClient, json: bool, out: &mut impl Write) -> Result<(), CliError> {
    let health_body = client.get("/api/v1/health")?;

    let health: serde_json::Value = serde_json::from_str(&health_body)
        .map_err(|e| CliError::Api(format!("invalid JSON from daemon: {e}")))?;
    let devices = fetch_all_devices(client)?;
    // How the daemon is does not depend on this one.
    let computer = client.get("/api/v1/computer").ok();
    let computer = computer.and_then(|body| envelope_data(&body).ok());
    // A daemon from before does not say.
    let missed = |computer: &serde_json::Value| computer.get("desktop_missed")?.as_bool();
    let desktop_missed = computer.as_ref().and_then(missed).unwrap_or(false);
    let update = computer.and_then(|computer| computer.get("update").cloned());
    let update: Option<Update> = update.and_then(|update| serde_json::from_value(update).ok());

    if json {
        let combined = json!({
            "health": health, "devices": devices, "update": update,
            "desktop_missed": desktop_missed,
        });
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&combined)
                .map_err(|e| CliError::Api(format!("failed to render JSON: {e}")))?
        )?;
        return Ok(());
    }

    let uptime = health
        .get("uptime_seconds")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total = devices.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
    let uptime = format_uptime(uptime);
    writeln!(out, "{}", tr!("Daemon:  ok (up {uptime})", uptime))?;
    writeln!(out, "{}", tr!("Devices: {total} known", total))?;
    if desktop_missed {
        let words = tr!("Not connected to your desktop, so the clipboard and notifications may not work here. To connect: systemctl --user restart rust-connect");
        writeln!(out, "{words}")?;
    }
    if let Some(update) = update {
        writeln!(out, "{}", update_line(&update))?;
    }
    Ok(())
}

fn cmd_check_for_updates(
    client: &ApiClient,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let body = client.post_empty("/api/v1/computer/check-for-updates")?;
    let checked: Checked = serde_json::from_value(envelope_data(&body)?)
        .map_err(|e| CliError::Api(format!("unexpected reply from daemon: {e}")))?;
    let words = match &checked.update {
        Some(update) => update_line(update),
        None => tr!(
            "Up to date: {version} is the latest version",
            version = checked.version
        ),
    };
    say(json, &body, &words, out)
}

fn update_line(update: &Update) -> String {
    let version = &update.version;
    let available = tr!("Rust Connect {version} is available", version);
    format!("{available}: {}", update.url)
}

fn cmd_found(client: &ApiClient, json: bool, out: &mut impl Write) -> Result<(), CliError> {
    let body = client.post_empty("/api/v1/computer/found")?;
    if json {
        writeln!(out, "{body}")?;
    } else {
        writeln!(
            out,
            "{}",
            tr!("Found. This computer does not ring any more.")
        )?;
    }
    Ok(())
}

fn cmd_search(client: &ApiClient, json: bool, out: &mut impl Write) -> Result<(), CliError> {
    let body = client.post_empty("/api/v1/search")?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let computer = envelope_data(&body)?;
    if computer["lan"] == false {
        writeln!(
            out,
            "{}",
            tr!("Not on the network: that is turned off (`rust-connect computer --lan on`).")
        )?;
        return Ok(());
    }
    writeln!(
        out,
        "{}",
        tr!("Announced. Devices that hear it are in `rust-connect devices` within seconds.")
    )?;
    if computer["visible"] == false {
        writeln!(
            out,
            "{}", tr!("Only paired devices and the addresses set for it were told: this computer is hidden (`rust-connect computer --visible on`)."))?;
    }
    Ok(())
}

fn cmd_computer(
    client: &ApiClient,
    change: &ComputerChange,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    const PATH: &str = "/api/v1/computer";
    let computer = |body: &str| -> Result<Computer, CliError> {
        serde_json::from_value(envelope_data(body)?)
            .map_err(|e| CliError::Api(format!("unexpected reply from daemon: {e}")))
    };
    if !change.remove_addresses.is_empty() {
        // Only to say so: the daemon does not mind one that is not there.
        let addresses = computer(&client.get(PATH)?)?.addresses;
        let mut remove = change.remove_addresses.iter().map(|a| a.trim());
        if let Some(missing) = remove.find(|a| !addresses.iter().any(|kept| kept == a)) {
            return Err(CliError::Usage(tr!(
                "this computer is not announced to {address}",
                address = missing
            )));
        }
    }
    let mut body = match json!(change) {
        nothing if nothing == json!({}) => client.get(PATH)?,
        change => client.put_json(PATH, &change)?,
    };
    if change.bluetooth == Some(true) {
        // Whether it works is known a moment later.
        std::thread::sleep(std::time::Duration::from_secs(1));
        body = client.get(PATH)?;
    }
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let computer = computer(&body)?;
    writeln!(out, "name       {}", computer.name)?;
    writeln!(out, "type       {}", computer.device_type)?;
    writeln!(out, "id         {}", computer.id)?;
    let on_off = |on| if on { "on" } else { "off" };
    writeln!(out, "visible    {}", on_off(computer.visible))?;
    writeln!(out, "tray       {}", on_off(computer.tray))?;
    let shortcuts = match computer.shortcuts.state {
        ShortcutsState::Off => "off",
        ShortcutsState::Asked => tr!("on, the desktop may be asking for the keys"),
        ShortcutsState::On => "on",
        ShortcutsState::Refused => tr!("off, its dialog was closed"),
        ShortcutsState::Unavailable => tr!("this desktop takes none from programs"),
    };
    writeln!(out, "shortcuts  {shortcuts}")?;
    for shortcut in &computer.shortcuts.keys {
        writeln!(out, "           {}: {}", shortcut.keys, shortcut.does)?;
    }
    writeln!(out, "network    {}", on_off(computer.lan))?;
    let bluetooth = match &computer.bluetooth_problem {
        Some(problem) if computer.bluetooth => {
            tr!("on, but: {problem}", problem = crate::l10n::text(problem))
        }
        _ => on_off(computer.bluetooth).to_string(),
    };
    writeln!(out, "bluetooth  {bluetooth}")?;
    writeln!(out, "browser    {}", on_off(computer.browser))?;
    writeln!(out, "updates    {}", on_off(computer.update_check))?;
    if let Some(update) = &computer.update {
        writeln!(out, "           {}", update_line(update))?;
    }
    if let Some(port) = computer.port {
        writeln!(out, "port       {port}")?;
    }
    let addresses = match computer.addresses.as_slice() {
        [] => tr!("none").to_string(),
        addresses => addresses.join(", "),
    };
    writeln!(out, "addresses  {addresses}")?;
    for (occasion, alert) in &computer.alerts {
        let name = occasion.to_possible_value();
        let name = name.as_ref().map_or("", |name| name.get_name());
        let how = match (alert.popup, alert.sound) {
            (true, true) => "both",
            (true, false) => "popup",
            (false, true) => "sound",
            (false, false) => "nothing",
        };
        let file = match alert.sound_file.as_str() {
            "" => String::new(),
            file => format!(":{file}"),
        };
        writeln!(out, "alert      {name}={how}{file}")?;
    }
    Ok(())
}

fn cmd_id(client: &ApiClient, json: bool, out: &mut impl Write) -> Result<(), CliError> {
    let body = client.get("/api/v1/computer")?;
    let data = envelope_data(&body)?;
    let id = data["id"]
        .as_str()
        .ok_or_else(|| CliError::Api("daemon reply has no id".to_string()))?;
    say(json, &json!({ "id": id }).to_string(), id, out)
}

fn cmd_devices(
    client: &ApiClient,
    list: &DeviceList,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let mut data = fetch_all_devices(client)?;
    if list.available {
        let mut devices = list_in(&data, "devices")?;
        devices.retain(|device| is_paired(device) && device["state"] == "connected");
        data = json!({ "total": devices.len(), "devices": devices });
    }
    if json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&data)
                .map_err(|e| CliError::Api(format!("failed to render JSON: {e}")))?
        )?;
        return Ok(());
    }

    let devices = data
        .get("devices")
        .and_then(|d| d.as_array())
        .cloned()
        .ok_or_else(|| CliError::Api(NO_DEVICES_LIST.to_string()))?;

    if list.ids || list.names {
        for device in &devices {
            let wanted = [(list.ids, "id"), (list.names, "name")];
            let parts = wanted.iter().filter(|(wanted, _)| *wanted);
            let parts = parts.map(|(_, key)| device[*key].as_str().unwrap_or_default());
            let line = parts.collect::<Vec<_>>().join(" ");
            writeln!(out, "{}", output::one_line(&line))?;
        }
        return Ok(());
    }

    let mut rows = Vec::with_capacity(devices.len());
    for device in &devices {
        let id = device
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        // paired_at rides along in the list summary (the daemon overlays it
        // from the pairing store) — no per-device detail fetch needed.
        let paired_at = device
            .get("paired_at")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        rows.push(DeviceRow {
            id,
            name: device
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            device_type: device
                .get("device_type")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            state: device
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            paired_at,
        });
    }

    write!(out, "{}", output::render_devices_table(&rows))?;
    Ok(())
}

fn cmd_pair(
    client: &ApiClient,
    device_id: &str,
    yes: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    use std::io::IsTerminal;

    let device_id = resolve_device_id(client, device_id)?;

    // Detail first: an incoming request must be shown and confirmed, never
    // accepted blind (POSTing /pair while a request is pending IS the accept).
    let detail_body = client.get(&device_path(&device_id))?;
    let detail = envelope_data(&detail_body)?;

    if detail.get("pair_state").and_then(|v| v.as_str()) == Some("requested_by_peer") {
        if !json {
            writeln!(
                out,
                "{}",
                tr!("Incoming pairing request from {device_id}.", device_id)
            )?;
            match detail.get("verification_key").and_then(|v| v.as_str()) {
                Some(sas) => {
                    writeln!(out, "\n{}\n", tr!("Verification key (SAS): {sas}", sas))?;
                    writeln!(
                        out,
                        "{}",
                        tr!("Compare this code with the one shown on your phone.")
                    )?;
                }
                None => {
                    writeln!(
                        out,
                        "{}",
                        tr!("Verification key unavailable — compare on the phone side.")
                    )?;
                }
            }
        }

        if !yes {
            if json {
                return Err(CliError::Api(
                    tr!(
                        "an incoming pairing request is pending; --json cannot prompt \
                         for confirmation — compare the verification key (it is on the \
                         device record) and re-run with --yes"
                    )
                    .to_string(),
                ));
            }
            if !std::io::stdin().is_terminal() {
                return Err(CliError::Api(
                    tr!("an incoming pairing request is pending; re-run with --yes \
                         to accept it non-interactively")
                    .to_string(),
                ));
            }
            write!(out, "{} [y/N] ", tr!("Accept pairing?"))?;
            out.flush()?;
            let mut answer = String::new();
            std::io::stdin()
                .read_line(&mut answer)
                .map_err(|e| CliError::Api(format!("failed to read confirmation: {e}")))?;
            let answer = answer.trim().to_ascii_lowercase();
            if answer != "y" && answer != "yes" {
                return cmd_cancel_pairing(client, &device_id, json, out);
            }
        }

        // The confirmation is unbounded but the request is not: it expires
        // after ~25s. Re-read the device before accepting, because POSTing
        // /pair with no request pending does NOT fail — it starts a new
        // OUTGOING pairing, which would both report false success and put an
        // unexpected request on the phone. Re-reading also catches the phone
        // re-sending during the prompt: that is a different request with a
        // different key, and accepting it would pair on a key the user never
        // compared.
        let recheck_body = client.get(&device_path(&device_id))?;
        let recheck = envelope_data(&recheck_body)?;
        if recheck.get("pair_state").and_then(|v| v.as_str()) != Some("requested_by_peer") {
            return Err(CliError::Api(tr!(
                "the pairing request from {device_id} is no longer pending — its \
                 ~25s window closed; ask the phone to send it again, then re-run",
                device_id
            )));
        }
        let shown_key = detail.get("verification_key").and_then(|v| v.as_str());
        let current_key = recheck.get("verification_key").and_then(|v| v.as_str());
        if shown_key != current_key {
            return Err(CliError::Api(
                tr!(
                    "the pending request changed while awaiting confirmation: its \
                     verification key no longer matches the one displayed. Re-run \
                     and compare the new key before accepting."
                )
                .to_string(),
            ));
        }

        let body = client.post_empty(&format!("{}/pair", device_path(&device_id)))?;
        let data = envelope_data(&body)?;
        let status = data
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        if status != "paired" {
            return Err(CliError::Api(tr!(
                "the accept did not complete the pairing — the daemon reported \
                 '{status}'. The request most likely expired and an outgoing \
                 pairing was started instead; check the phone, and run \
                 `rust-connect unpair {device_id}` if it shows an unexpected request.",
                status,
                device_id
            )));
        }
        if json {
            writeln!(out, "{body}")?;
        } else {
            writeln!(out, "{}", tr!("Paired with {device_id}.", device_id))?;
        }
        return Ok(());
    }

    // No incoming request pending: daemon-initiated pairing (existing flow).
    let body = client.post_empty(&format!("{}/pair", device_path(&device_id)))?;
    let data = envelope_data(&body)?;

    // Accepting the phone's incoming request completes immediately.
    if data.get("status").and_then(|v| v.as_str()) == Some("paired") {
        if json {
            writeln!(out, "{body}")?;
        } else {
            writeln!(out, "{}", tr!("Paired with {device_id}.", device_id))?;
        }
        return Ok(());
    }

    // Daemon-initiated: surface the SAS and wait for the phone to accept.
    let detail_body = client.get(&device_path(&device_id))?;
    let detail = envelope_data(&detail_body)?;

    if !json {
        writeln!(
            out,
            "{}",
            tr!("Pairing request sent to {device_id}.", device_id)
        )?;
        if let Some(sas) = detail.get("verification_key").and_then(|v| v.as_str()) {
            writeln!(out, "\n{}\n", tr!("Verification key (SAS): {sas}", sas))?;
            writeln!(
                out,
                "{}",
                tr!("Compare this code with the one shown on your phone.")
            )?;
        }
        writeln!(
            out,
            "{}",
            tr!(
                "On Android the pairing request arrives as a silent notification — \
                 check the notification shade."
            )
        )?;
        writeln!(
            out,
            "{}",
            tr!(
                "Waiting for pairing to complete (up to {seconds}s)...",
                seconds = PAIR_TIMEOUT.as_secs()
            )
        )?;
        out.flush()?;
    }

    let detail_body = wait_until_paired(client, &device_id, detail_body, PAIR_TIMEOUT)?;
    if json {
        writeln!(out, "{detail_body}")?;
    } else {
        writeln!(out, "{}", tr!("Paired with {device_id}.", device_id))?;
    }
    Ok(())
}

fn cmd_cancel_pairing(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let body = client.delete(&format!("{}/pair", device_path(&device_id)))?;
    if json {
        writeln!(out, "{body}")?;
    } else {
        writeln!(
            out,
            "{}",
            tr!("No longer pairing with {device_id}.", device_id)
        )?;
    }
    Ok(())
}

fn cmd_encryption(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let body = client.get(&format!("{}/encryption", device_path(&device_id)))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let data = envelope_data(&body)?;
    let text = |name: &str| data.get(name).and_then(|v| v.as_str());
    let key = text("verification_key").unwrap_or(tr!("not kept; pair again to see it"));
    let mut lines = vec![(tr!("Verification key:"), key.to_string())];
    for (label, name) in [
        (tr!("This computer:"), "own_fingerprint"),
        (tr!("The device:"), "device_fingerprint"),
    ] {
        let Some(fingerprint) = text(name) else {
            return Err(CliError::Api(format!("daemon reply has no \"{name}\"")));
        };
        lines.push((label, output::fingerprint(fingerprint)));
    }
    if let Some(version) = data.get("protocol_version") {
        lines.push((tr!("Protocol version:"), version.to_string()));
    }
    let longest = lines.iter().map(|(label, _)| output::width(label)).max();
    let width = longest.unwrap_or(0) + 3;
    for (label, text) in lines {
        writeln!(out, "{}{text}", output::padded(label, width))?;
    }
    Ok(())
}

/// Why the device's last pairing came to nothing, in words.
fn pairing_failure(device: &serde_json::Value) -> Option<String> {
    let reason = device.get("pairing_failure")?.as_str()?;
    let reason = match reason {
        "timed_out" => tr!("nobody answered in time"),
        "cancelled_there" => tr!("the device refused, or took its request back"),
        "cancelled_here" => tr!("it was cancelled on this computer"),
        "clocks_differ" => {
            tr!("the device's clock and this computer's are more than half an hour apart")
        }
        "not_reachable" => tr!("the device could not be reached"),
        other => other,
    };
    Some(tr!("not paired: {reason}", reason))
}

/// Poll the device until it is paired or the pairing failed, for at most
/// `limit`, a poll that gets no answer included. Returns the device as last
/// read.
fn wait_until_paired(
    client: &ApiClient,
    device_id: &str,
    mut detail_body: String,
    limit: Duration,
) -> Result<String, CliError> {
    let deadline = Instant::now() + limit;
    let timed_out = || {
        CliError::Api(tr!(
            "pairing timed out after {seconds}s — the phone's pairing window \
             closes after ~30s; run `rust-connect pair {device_id}` again to retry",
            seconds = limit.as_secs(),
            device_id
        ))
    };
    loop {
        let detail = envelope_data(&detail_body)?;
        if is_paired(&detail) {
            return Ok(detail_body);
        }
        if let Some(failure) = pairing_failure(&detail) {
            return Err(CliError::Api(failure));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(PAIR_POLL_INTERVAL.min(left));
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timed_out());
        }
        detail_body = client
            .get_within(&device_path(device_id), left)
            .map_err(|e| {
                if Instant::now() >= deadline {
                    timed_out()
                } else {
                    e
                }
            })?;
    }
}

/// A device counts as paired only once the pairing store stamped
/// `paired_at`. The record's `state` is CONNECTION state — an unpaired
/// phone sits at "connected" for as long as the link is up, so it must
/// not count here (the pair watch would report success instantly).
fn is_paired(device: &serde_json::Value) -> bool {
    device.get("paired_at").is_some_and(|v| !v.is_null())
}

fn cmd_unpair(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let body = client.delete(&format!("{}/unpair", device_path(&device_id)))?;
    if json {
        writeln!(out, "{body}")?;
    } else {
        writeln!(out, "{}", tr!("Unpaired {device_id}.", device_id))?;
    }
    Ok(())
}

fn cmd_ping(
    client: &ApiClient,
    device_id: &str,
    message: Option<&str>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let ping = match message {
        Some(message) => json!({ "device_id": device_id, "message": message }),
        None => json!({ "device_id": device_id }),
    };
    let body = client.post_json("/api/v1/ping", &ping)?;
    if json {
        writeln!(out, "{body}")?;
    } else {
        writeln!(out, "{}", tr!("Ping sent to {device_id}.", device_id))?;
    }
    Ok(())
}

fn cmd_ring(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let body = client.post_empty(&format!("{}/findmyphone", device_path(&device_id)))?;
    if json {
        writeln!(out, "{body}")?;
    } else {
        writeln!(out, "{}", tr!("Asked {device_id} to ring.", device_id))?;
    }
    Ok(())
}

/// One plugin switch as the daemon reports it. `None` when a field the
/// row is made of is missing: a row without an on/off state must not be
/// printed as if it had one.
fn plugin_switch_row(value: &serde_json::Value) -> Result<output::PluginSwitchRow, CliError> {
    let field = |key: &str| value.get(key).and_then(|v| v.as_str());
    let enabled = value.get("enabled").and_then(|v| v.as_bool());
    match (field("name"), enabled, field("source")) {
        (Some(name), Some(enabled), Some(source)) => Ok(output::PluginSwitchRow {
            name: name.to_string(),
            enabled,
            source: source.to_string(),
        }),
        _ => Err(CliError::Api(MALFORMED_PLUGIN_SWITCH.to_string())),
    }
}

/// `plugins <device>`: one `NAME  ON/OFF  SOURCE` line per plugin the
/// daemon has registered, as it stands for that device.
fn cmd_plugins(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let body = client.get(&format!("{}/plugins", device_path(&device_id)))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let data = envelope_data(&body)?;
    let rows = data
        .get("plugins")
        .and_then(|plugins| plugins.as_array())
        .ok_or_else(|| CliError::Api(NO_PLUGINS_LIST.to_string()))?;
    // Read every row before printing any: a malformed one must not leave a
    // half-printed list behind.
    let rows: Vec<output::PluginSwitchRow> = rows
        .iter()
        .map(plugin_switch_row)
        .collect::<Result<_, _>>()?;
    for row in &rows {
        write!(out, "{}", output::render_plugin_switch_row(row))?;
    }
    Ok(())
}

/// `plugin <device> <name> on|off`: turn one plugin on or off for the
/// device and print the row the daemon answers with.
fn cmd_plugin(
    client: &ApiClient,
    device_id: &str,
    name: &str,
    enabled: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!(
        "{}/plugins/{}",
        device_path(&device_id),
        client::percent_encode(name)
    );
    let body = client.put_json(&path, &json!({ "enabled": enabled }))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let row = plugin_switch_row(&envelope_data(&body)?)?;
    write!(out, "{}", output::render_plugin_switch_row(&row))?;
    Ok(())
}

/// `settings <device>`: make the change, if there is one, and print the
/// settings the daemon answers with.
fn cmd_settings(
    client: &ApiClient,
    device_id: &str,
    change: &DeviceSettingsChange,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/settings", device_path(&device_id));
    let change = json!(change);
    let body = if change == json!({}) {
        client.get(&path)?
    } else {
        client.put_json(&path, &change)?
    };
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let data = envelope_data(&body)?;
    let settings = data
        .as_object()
        .ok_or_else(|| CliError::Api("daemon reply has no device settings".to_string()))?;
    // Named as the options that change them.
    for (name, value) in settings {
        let value = match (value, name.as_str()) {
            (serde_json::Value::Bool(on), _) => if *on { "on" } else { "off" }.to_string(),
            (serde_json::Value::String(text), _) => text.clone(),
            (serde_json::Value::Null, "receive_folder") => "Downloads".to_string(),
            (serde_json::Value::Null, _) => tr!("default").to_string(),
            (serde_json::Value::Object(apps), "notify_apps") => {
                tr!(
                    "{count} set apart (see `rust-connect notify-apps`)",
                    count = apps.len()
                )
            }
            (serde_json::Value::Object(commands), "commands") => {
                tr!(
                    "{count} (see `rust-connect commands`)",
                    count = commands.len()
                )
            }
            (other, _) => other.to_string(),
        };
        writeln!(out, "{}  {value}", name.replace('_', "-"))?;
    }
    Ok(())
}

/// `notify-apps <device> [app]`: make the change, if there is one, and print
/// every application that has notified here.
fn cmd_notify_apps(
    client: &ApiClient,
    device_id: &str,
    app: Option<&str>,
    change: &NotifyAppChange,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/settings", device_path(&device_id));
    if let Some(app) = app {
        client.put_json(&path, &json!({ "notify_apps": { app: change } }))?;
    }
    let body = client.get(&format!("{path}/notify-apps"))?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let data = envelope_data(&body)?;
    let apps = data["apps"]
        .as_array()
        .ok_or_else(|| CliError::Api("daemon reply has no applications".to_string()))?;
    if apps.is_empty() {
        writeln!(
            out,
            "{}",
            tr!("No application has shown a notification here yet")
        )?;
    }
    for app in apps {
        let on = if app["send"] == false { "off" } else { "on" };
        // Other programs chose the name; it must not steer the terminal.
        let name = app["name"].as_str().unwrap_or_default();
        let name = output::one_line(name);
        match app["except"].as_str() {
            Some(except) => {
                let except = format!("{except:?}");
                let app = tr!("{name}  except {except}", name, except);
                writeln!(out, "{on:<3}  {app}")?
            }
            None => writeln!(out, "{on:<3}  {name}")?,
        }
    }
    Ok(())
}

/// `commands <device> [add|remove]`: make the change, if there is one, and
/// print what the device can run here.
fn cmd_commands(
    client: &ApiClient,
    device_id: &str,
    change: Option<&CommandsChange>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/settings", device_path(&device_id));
    let list = || client.get(&format!("{path}/commands"));
    let listed = |body: &str, field: &str| -> Result<Vec<serde_json::Value>, CliError> {
        envelope_data(body)?[field]
            .as_array()
            .cloned()
            .ok_or_else(|| CliError::Api(format!("daemon reply has no {field}")))
    };
    if let Some(change) = change {
        let before = list()?;
        // One from the config file can be covered, not removed, and one that
        // is not there is a slip of the key.
        let has = |key: &str| -> Result<(), CliError> {
            let commands = listed(&before, "commands")?;
            match commands.iter().find(|c| c["key"] == key) {
                Some(c) if c["shared"] == true => Err(CliError::Usage(tr!(
                    "{key} is in the config file, for every device: change it there",
                    key
                ))),
                Some(_) => Ok(()),
                None => Err(CliError::Usage(tr!("there is no command {key}", key))),
            }
        };
        let (key, entry) = match change {
            CommandsChange::Remove { key } => {
                has(key)?;
                (key.clone(), serde_json::Value::Null)
            }
            CommandsChange::Add { name, command, key } => {
                let ready_made = listed(&before, "ready_made")?;
                let (name, command) = match command {
                    Some(command) => (json!(name), json!(command)),
                    None => ready_made
                        .iter()
                        .find(|r| {
                            let ready = r["name"].as_str().unwrap_or_default();
                            ready.eq_ignore_ascii_case(name)
                        })
                        .map(|r| (r["name"].clone(), r["command"].clone()))
                        .ok_or_else(|| {
                            CliError::Usage(tr!("'{name}' needs a command to run", name))
                        })?,
                };
                let key = match key {
                    Some(key) => {
                        has(key)?;
                        key.clone()
                    }
                    None => uuid::Uuid::new_v4().to_string(),
                };
                (key, json!({ "name": name, "command": command }))
            }
        };
        client.put_json(&path, &json!({ "commands": { key: entry } }))?;
    }
    let body = list()?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let commands = listed(&body, "commands")?;
    if commands.is_empty() {
        writeln!(out, "{}", tr!("None yet"))?;
    }
    for command in commands {
        let text = |field: &str| command[field].as_str().unwrap_or_default();
        let shared = if command["shared"] == true {
            format!("  {}", tr!("(from the config file)"))
        } else {
            String::new()
        };
        writeln!(
            out,
            "{}  {}: {}{shared}",
            text("key"),
            text("name"),
            text("command")
        )?;
    }
    Ok(())
}

fn cmd_clipboard(
    client: &ApiClient,
    action: Option<&ClipboardAction>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match action {
        None | Some(ClipboardAction::Get) => {
            let body = client.get("/api/v1/clipboard")?;
            if json {
                writeln!(out, "{body}")?;
            } else {
                let data = envelope_data(&body)?;
                let content = data["content"]
                    .as_str()
                    .or_else(|| data["filename"].as_str())
                    .unwrap_or_default();
                writeln!(out, "{content}")?;
            }
        }
        Some(ClipboardAction::Set { text }) => {
            let body = client.post_json("/api/v1/clipboard", &json!({ "content": text }))?;
            if json {
                writeln!(out, "{body}")?;
            } else {
                // The count is the whole point of the line; a reply
                // without it must not be reported as "sent to 0 devices".
                let devices = envelope_data(&body)?
                    .get("devices")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| CliError::Api(NO_DEVICES_COUNT.to_string()))?;
                writeln!(
                    out,
                    "{}",
                    tr!("Clipboard sent to {devices} device(s).", devices)
                )?;
            }
        }
        Some(ClipboardAction::Send { device_id, text }) => {
            let device_id = resolve_device_id(client, device_id)?;
            let path = format!("{}/clipboard", device_path(&device_id));
            let wanted = json!({ "content": text });
            let body = client.post_json_within(&path, &wanted, None)?;
            if json {
                writeln!(out, "{body}")?;
            } else {
                envelope_data(&body)?;
                writeln!(out, "{}", tr!("Clipboard sent to {device_id}.", device_id))?;
            }
        }
        Some(ClipboardAction::Take { device_id }) => {
            let device_id = resolve_device_id(client, device_id)?;
            let path = format!("{}/clipboard/take", device_path(&device_id));
            let body = client.post_json(&path, &json!({}))?;
            let taken = envelope_data(&body)?;
            if json {
                writeln!(out, "{body}")?;
            } else {
                writeln!(out, "{}", taken["content"].as_str().unwrap_or_default())?;
            }
            if taken["on_clipboard"] != true {
                let why = tr!("this computer has no clipboard to put it on");
                return Err(CliError::Api(why.to_string()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    /// 192.0.2.0/24 is for documentation (RFC 5737).
    #[test]
    fn what_a_browser_starts_asks_no_other_computer() {
        use clap::Parser as _;
        let asks = |url: &str, command: &str| {
            let words = ["rust-connect", "--api-key", "k", "--api-url", url, command];
            client_for(&Cli::parse_from(words)).is_ok()
        };
        assert!(asks("http://127.0.0.1:9090", "browser-host"));
        assert!(asks("http://[::1]:9090", "browser-host"));
        assert!(!asks("http://192.0.2.1:9090", "browser-host"));
        // Whoever names another one means it.
        assert!(asks("http://192.0.2.1:9090", "status"));
    }

    /// The wait for the phone ends when it says it does, also when the
    /// daemon takes a request and then says nothing.
    #[test]
    fn test_pair_wait_ends_on_time_when_a_poll_gets_no_answer() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let client = ApiClient::new(ClientConfig {
            base_url: format!("http://{}", silent.local_addr().expect("address")),
            api_key: "key".to_string(),
        });
        let unpaired = r#"{"data":{"pair_state":"requested"}}"#.to_string();
        let limit = PAIR_POLL_INTERVAL + Duration::from_secs(1);
        let started = Instant::now();
        let err =
            wait_until_paired(&client, "phone", unpaired.clone(), limit).expect_err("no answer");
        assert!(
            started.elapsed() < limit + Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(err.to_string().contains("pairing timed out"), "{err}");

        // Less time left than one pause between polls.
        let started = Instant::now();
        wait_until_paired(&client, "phone", unpaired, Duration::from_millis(50))
            .expect_err("no time");
        assert!(started.elapsed() < PAIR_POLL_INTERVAL);
    }

    #[test]
    fn test_envelope_data_unwraps_and_passes_through() {
        let enveloped = r#"{"status":"ok","data":{"total":2},"metadata":{}}"#;
        assert_eq!(
            envelope_data(enveloped).expect("parse"),
            json!({"total": 2})
        );

        let bare = r#"{"status":"ok","uptime_seconds":5}"#;
        assert_eq!(
            envelope_data(bare).expect("parse"),
            json!({"status": "ok", "uptime_seconds": 5})
        );

        assert!(envelope_data("not json").is_err());
    }

    fn nameless(ids: &[&str]) -> Vec<(String, String)> {
        ids.iter()
            .map(|id| (id.to_string(), String::new()))
            .collect()
    }

    /// A name in any case is enough, but for two devices that share it.
    #[test]
    fn test_match_device_id_by_name() {
        let device = |id: &str, name: &str| (id.to_string(), name.to_string());
        let devices = [
            device("abc1", "Pixel 8"),
            device("abc2", "Desk"),
            device("ddd", "desk"),
            device("eee", "abc2"),
            device("fff", "ddde"),
        ];
        let wanted = |name: &str| match_device_id(&devices, name).map_err(|e| e.to_string());
        assert_eq!(wanted("pixel 8").expect("by name"), "abc1");
        assert_eq!(wanted("abc2").expect("the id first"), "abc2");
        assert_eq!(wanted("ddde").expect("by name"), "fff");
        let two = wanted("Desk").expect_err("two");
        assert!(two.contains("abc2, ddd"), "{two}");
        assert!(wanted("pixel").is_err(), "a part of a name");
    }

    #[test]
    fn test_match_one() {
        let names = ["0|app|1", "0|app|12", "Spotify", "VLC", "VLC [2]"];
        let one = |wanted: &str| match_one(names.into_iter(), wanted).ok();
        assert_eq!(
            one("0|app|1"),
            Some("0|app|1"),
            "also when it starts another"
        );
        assert_eq!(one("|12"), Some("0|app|12"));
        assert_eq!(one("spot"), Some("Spotify"));
        assert_eq!(one("vlc"), Some("VLC"), "the whole name in another case");
        let twice = match_one(["VLC", "vlc"].into_iter(), "Vlc").map_err(|e| e.to_string());
        let twice = twice.expect_err("which one?");
        assert!(twice.contains("matches more than one"), "{twice}");
        assert_eq!(one("app"), None);
        assert_eq!(one(" "), None);
        assert_eq!(one("x"), None);
    }

    #[test]
    fn test_match_device_id_exact_match_wins() {
        let ids = nameless(&["abcdef1234567890", "abcdef9999999999"]);
        // An exact full ID resolves even when it prefixes another ID.
        assert_eq!(
            match_device_id(&ids, "abcdef1234567890").expect("exact match"),
            "abcdef1234567890"
        );
    }

    #[test]
    fn test_match_device_id_unique_prefix() {
        let ids = nameless(&["0123456789abcdef0123456789abcdef", "f00d00baa1"]);
        assert_eq!(
            match_device_id(&ids, "01234567").expect("unique prefix"),
            "0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn test_match_device_id_ambiguous_prefix_lists_candidates() {
        let ids = nameless(&["abcdef1234567890", "abcdef9999999999", "f00d00baa1"]);
        let err = match_device_id(&ids, "abcdef").expect_err("ambiguous prefix");
        let msg = err.to_string();
        assert!(msg.contains("ambiguous"), "{msg}");
        assert!(msg.contains("abcdef1234567890"), "{msg}");
        assert!(msg.contains("abcdef9999999999"), "{msg}");
        assert!(!msg.contains("f00d00baa1"), "{msg}");
    }

    #[test]
    fn test_match_device_id_no_match() {
        let ids = nameless(&["0123456789abcdef0123456789abcdef"]);
        let err = match_device_id(&ids, "zzzz").expect_err("no match");
        assert!(err.to_string().contains("no device matches 'zzzz'"));
        assert!(match_device_id(&[], "anything").is_err());
    }

    #[test]
    fn test_is_paired() {
        assert!(is_paired(&json!({"paired_at": "2026-07-30T12:00:00Z"})));
        // `state` is connection state: an unpaired phone sits at
        // "connected" — it must NOT count as paired.
        assert!(!is_paired(&json!({"state": "connected"})));
        assert!(!is_paired(&json!({"state": "paired"})));
        assert!(!is_paired(&json!({"state": "pairing", "paired_at": null})));
        assert!(!is_paired(&json!({"state": "discovered"})));
    }

    /// An empty device argument (after trimming) is refused before any
    /// prefix match: "" is a prefix of every id.
    #[test]
    fn test_match_device_id_refuses_an_empty_argument() {
        let ids = nameless(&["abcdef1234567890"]);
        for empty in ["", "   ", "\t"] {
            let err = match_device_id(&ids, empty).expect_err("empty argument");
            assert!(
                matches!(&err, CliError::Usage(message) if message.contains("required")),
                "{empty:?}: {err:?}"
            );
        }
    }
}
