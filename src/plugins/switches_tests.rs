//! Tests for `src/plugins/switches.rs`.
//!
//! Mechanical sibling of the implementation (the suite is several times the
//! size of the code it pins), the same layout as
//! `src/plugins/peer_value_policy_tests.rs`. Everything here goes through
//! the public API, the way the router, the registry and the connection
//! manager do.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};

use crate::config::settings::PluginsConfig;
use crate::plugins::switches::{PluginSwitches, SwitchSource, DEFAULT_OFF};
use crate::utils::deferred_logs::DeferredLogs;

fn config(enable: &[&str], disable: &[&str]) -> PluginsConfig {
    PluginsConfig {
        enable: enable.iter().map(|s| s.to_string()).collect(),
        disable: disable.iter().map(|s| s.to_string()).collect(),
    }
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("plugin-settings.json")
}

/// Switches with a settings file in a throwaway directory. The TempDir is
/// handed back so it outlives them.
fn persisted(config: &PluginsConfig) -> (PluginSwitches, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let switches = PluginSwitches::new(config, Some(settings_path(dir.path())));
    (switches, dir)
}

fn read_back(dir: &Path, config: &PluginsConfig) -> PluginSwitches {
    PluginSwitches::new(config, Some(settings_path(dir)))
}

/// Build the switches with `plugin` as the only owner of `kdeconnect.x`.
fn one_owner(config: &PluginsConfig, plugin: &str) -> PluginSwitches {
    let switches = PluginSwitches::new(config, None);
    switches.register_outgoing(plugin, &["kdeconnect.x".to_string()]);
    switches
}

/// Build the switches with A and B both owning `kdeconnect.x`.
fn two_owners(config: &PluginsConfig) -> PluginSwitches {
    let switches = PluginSwitches::new(config, None);
    switches.register_outgoing("A", &["kdeconnect.x".to_string()]);
    switches.register_outgoing("B", &["kdeconnect.x".to_string()]);
    switches
}

fn reported_unreadable(logs: &DeferredLogs) -> bool {
    logs.lines()
        .iter()
        .any(|(_, line)| line.contains("plugin_settings_unreadable"))
}

// ---------------------------------------------------------------- defaults

#[test]
fn default_off_plugins_are_off_for_every_device() {
    let switches = PluginSwitches::new(&config(&[], &[]), None);
    for plugin in DEFAULT_OFF {
        assert!(
            !switches.is_enabled(plugin, "d1"),
            "{plugin} is off by default"
        );
        assert!(
            !switches.is_enabled(plugin, "d2"),
            "{plugin} is off by default for every device"
        );
    }
}

#[test]
fn default_off_is_exactly_the_three_kde_plugins() {
    // The set KDE Connect ships with "EnabledByDefault": false, and no
    // others. Order is part of the pin: the constant is read as a list.
    assert_eq!(
        DEFAULT_OFF,
        [
            "screensaver-inhibit",
            "sendnotifications",
            "shareinputdevices"
        ]
    );
}

#[test]
fn every_other_plugin_is_on_by_default() {
    let switches = PluginSwitches::new(&config(&[], &[]), None);
    assert!(switches.is_enabled("battery", "d1"));
    assert!(
        switches.is_enabled("made-up", "d1"),
        "an unknown name is on"
    );
}

#[test]
fn an_untouched_plugin_reports_the_default_source() {
    let switches = PluginSwitches::new(&config(&[], &[]), None);
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
    assert_eq!(
        switches.source("screensaver-inhibit", "d1"),
        SwitchSource::Default
    );
}

// ------------------------------------------------------------------ config

#[test]
fn config_enable_turns_a_default_off_plugin_on() {
    let switches = PluginSwitches::new(&config(&["screensaver-inhibit"], &[]), None);
    assert!(switches.is_enabled("screensaver-inhibit", "d1"));
    assert_eq!(
        switches.source("screensaver-inhibit", "d1"),
        SwitchSource::Config
    );
}

