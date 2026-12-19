//! Every command and every setting is in the documentation, and what the
//! documentation points to is there.

use clap::CommandFactory;
use rust_connect::cli::Cli;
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

#[test]
fn every_command_is_in_the_command_line_page() {
    let page = read("docs/cli.md");
    let missing: Vec<_> = Cli::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(|c| c.get_name().to_string())
        // `unlock` is shown on the line of `lock`.
        .filter(|name| name != "unlock" && !has_word(&page, &format!("rust-connect {name}")))
        .collect();
    assert!(missing.is_empty(), "not in docs/cli.md: {missing:?}");
}

#[test]
fn every_setting_of_a_device_is_in_the_configuration_page() {
    let cli = Cli::command();
    let of_every_command: HashSet<_> = cli.get_arguments().map(|a| a.get_id().clone()).collect();
    let settings = cli.find_subcommand("settings").expect("settings");
    let page = read("docs/configuration.md");
    let flags: Vec<_> = settings
        .get_arguments()
        .filter(|a| !of_every_command.contains(a.get_id()))
        .filter_map(|a| a.get_long())
        .map(|long| format!("--{long}"))
        .collect();
    assert!(flags.len() > 20, "the settings were not found: {flags:?}");
    let missing: Vec<_> = flags.iter().filter(|f| !has_word(&page, f)).collect();
    assert!(
        missing.is_empty(),
        "not in docs/configuration.md: {missing:?}"
    );
}

#[test]
fn every_key_of_the_config_file_is_in_the_configuration_page() {
    let page = read("docs/configuration.md");
    let defaults =
        toml::Value::try_from(rust_connect::config::settings::AppSettings::default()).unwrap();
    let keys = defaults.as_table().expect("a table");
    assert!(keys.len() > 10, "the keys were not found: {keys:?}");
    let missing: Vec<_> = keys.keys().filter(|k| !has_word(&page, k)).collect();
    assert!(
        missing.is_empty(),
        "not in docs/configuration.md: {missing:?}"
    );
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
