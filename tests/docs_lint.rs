//! Every command and every setting is in the documentation, and what the
//! documentation points to is there.

use clap::CommandFactory;
use rust_connect::cli::Cli;
use rust_connect::config::settings::{AppSettings, RuncommandCommand};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Whether `word` is in `text` as a whole: `--call-popup` is not in
/// `--call-popup-time`.
fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let part = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
        !text[..at].ends_with(part) && !text[at + word.len()..].starts_with(part)
    })
}

/// The options of `command` that not every command has.
fn own_options(cli: &clap::Command, command: &clap::Command) -> Vec<String> {
    let of_all: HashSet<_> = cli.get_arguments().map(|a| a.get_id()).collect();
    command
        .get_arguments()
        .filter(|a| !of_all.contains(a.get_id()) && !a.is_hide_set())
        .filter_map(|a| a.get_long())
        .map(|long| format!("--{long}"))
        .collect()
}

/// What the page says about a command: each line that has it, with the
/// indented lines that go on from there.
fn entry(page: &str, command: &str) -> String {
    let mut inside = false;
    page.lines()
        .filter(|line| {
            inside = has_word(line, command) || (inside && line.starts_with(' '));
            inside
        })
        .flat_map(|line| [line, "\n"])
        .collect()
}

#[test]
fn every_command_is_in_the_command_line_page() {
    let page = read("docs/cli.md");
    let cli = Cli::command();
    let mut missing = Vec::new();
    let mut checked = 0;
    for command in cli.get_subcommands().filter(|c| !c.is_hide_set()) {
        let name = command.get_name();
        // `unlock` is in the entry of `lock`.
        let entry = match name {
            "unlock" => entry(&page, "or: unlock"),
            _ => entry(&page, &format!("rust-connect {name}")),
        };
        if entry.is_empty() {
            missing.push(name.to_string());
            continue;
        }
        // The settings are in docs/configuration.md, see the next test.
        let mut words = match name {
            "settings" => Vec::new(),
            _ => own_options(&cli, command),
        };
        for part in command.get_subcommands().filter(|c| !c.is_hide_set()) {
            words.push(part.get_name().to_string());
            words.extend(own_options(&cli, part));
        }
        checked += words.len();
        words.retain(|word| !has_word(&entry, word));
        missing.extend(words.iter().map(|word| format!("{name} {word}")));
    }
    assert!(checked > 40, "only {checked} options and parts were found");
    assert!(missing.is_empty(), "not in docs/cli.md: {missing:?}");
}

#[test]
fn every_setting_of_a_device_is_in_the_configuration_page() {
    let page = read("docs/configuration.md");
    let cli = Cli::command();
    let mut options = own_options(&cli, cli.find_subcommand("settings").unwrap());
    assert!(
        options.len() > 20,
        "the settings were not found: {options:?}"
    );
    options.retain(|o| !has_word(&page, o));
    assert!(
        options.is_empty(),
        "not in docs/configuration.md: {options:?}"
    );
}

fn keys_of(value: &toml::Value, keys: &mut Vec<String>) {
    match value {
        toml::Value::Table(table) => {
            for (key, value) in table {
                keys.push(key.clone());
                keys_of(value, keys);
            }
        }
        toml::Value::Array(all) => all.iter().for_each(|value| keys_of(value, keys)),
        _ => {}
    }
}

#[test]
fn every_key_of_the_config_file_is_in_the_configuration_page() {
    let page = read("docs/configuration.md");
    let mut settings = AppSettings::default();
    // An empty list would not show the keys of an entry.
    settings.runcommand.commands = vec![RuncommandCommand::default()];
    let mut keys = Vec::new();
    keys_of(&toml::Value::try_from(settings).unwrap(), &mut keys);
    for nested in ["disable", "key", "command"] {
        assert!(keys.iter().any(|k| k == nested), "no {nested} in {keys:?}");
    }
    // As it is set in an example, or as code: `name` is an ordinary word too.
    keys.retain(|k| {
        !page.contains(&format!("`{k}`"))
            && !page.contains(&format!("\n{k} = "))
            && !page.contains(&format!("[{k}]"))
            && !page.contains(&format!(".{k}]"))
    });
    assert!(keys.is_empty(), "not in docs/configuration.md: {keys:?}");
}

/// The name GitHub gives a heading to link to.
fn anchor(heading: &str) -> String {
    heading
        .trim_start_matches('#')
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

fn anchors(text: &str) -> HashSet<String> {
    let mut in_code = false;
    text.lines()
        .filter(|line| {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
            }
            !in_code && line.starts_with('#')
        })
        .map(anchor)
        .collect()
}

#[test]
fn every_link_between_the_pages_leads_somewhere() {
    let pages = [
        "README.md",
        "CONTRIBUTING.md",
        "docs/api.md",
        "docs/cli.md",
        "docs/configuration.md",
        "docs/desktop.md",
        "docs/troubleshooting.md",
    ];
    let mut broken = Vec::new();
    let mut checked = 0;
    for page in pages {
        let text = read(page);
        for link in text.split("](").skip(1).filter_map(|s| s.split(')').next()) {
            if link.contains("://") {
                continue;
            }
            checked += 1;
            let (file, heading) = link.split_once('#').unwrap_or((link, ""));
            let target: PathBuf = match file {
                "" => page.into(),
                file => Path::new(page).parent().unwrap().join(file),
            };
            let full = Path::new(env!("CARGO_MANIFEST_DIR")).join(&target);
            let there =
                full.exists() && (heading.is_empty() || anchors(&read(&target)).contains(heading));
            if !there {
                broken.push(format!("{page}: {link}"));
            }
        }
    }
    assert!(checked > 20, "only {checked} links were found");
    assert!(broken.is_empty(), "broken: {broken:#?}");
}