#[test]
fn config_disable_turns_a_plugin_off() {
    let switches = PluginSwitches::new(&config(&[], &["battery"]), None);
    assert!(!switches.is_enabled("battery", "d1"));
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Config);
}

#[test]
fn config_disable_wins_over_enable_for_a_name_in_both() {
    let switches = PluginSwitches::new(&config(&["battery"], &["battery"]), None);
    assert!(!switches.is_enabled("battery", "d1"));
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Config);
}

/// `state` answers what `is_enabled` and `source` answer, for a plugin
/// each of the three sources decides.
#[tokio::test]
async fn state_is_the_enabled_answer_and_where_it_comes_from() {
    let config = config(&["screensaver-inhibit"], &["battery"]);
    let (switches, _dir) = persisted(&config);
    switches.set("d1", "ping", false).await.expect("set");

    assert_eq!(
        switches.state("battery", "d1"),
        (false, SwitchSource::Config),
        "the config list turns it off"
    );
    assert_eq!(
        switches.state("screensaver-inhibit", "d1"),
        (true, SwitchSource::Config),
        "the config list turns a default-off plugin on"
    );
    assert_eq!(
        switches.state("ping", "d1"),
        (false, SwitchSource::Device),
        "the device's own override"
    );
    assert_eq!(
        switches.state("ping", "d2"),
        (true, SwitchSource::Default),
        "another device is on the default"
    );
}

// ----------------------------------------------------- device over config

#[tokio::test]
async fn device_override_beats_config_disable() {
    let config = config(&[], &["battery"]);
    let (switches, _dir) = persisted(&config);

    switches.set("d1", "battery", true).await.expect("set");

    assert!(switches.is_enabled("battery", "d1"));
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Device);
    assert!(!switches.is_enabled("battery", "d2"));
    assert_eq!(switches.source("battery", "d2"), SwitchSource::Config);
}

#[tokio::test]
async fn device_override_beats_config_enable() {
    let config = config(&["screensaver-inhibit"], &[]);
    let (switches, _dir) = persisted(&config);

    switches
        .set("d1", "screensaver-inhibit", false)
        .await
        .expect("set");

    assert!(!switches.is_enabled("screensaver-inhibit", "d1"));
    assert_eq!(
        switches.source("screensaver-inhibit", "d1"),
        SwitchSource::Device
    );
    assert!(switches.is_enabled("screensaver-inhibit", "d2"));
}

#[tokio::test]
async fn a_device_override_beats_the_default() {
    let (switches, _dir) = persisted(&config(&[], &[]));

    switches.set("d1", "battery", false).await.expect("set");
    switches.set("d1", "ping", true).await.expect("set");

    assert!(!switches.is_enabled("battery", "d1"));
    assert!(switches.is_enabled("ping", "d1"));
    assert!(switches.is_enabled("battery", "d2"));
}

#[tokio::test]
async fn an_override_is_recorded_even_when_it_matches_the_default() {
    let (switches, _dir) = persisted(&config(&[], &[]));

    switches.set("d1", "battery", true).await.expect("set");

    assert_eq!(switches.source("battery", "d1"), SwitchSource::Device);
}

#[tokio::test]
async fn an_override_applies_to_a_name_no_plugin_uses() {
    let (switches, _dir) = persisted(&config(&[], &[]));

    switches.set("d1", "made-up", false).await.expect("set");

    assert!(!switches.is_enabled("made-up", "d1"));
    assert_eq!(switches.source("made-up", "d1"), SwitchSource::Device);
}

#[tokio::test]
async fn the_last_set_for_a_device_and_plugin_wins() {
    let (switches, _dir) = persisted(&config(&[], &[]));

    switches.set("d1", "battery", false).await.expect("set");
    switches.set("d1", "battery", true).await.expect("set");

    assert!(switches.is_enabled("battery", "d1"));
}

// ------------------------------------------------------------ persistence

