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

/// The file a broken settings file was set aside to: the one entry in
/// `dir` whose name is the settings file's with `.bad-<unix nanoseconds>` on
/// it, from the last hour.
fn set_aside_file(dir: &Path) -> PathBuf {
    let mut kept: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read the data directory")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .starts_with("plugin-settings.json.bad-")
            })
        })
        .collect();
    kept.sort();
    assert_eq!(kept.len(), 1, "exactly one set-aside copy: {kept:?}");
    let name = kept[0]
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nanos: u128 = name
        .strip_prefix("plugin-settings.json.bad-")
        .unwrap_or_else(|| panic!("named after the settings file: {kept:?}"))
        .parse()
        .unwrap_or_else(|e: std::num::ParseIntError| panic!("the suffix is unix nanoseconds: {e}"));
    let seconds = u64::try_from(nanos / 1_000_000_000).expect("seconds fit");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past 1970")
        .as_secs();
    assert!(
        seconds.abs_diff(now) < 3600,
        "the suffix is when the file was set aside: {seconds}, now {now}"
    );
    kept.remove(0)
}

/// The warning lines that report an unusable settings file.
fn unreadable_lines(logs: &DeferredLogs) -> Vec<&str> {
    logs.lines()
        .iter()
        .filter(|(_, line)| line.contains("plugin_settings_unreadable"))
        .map(|(_, line)| line.as_str())
        .collect()
}

/// The refusal a save meets while an unreadable file is still in place.
fn save_refused(error: crate::utils::errors::Error) -> bool {
    matches!(
        error,
        crate::utils::errors::Error::Internal(message)
            if message == "plugin-settings.json could not be read; fix it, then restart the daemon"
    )
}

/// Bytes that are not UTF-8 are a broken file, not an unreadable one:
/// set aside like any file that does not parse, and the next change saves.
#[tokio::test]
async fn a_settings_file_that_is_not_utf8_is_set_aside() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, [0xff, 0xfe, 0x00]).expect("write broken settings");

    let (switches, _logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path.clone())));

    assert_eq!(
        std::fs::read(set_aside_file(dir.path())).expect("the set-aside copy"),
        vec![0xff, 0xfe, 0x00]
    );
    switches
        .set("d1", "battery", false)
        .await
        .expect("saving is not refused");
}

/// A settings file that does not parse is kept, not written over at the
/// next change. It is renamed beside itself with everything it held, one
/// warning names both files, the switches start empty, and the next
/// change writes a fresh valid file in its place.
#[tokio::test]
async fn a_broken_settings_file_is_set_aside_and_the_next_change_writes_a_fresh_one() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, "{not json").expect("write broken settings");

    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path.clone())));

    assert!(
        !path.exists(),
        "the broken file is not left where the next save would write over it"
    );
    let kept = set_aside_file(dir.path());
    assert_eq!(
        std::fs::read_to_string(&kept).expect("the set-aside copy"),
        "{not json",
        "everything the broken file held is kept"
    );
    assert_eq!(
        switches.state("battery", "d1"),
        (true, SwitchSource::Default),
        "the switches start empty"
    );
    let lines = unreadable_lines(&logs);
    assert_eq!(lines.len(), 1, "one warning for the one file: {lines:?}");
    assert!(
        lines[0].contains(&format!("path={}", path.display())),
        "it names the file: {lines:?}"
    );
    assert!(
        lines[0].contains(&format!("moved_to={}", kept.display())),
        "and where the file was moved to: {lines:?}"
    );

    switches.set("d1", "battery", false).await.expect("set");

    assert_eq!(
        read_back(dir.path(), &config(&[], &[])).state("battery", "d1"),
        (false, SwitchSource::Device),
        "a fresh valid file is where the broken one was"
    );
    assert_eq!(
        std::fs::read_to_string(&kept).expect("the set-aside copy"),
        "{not json",
        "the later save leaves the set-aside copy as it is"
    );
}

/// A broken file that cannot be moved — its directory is read-only — is
/// left in place, and nothing writes over it: every save is refused, by
/// name, until the daemon restarts. A restart after the directory can be
/// written again sets the file aside, and saving works from then on.
#[tokio::test]
async fn a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart() {
    use crate::utils::test_support::{bypasses_readonly_dir, set_dir_mode};

    if bypasses_readonly_dir() {
        eprintln!("this process writes into a read-only directory; the case is not exercised");
        return;
    }
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, "{not json").expect("write broken settings");
    set_dir_mode(dir.path(), 0o500);
    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path.clone())));
    // The one state the test needs the mode for is over.
    set_dir_mode(dir.path(), 0o700);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file is still there"),
        "{not json",
        "a file that cannot be moved is not lost"
    );
    let lines = unreadable_lines(&logs);
    assert_eq!(lines.len(), 1, "one warning for the one file: {lines:?}");
    assert!(
        lines[0].contains(&format!("path={}", path.display())),
        "it names the file: {lines:?}"
    );
    assert_eq!(
        switches.state("battery", "d1"),
        (true, SwitchSource::Default),
        "the switches start empty"
    );

    // The directory can be written again; the daemon has not restarted.
    assert!(
        save_refused(
            switches
                .set("d1", "battery", false)
                .await
                .expect_err("set is refused")
        ),
        "a save would write over the file"
    );
    assert!(
        save_refused(
            switches
                .forget_device("d1")
                .await
                .expect_err("forget is refused")
        ),
        "forgetting a device is refused too: the file may hold its switches"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file"),
        "{not json",
        "still untouched"
    );

    // A restart.
    let (fresh, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path.clone())));

    assert!(!path.exists(), "now the broken file can be set aside");
    assert_eq!(
        std::fs::read_to_string(set_aside_file(dir.path())).expect("the set-aside copy"),
        "{not json"
    );
    assert_eq!(unreadable_lines(&logs).len(), 1, "{logs:?}");
    fresh.set("d1", "battery", false).await.expect("set");
    assert_eq!(
        read_back(dir.path(), &config(&[], &[])).state("battery", "d1"),
        (false, SwitchSource::Device)
    );
}

