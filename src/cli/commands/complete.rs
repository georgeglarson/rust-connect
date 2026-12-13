//! Completing a command line
//!
//! Single Responsibility: what can stand where the cursor is, read from the
//! commands themselves. The shells ask through `rust-connect complete`; the
//! scripts that make them ask are in `packaging/completions`.

use std::io::Write;
use std::time::Duration;

use clap::{Arg, CommandFactory};

use super::{envelope_data, output};
use crate::cli::client::{ApiClient, ClientConfig};
use crate::cli::{Cli, CliError, Shell};

/// Somebody is waiting with a finger on the key.
const WAIT: Duration = Duration::from_secs(1);

/// The script a shell reads to ask us.
pub(super) fn script(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => include_str!("../../../packaging/completions/rust-connect.bash"),
        Shell::Zsh => include_str!("../../../packaging/completions/_rust-connect"),
        Shell::Fish => include_str!("../../../packaging/completions/rust-connect.fish"),
    }
}

/// Print what `words` can go on with, one for each line, a tab before what
/// it is. The last word is the one being written. Nothing means: a file, or
/// something only the user knows.
pub(super) fn complete(cli: &Cli, words: &[String], out: &mut impl Write) -> Result<(), CliError> {
    let (last, before) = match words.split_last() {
        Some((last, before)) => (last.as_str(), before),
        None => ("", words),
    };
    for (offer, about) in offers(before, last, || devices(cli)) {
        if offer.starts_with(last) {
            writeln!(out, "{offer}\t{about}")?;
        }
    }
    Ok(())
}

type Offers = Vec<(String, String)>;

fn offers(before: &[String], last: &str, devices: impl Fn() -> Offers) -> Offers {
    let mut root = Cli::command();
    root.build();
    let mut command = &root;
    let mut given = 0;
    // The option whose value comes next.
    let mut open: Option<&Arg> = None;
    for word in before {
        if open.take().is_some() {
            continue;
        }
        if word.starts_with('-') {
            let option = command.get_arguments().find(|arg| is(arg, word));
            open = option.filter(|arg| arg.get_action().takes_values());
        } else if let Some(sub) = command.find_subcommand(word) {
            command = sub;
            given = 0;
        } else {
            given += 1;
        }
    }
    if let Some(option) = open {
        return values(option, &devices);
    }
    if last.starts_with('-') {
        let options = command.get_arguments().filter(|arg| !arg.is_hide_set());
        let named = |arg: &Arg| Some((format!("--{}", arg.get_long()?), about(arg.get_help())));
        return options.filter_map(named).collect();
    }
    let subcommands = command.get_subcommands().filter(|sub| !sub.is_hide_set());
    let mut offers: Offers = subcommands
        .map(|sub| (sub.get_name().to_string(), about(sub.get_about())))
        .collect();
    let next = command.get_positionals().nth(given);
    // The last one may take several.
    let next = next.or_else(|| {
        let last = command.get_positionals().last()?;
        last.get_action().takes_values().then_some(last)
    });
    if let Some(arg) = next {
        offers.extend(values(arg, &devices));
    }
    offers
}

fn is(arg: &Arg, word: &str) -> bool {
    let long = word.strip_prefix("--");
    let short = word.strip_prefix('-').and_then(|name| name.chars().next());
    match long {
        // `--name=value` is whole.
        Some(long) => arg.get_long() == Some(long),
        None => word.len() == 2 && arg.get_short() == short,
    }
}

fn about(text: Option<&clap::builder::StyledStr>) -> String {
    let text = text.map(ToString::to_string).unwrap_or_default();
    text.lines().next().unwrap_or_default().to_string()
}

fn values(arg: &Arg, devices: &impl Fn() -> Offers) -> Offers {
    if arg.get_id() == "device_id" {
        return devices();
    }
    let values = arg.get_possible_values();
    let shown = values.iter().filter(|value| !value.is_hide_set());
    shown
        .map(|value| (value.get_name().to_string(), about(value.get_help())))
        .collect()
}

/// The devices, none if the daemon does not answer.
fn devices(cli: &Cli) -> Offers {
    let Ok(opts) = cli.resolve_client_opts() else {
        return Vec::new();
    };
    let client = ApiClient::new(ClientConfig {
        base_url: opts.api_url,
        api_key: opts.api_key,
    });
    let body = client.get_within("/api/v1/devices?limit=100", WAIT);
    let data = body.and_then(|body| envelope_data(&body));
    let list = data
        .ok()
        .and_then(|data| data["devices"].as_array().cloned());
    named(&list.unwrap_or_default())
}

/// Each by its name where that is one plain word, else by its id.
fn named(devices: &[serde_json::Value]) -> Offers {
    let text = |device: &serde_json::Value, key: &str| {
        output::one_line(device[key].as_str().unwrap_or_default())
    };
    let names: Vec<String> = devices.iter().map(|d| text(d, "name")).collect();
    let offer = |device: &serde_json::Value| {
        let (id, name) = (text(device, "id"), text(device, "name"));
        let plain = |c: char| c.is_alphanumeric() || "-_.".contains(c);
        let same = names.iter().filter(|n| n.eq_ignore_ascii_case(&name));
        if name.starts_with(char::is_alphanumeric) && name.chars().all(plain) && same.count() == 1 {
            (name, text(device, "state"))
        } else {
            (id, name)
        }
    };
    devices.iter().map(offer).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: &str) -> Vec<String> {
        let words: Vec<String> = line.split(' ').map(str::to_string).collect();
        let (last, before) = words.split_last().expect("one");
        let devices = || vec![("Pixel".to_string(), "connected".to_string())];
        let offers = offers(before, last, devices).into_iter();
        offers
            .map(|(offer, _)| offer)
            .filter(|offer| offer.starts_with(last))
            .collect()
    }

    #[test]
    fn commands_options_devices_and_values_are_offered() {
        assert_eq!(at("pl"), ["plugins", "plugin"]);
        assert!(!at("").contains(&"remember-files".to_string()), "hidden");
        assert_eq!(at("ping "), ["Pixel"]);
        assert_eq!(at("--api-url x --json ping P"), ["Pixel"]);
        assert_eq!(at("pair --yes "), ["Pixel"]);
        assert_eq!(at("pair Pixel --c"), ["--cancel", "--config"]);
        assert_eq!(at("plugin Pixel battery o"), ["on", "off"]);
        assert_eq!(at("computer --visible "), ["on", "off"]);
        assert_eq!(at("messages Pixel s"), ["show", "send", "save"]);
        assert_eq!(at("completion f"), ["fish"]);
        assert_eq!(at("share Pixel "), [""; 0], "files are the shell's");
        assert_eq!(at("ping Pixel hello "), [""; 0]);
    }

    #[test]
    fn a_device_is_offered_as_one_word() {
        let device = |id: &str, name: &str| serde_json::json!({ "id": id, "name": name, "state": "connected" });
        let all = [
            device("1", "Pixel-8"),
            device("2", "My phone"),
            device("3", "Twin"),
            device("4", "twin"),
            device("5", "$(reboot)"),
            device("6", "--yes"),
        ];
        let offers: Vec<_> = named(&all).into_iter().map(|(offer, _)| offer).collect();
        assert_eq!(offers, ["Pixel-8", "2", "3", "4", "5", "6"]);
    }
}