#[tokio::test]
async fn set_is_persisted_and_read_back_by_a_fresh_instance() {
    let config = config(&[], &["battery"]);
    let dir = tempfile::TempDir::new().expect("tempdir");
    PluginSwitches::new(&config, Some(settings_path(dir.path())))
        .set("d1", "battery", true)
        .await
        .expect("set");

    let fresh = read_back(dir.path(), &config);

    assert!(fresh.is_enabled("battery", "d1"));
    assert_eq!(fresh.source("battery", "d1"), SwitchSource::Device);
    assert!(!fresh.is_enabled("battery", "d2"));
}

#[tokio::test]
async fn the_file_holds_the_documented_shape_and_no_temp_file_is_left() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    let switches = PluginSwitches::new(&config(&[], &[]), Some(path.clone()));

    switches.set("d1", "battery", false).await.expect("set");
    switches.set("d2", "ping", true).await.expect("set");

    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("settings file"))
            .expect("settings file is JSON");
    assert_eq!(
        on_disk,
        serde_json::json!({"d1": {"battery": false}, "d2": {"ping": true}}),
        "shape: {{\"<device_id>\": {{\"<plugin>\": true|false}}}}"
    );
    assert!(
        !path.with_file_name("plugin-settings.json.tmp").exists(),
        "the temp file is renamed away"
    );
}

/// The data directory need not be UTF-8. The temp file is built from the
/// path itself, not from its lossy display, so a save under such a
/// directory reaches the settings file.
#[tokio::test]
async fn the_settings_file_can_sit_under_a_directory_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::TempDir::new().expect("tempdir");
    let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"data-\xff"));
    std::fs::create_dir(&odd).expect("a directory whose name is not UTF-8");
    let path = odd.join("plugin-settings.json");
    let switches = PluginSwitches::new(&config(&[], &[]), Some(path));

    switches.set("d1", "battery", false).await.expect("set");

    assert_eq!(
        read_back(&odd, &config(&[], &[])).state("battery", "d1"),
        (false, SwitchSource::Device),
        "the change reached the file under that directory"
    );
    assert!(
        !odd.join("plugin-settings.json.tmp").exists(),
        "no temp file is left"
    );
}

#[test]
fn a_missing_settings_file_starts_empty() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (switches, logs) = DeferredLogs::capture(|| {
        PluginSwitches::new(&config(&[], &[]), Some(settings_path(dir.path())))
    });

    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
    assert!(logs.is_empty(), "a missing file is not worth a warning");
}

#[test]
fn an_invalid_settings_file_starts_empty_without_panicking() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, "{not json").expect("write broken settings");

    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path)));

    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
    assert!(
        reported_unreadable(&logs),
        "the unreadable file must be reported: {:?}",
        logs.lines()
    );
}

#[test]
fn a_file_of_the_wrong_shape_starts_empty() {
    // Valid JSON, wrong types: nothing of it is trusted.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, r#"{"d1": {"battery": "yes"}}"#).expect("write settings");

    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path)));

    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
    assert!(reported_unreadable(&logs), "{:?}", logs.lines());
}

#[test]
fn an_unreadable_settings_file_starts_empty_and_warns() {
    // A directory where the file belongs: reading it fails.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::create_dir_all(&path).expect("make the path a directory");

    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path)));

    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
    assert!(
        reported_unreadable(&logs),
        "the unreadable file must be reported: {:?}",
        logs.lines()
    );
}

#[tokio::test]
async fn a_valid_file_is_loaded_and_nothing_is_reported() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, r#"{"d1": {"battery": false}}"#).expect("write settings");

    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path)));

    assert!(!switches.is_enabled("battery", "d1"));
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Device);
    assert!(logs.is_empty(), "{:?}", logs.lines());
}

#[tokio::test]
async fn forget_device_removes_only_that_device() {
    let config = config(&[], &[]);
    let (switches, dir) = persisted(&config);
    switches.set("d1", "battery", false).await.expect("set");
    switches.set("d2", "battery", false).await.expect("set");

    switches.forget_device("d1").await.expect("forget");

    assert!(switches.is_enabled("battery", "d1"));
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
    assert!(!switches.is_enabled("battery", "d2"));
    assert_eq!(switches.source("battery", "d2"), SwitchSource::Device);

    // And on disk: a fresh instance sees the same.
    let fresh = read_back(dir.path(), &config);
    assert!(fresh.is_enabled("battery", "d1"));
    assert_eq!(fresh.source("battery", "d1"), SwitchSource::Default);
    assert!(!fresh.is_enabled("battery", "d2"));
}