/// A settings file that exists but cannot be read — a permission
/// problem, not a broken file — is left where it is, with what it holds:
/// the switches start empty for this run and every save is refused, so
/// nothing writes over it.
#[tokio::test]
async fn an_unreadable_settings_file_is_left_in_place_and_saving_is_refused() {
    use crate::utils::test_support::bypasses_readonly_dir;
    use std::os::unix::fs::PermissionsExt;

    if bypasses_readonly_dir() {
        eprintln!("this process reads any file; the case is not exercised");
        return;
    }
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(dir.path());
    std::fs::write(&path, r#"{"d1":{"battery":false}}"#).expect("write settings");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    let (switches, logs) =
        DeferredLogs::capture(|| PluginSwitches::new(&config(&[], &[]), Some(path.clone())));
    let refused = switches
        .set("d2", "battery", false)
        .await
        .expect_err("set is refused");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod back");

    assert!(save_refused(refused), "a save would write over the file");
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file"),
        r#"{"d1":{"battery":false}}"#,
        "the file stays where it was, with what it held"
    );
    assert!(
        std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|e| e.ok())
            .all(|e| !e.file_name().to_string_lossy().contains(".bad-")),
        "an unreadable file is not set aside"
    );
    assert_eq!(unreadable_lines(&logs).len(), 1, "{logs:?}");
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
    // The data dir is fine and holds no settings file, so loading leaves
    // saving allowed; a directory where the staging file goes makes the
    // save itself fail.
    let temp = tempfile::TempDir::new().expect("tempdir");
    let path = settings_path(temp.path());
    let switches = PluginSwitches::new(&config(&[], &[]), Some(path.clone()));
    std::fs::create_dir(temp.path().join("plugin-settings.json.tmp"))
        .expect("block the staging file");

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

/// A device's switch lock is dropped from the map once no one holds it or
/// waits on it. Every peer that reaches a connect or disconnect hook takes
/// one, including one that fails the handshake, so a map that kept them
/// would grow with every device id anyone on the network sends.
#[tokio::test]
async fn a_device_lock_no_one_holds_is_not_kept() {
    let switches = PluginSwitches::new(&PluginsConfig::default(), None);
    for i in 0..100 {
        drop(switches.begin_transition(&format!("peer{i}")).await);
    }
    drop(switches.begin_transition("one-more").await);
    assert!(
        switches.transition_lock_count() <= 1,
        "{} device locks kept after every holder let go",
        switches.transition_lock_count()
    );
}

/// Dropping unused locks must never hand a second change its own lock
/// while the first change's lock is held or waited on: the two would run
/// at once. The sweep here runs when the holder has let go and the waiter
/// it woke has not run yet, so only the waiter's claim keeps the lock.
#[tokio::test(flavor = "current_thread")]
async fn a_device_lock_someone_waits_on_is_kept() {
    let switches = std::sync::Arc::new(PluginSwitches::new(&PluginsConfig::default(), None));
    let held = switches.begin_transition("phone").await;
    let (got_it, mut waiter_has_it) = tokio::sync::oneshot::channel::<()>();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let waiter = {
        let switches = switches.clone();
        tokio::spawn(async move {
            let _guard = switches.begin_transition("phone").await;
            let _ = got_it.send(());
            let _ = released.await;
        })
    };
    // Let the waiter queue on the lock (one thread: it runs only when
    // this task yields).
    while switches.transition_lock_users("phone") < 2 {
        tokio::task::yield_now().await;
    }
    assert!(
        waiter_has_it.try_recv().is_err(),
        "the waiter waits behind the holder"
    );

    // Let go, then sweep before the waiter runs again.
    drop(held);
    drop(switches.begin_transition("other").await);

    let third = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        switches.begin_transition("phone"),
    )
    .await;
    assert!(
        third.is_err(),
        "a third change for the phone got a lock while the waiter had the phone's"
    );
    waiter_has_it.await.expect("the waiter got the lock");
    let _ = release.send(());
    waiter.await.expect("waiter");
}