#[tokio::test]
async fn forgetting_a_device_without_overrides_creates_no_file() {
    let config = config(&[], &[]);
    let (switches, dir) = persisted(&config);

    switches.forget_device("d9").await.expect("forget");

    assert!(
        !settings_path(dir.path()).exists(),
        "nothing was removed, so there is nothing to save"
    );
}

#[tokio::test]
async fn set_with_no_persist_path_still_takes_effect() {
    let switches = PluginSwitches::new(&config(&[], &[]), None);

    switches.set("d1", "battery", false).await.expect("set");

    assert!(!switches.is_enabled("battery", "d1"));
}

#[tokio::test]
async fn a_failed_save_reports_the_error_and_keeps_the_switch_unchanged() {
    // The data dir sits under a regular file, so the settings file cannot
    // be written.
    let temp = tempfile::TempDir::new().expect("tempdir");
    let blocker = temp.path().join("not-a-dir");
    std::fs::write(&blocker, "").expect("write blocker");
    let path = blocker.join("data").join("plugin-settings.json");
    let switches = PluginSwitches::new(&config(&[], &[]), Some(path));

    assert!(
        switches.set("d1", "battery", false).await.is_err(),
        "a save that cannot reach the disk is an error"
    );

    assert!(
        switches.is_enabled("battery", "d1"),
        "a change that was not saved is not switched"
    );
    assert_eq!(switches.source("battery", "d1"), SwitchSource::Default);
}

#[tokio::test]
async fn concurrent_sets_on_different_devices_both_survive() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    let switches = std::sync::Arc::new(PluginSwitches::new(&config(&[], &[]), Some(path)));

    let (a, b) = {
        let (left, right) = (switches.clone(), switches.clone());
        tokio::join!(
            left.set("d1", "battery", false),
            right.set("d2", "ping", false)
        )
    };
    a.expect("set d1");
    b.expect("set d2");

    assert!(!switches.is_enabled("battery", "d1"));
    assert!(!switches.is_enabled("ping", "d2"));
    let fresh = read_back(dir.path(), &config(&[], &[]));
    assert!(!fresh.is_enabled("battery", "d1"), "d1 reached the disk");
    assert!(!fresh.is_enabled("ping", "d2"), "d2 reached the disk");
}

// -------------------------------------------------------- outgoing index

#[tokio::test]
async fn blocked_outgoing_names_the_only_owner_when_it_is_off_for_this_device() {
    let (switches, _dir) = persisted(&config(&[], &[]));
    switches.register_outgoing("A", &["kdeconnect.x".to_string()]);
    switches.set("d1", "A", false).await.expect("set");

    assert_eq!(
        switches.blocked_outgoing("d1", "kdeconnect.x").as_deref(),
        Some("A")
    );
    assert_eq!(
        switches.blocked_outgoing("d2", "kdeconnect.x"),
        None,
        "another device's switch is untouched"
    );
}

#[test]
fn blocked_outgoing_is_none_when_any_owner_is_on() {
    // A is off, B is on: one enabled owner is enough to let the type through.
    let switches = two_owners(&config(&[], &["A"]));
    assert_eq!(switches.blocked_outgoing("d1", "kdeconnect.x"), None);

    let switches = two_owners(&config(&[], &["B"]));
    assert_eq!(switches.blocked_outgoing("d1", "kdeconnect.x"), None);
}

#[test]
fn blocked_outgoing_is_none_for_an_unowned_type() {
    let switches = one_owner(&config(&[], &["A"]), "A");
    assert_eq!(switches.blocked_outgoing("d1", "kdeconnect.unowned"), None);
}

#[test]
fn blocked_outgoing_follows_a_config_disable() {
    let switches = one_owner(&config(&[], &["A"]), "A");
    assert_eq!(
        switches.blocked_outgoing("d1", "kdeconnect.x").as_deref(),
        Some("A")
    );
}

#[tokio::test]
async fn blocked_outgoing_lifts_for_a_device_that_turns_the_plugin_back_on() {
    let config = config(&[], &["A"]);
    let (switches, _dir) = persisted(&config);
    switches.register_outgoing("A", &["kdeconnect.x".to_string()]);
    assert_eq!(
        switches.blocked_outgoing("d1", "kdeconnect.x").as_deref(),
        Some("A")
    );

    switches.set("d1", "A", true).await.expect("set");

    assert_eq!(switches.blocked_outgoing("d1", "kdeconnect.x"), None);
}

#[tokio::test]
async fn blocked_outgoing_names_the_first_owner_when_every_owner_is_off() {
    // A is off by config, B by a device override.
    let config = config(&[], &["A"]);
    let (switches, _dir) = persisted(&config);
    switches.register_outgoing("A", &["kdeconnect.x".to_string()]);
    switches.register_outgoing("B", &["kdeconnect.x".to_string()]);
    switches.set("d1", "B", false).await.expect("set");

    assert_eq!(
        switches.blocked_outgoing("d1", "kdeconnect.x").as_deref(),
        Some("A"),
        "registration order decides which owner is named"
    );
}

#[test]
fn register_outgoing_replaces_a_plugins_previous_types() {
    let switches = PluginSwitches::new(&config(&[], &["A"]), None);

    switches.register_outgoing("A", &["kdeconnect.old".to_string()]);
    switches.register_outgoing("A", &["kdeconnect.new".to_string()]);

    assert_eq!(switches.blocked_outgoing("d1", "kdeconnect.old"), None);
    assert_eq!(
        switches.blocked_outgoing("d1", "kdeconnect.new").as_deref(),
        Some("A")
    );
}

#[test]
fn a_default_off_owner_blocks_its_type_and_config_enable_lifts_it() {
    let switches = one_owner(&config(&[], &[]), "sendnotifications");
    assert_eq!(
        switches.blocked_outgoing("d1", "kdeconnect.x").as_deref(),
        Some("sendnotifications")
    );

    let switches = one_owner(&config(&["sendnotifications"], &[]), "sendnotifications");
    assert_eq!(switches.blocked_outgoing("d1", "kdeconnect.x"), None);
}

// --------------------------------------------------------- unknown names

fn unknown(switches: &PluginSwitches) -> Vec<(String, String)> {
    switches
        .unknown_config_names(|name| name == "battery" || name == "ping")
        .into_iter()
        .map(|(list, name)| (list.to_string(), name))
        .collect()
}

#[test]
fn unknown_config_names_lists_the_names_no_plugin_registered() {
    let switches = PluginSwitches::new(&config(&["battery", "bogus"], &["ghost"]), None);

    assert_eq!(
        unknown(&switches),
        vec![
            ("enable".to_string(), "bogus".to_string()),
            ("disable".to_string(), "ghost".to_string()),
        ]
    );
}

#[test]
fn unknown_config_names_are_reported_once_across_both_lists() {
    let switches = PluginSwitches::new(&config(&["both"], &["both"]), None);

    assert_eq!(
        unknown(&switches),
        vec![("enable".to_string(), "both".to_string())]
    );
}

#[test]
fn unknown_config_names_is_empty_when_every_name_is_registered() {
    let switches = PluginSwitches::new(&config(&["battery"], &["ping"]), None);

    assert!(unknown(&switches).is_empty());
}

// ----------------------------------------------------------------- shape

#[test]
fn switch_source_serializes_snake_case() {
    assert_eq!(
        serde_json::to_value(SwitchSource::Device).expect("serialize"),
        serde_json::json!("device")
    );
    assert_eq!(
        serde_json::to_value(SwitchSource::Config).expect("serialize"),
        serde_json::json!("config")
    );
    assert_eq!(
        serde_json::to_value(SwitchSource::Default).expect("serialize"),
        serde_json::json!("default")
    );
}
