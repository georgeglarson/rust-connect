//! Application bootstrap
//!
//! Single Responsibility: Load configuration, apply overrides, initialize state.

use std::sync::Arc;

use tracing::{info, warn};

use crate::app::AppState;
use crate::config::settings::AppSettings;
use crate::utils::deferred_logs::DeferredLogs;
use crate::utils::{init_logging_from_env, Result};

/// Which config file `load_config` should open, if any. Pure resolution —
/// separated from `load_config` so the precedence rules are testable
/// without mutating process-wide XDG env vars (which parallel tests race
/// on; panel p2 ca718267).
enum EffectiveConfig {
    /// Explicit `--config` path that exists.
    Explicit(std::path::PathBuf),
    /// No flag; the default config path exists.
    Default(std::path::PathBuf),
    /// Explicit `--config` path that does not exist (warns, uses defaults).
    Missing(String),
    /// Explicit `--config` path that cannot be stat'ed at all (warns,
    /// uses defaults).
    Unreadable { path: String, error: String },
    /// No flag and no default file.
    None,
}

/// An explicit `--config` path wins. Without one, the default config path
/// (`~/.config/rust-connect/config.toml`) is used when it exists — the
/// shipped systemd unit passes no `--config`, so without this fallback the
/// documented "edit config.toml and restart" flow configures nothing.
fn effective_config_path(
    config_path: Option<&str>,
    default_path: &std::path::Path,
) -> EffectiveConfig {
    match config_path {
        Some(path) => {
            let path_buf = std::path::PathBuf::from(path);
            // `exists()` reads a stat error (an unreadable parent, a
            // permission error) as absence: the explicit path would be
            // reported as "not found" and the daemon would silently boot
            // with the defaults. `try_exists()` tells the two apart.
            match path_buf.try_exists() {
                Ok(true) => EffectiveConfig::Explicit(path_buf),
                Ok(false) => EffectiveConfig::Missing(path.to_string()),
                Err(e) => EffectiveConfig::Unreadable {
                    path: path.to_string(),
                    error: e.to_string(),
                },
            }
        }
        None => match default_path.try_exists() {
            Ok(true) => EffectiveConfig::Default(default_path.to_path_buf()),
            Ok(false) => EffectiveConfig::None,
            Err(e) => {
                // exists() would read a metadata error (e.g. an unreadable
                // parent) as absence and silently boot with an empty
                // allowlist — surface it instead (cubic P2, PR #23).
                warn!(
                    path = %default_path.display(),
                    error = %e,
                    event = "config_default_path_unreadable",
                    "Cannot stat the default config path; using defaults"
                );
                EffectiveConfig::None
            }
        },
    }
}

/// Loads configuration from file or defaults, applies CLI overrides.
///
/// An explicit `--config` path wins. Without one, the default config path
/// (`~/.config/rust-connect/config.toml`) is loaded when it exists — the
/// shipped systemd unit passes no `--config`, so without this fallback the
/// documented "edit config.toml and restart" flow configures nothing.
///
/// The warnings raised while loading go nowhere: the logging subscriber is
/// not installed yet. They are captured and returned alongside the settings
/// so the caller can replay them once the subscriber exists.
pub fn load_config(
    config_path: Option<&str>,
    port: Option<u16>,
    api_port: Option<u16>,
    log_level: Option<&str>,
    device_name: Option<&str>,
    no_api: bool,
    idle_timeout_secs: Option<u64>,
) -> Result<(AppSettings, DeferredLogs)> {
    let (outcome, deferred) = DeferredLogs::capture(|| {
        load_settings(
            config_path,
            port,
            api_port,
            log_level,
            device_name,
            no_api,
            idle_timeout_secs,
        )
    });

    match outcome {
        Ok(settings) => Ok((settings, deferred)),
        Err(e) => {
            // The daemon aborts on a config error, so no subscriber will
            // ever exist to replay into — print the captured lines instead
            // of dropping them.
            deferred.write_to_stderr();
            Err(e)
        }
    }
}

/// The configuration load itself, run under the deferred-log capture.
fn load_settings(
    config_path: Option<&str>,
    port: Option<u16>,
    api_port: Option<u16>,
    log_level: Option<&str>,
    device_name: Option<&str>,
    no_api: bool,
    idle_timeout_secs: Option<u64>,
) -> Result<AppSettings> {
    let mut settings = AppSettings::new();

    match effective_config_path(config_path, &AppSettings::config_path()) {
        EffectiveConfig::Explicit(path_buf) | EffectiveConfig::Default(path_buf) => {
            let mut loaded = AppSettings::load_from_file(&path_buf)?;
            // A config file without api_keys must not silently disable auth:
            // give it the same persisted/generated-key treatment as the
            // default path.
            loaded.ensure_api_key();
            settings = loaded;
        }
        EffectiveConfig::Missing(path) => {
            warn!(
                path = path.as_str(),
                event = "config_not_found",
                "Config file not found, using defaults"
            );
        }
        EffectiveConfig::Unreadable { path, error } => {
            warn!(
                path = path.as_str(),
                error = %error,
                event = "config_explicit_path_unreadable",
                "Cannot stat the --config path; using defaults"
            );
        }
        EffectiveConfig::None => {}
    }

    if let Some(p) = port {
        settings.tcp_port = p;
        settings.udp_port = p;
    }
    if let Some(p) = api_port {
        settings.api_port = p;
    }
    if let Some(ll) = log_level {
        settings.log_level = ll.to_string();
    }
    if let Some(name) = device_name {
        settings.device_name = name.to_string();
    }
    if no_api {
        settings.api_enabled = false;
    }
    if let Some(timeout) = idle_timeout_secs {
        settings.idle_timeout_secs = timeout;
    }

    Ok(settings)
}

/// Creates and initializes application state from settings.
pub async fn create_state(settings: AppSettings, deferred: DeferredLogs) -> Result<Arc<AppState>> {
    let recorder = init_logging_from_env(&settings.log_level, settings.log_max_files);

    // The warnings raised while the configuration was loaded went nowhere —
    // the subscriber did not exist yet. Replay them now that it does.
    deferred.replay();

    settings.validate()?;

    info!(
        version = env!("CARGO_PKG_VERSION"),
        event = "daemon_starting",
        "Rust Connect daemon starting"
    );

    let mut state = AppState::new(settings.clone())?;
    state.recorder = recorder;
    let state = Arc::new(state);

    // Enable the clipboard plugin's session backend (wl-copy/wl-paste) here,
    // at the production entry point only. AppState::new — which the test
    // suite exercises — deliberately leaves it disabled so tests never touch
    // the developer's live session clipboard. Degrades with a log event when
    // no Wayland session / wl-clipboard is available.
    state.plugins.clipboard.enable_session_backend();

    // Same production-only gate for the MPRIS session D-Bus backend (zbus).
    // Degrades with a log event when no session bus is reachable.
    state.plugins.mpris.enable_session_backend().await;

    // Same gate for pausemusic's session D-Bus pause/resume backend.
    state.plugins.pausemusic.enable_session_backend().await;

    // Gate for sendnotifications D-Bus watcher
    state.plugins.sendnotifications.enable_session_backend();

    // Same gate for the desktop dismissal watch: a popup the user closes
    // on the desktop is cleared on the phone. Retries with a growing wait
    // while no session bus is reachable.
    state.plugins.notification.enable_session_backend();

    // Same gate for desktop popups: pairing requests, pings, shared text.
    state.popups.enable(state.registry.clone());

    // Same gate for the key that stops this computer ringing.
    state.plugins.findthisdevice.enable_session_backend();

    // Same gate for locking this computer, and for noticing that it is.
    state.plugins.lock.enable_session_backend();
    crate::services::own_lock::watch(&state);

    // Same gate for monitors made of other computers.
    state
        .plugins
        .virtualmonitor
        .enable_session_backend(&state.settings.data_dir);

    // Same gate for what plays on the devices.
    crate::services::phone_players::watch(&state);

    // Same gate for this computer's battery.
    crate::services::own_battery::watch(&state);

    // Same gate for calls on its modem.
    crate::services::own_calls::watch(&state);

    // Same gate for its Bluetooth.
    crate::services::bluetooth::watch(&state);

    // Same gate for the icon in its tray.
    crate::services::tray::watch(&state);

    // Same gate for asking whether there is a new version.
    crate::services::update_check::watch(&state);

    // Same gate for the desktop's address book.
    let book = Arc::new(crate::plugins::contacts::SessionAddressBook::default());
    state.plugins.contacts.set_address_book(book);

    // Same gate for screensaver-inhibit's session D-Bus backend.
    state
        .plugins
        .screensaver_inhibit
        .enable_session_backend()
        .await;

    // Same gate for the systemvolume provider's PulseAudio/PipeWire
    // backend (pactl). Degrades with a log event when pactl is missing
    // or the PA daemon is unreachable; the provider side then refuses
    // to advertise (Plugin::is_backend_available() returns false).
    // The registry handle powers the capability-gated peer sync.
    state
        .plugins
        .systemvolume
        .with_device_registry(state.registry.clone());
    state.plugins.systemvolume.enable_session_backend().await;

    // Gate for the shareinputdevices producer's InputCapture portal
    // backend. Degrades with a log event when xdg-desktop-portal is
    // unreachable / lacks the InputCapture interface / reports
    // version < 1 / lacks keyboard+pointer capabilities. When the
    // probe gate fails, is_backend_available() returns false and the
    // plugin's outgoing capability stays un-advertised to peers —
    // capability honesty is the contract. The portal can take minutes to
    // answer while the desktop starts, so nothing here waits for it.
    let input = state.plugins.shareinputdevices.clone();
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = shutdown.cancelled() => {}
            bus = crate::services::desktop_login::portal_bus_once_there() => {
                input.enable_session_backend(bus).await;
            }
        }
    });

    // Same gate for the desktop that starts after this program.
    crate::services::desktop_login::watch(&state);

    info!(
        device_name = %state.settings.device_name,
        tcp_port = state.settings.tcp_port,
        udp_port = state.settings.udp_port,
        api_enabled = state.settings.api_enabled,
        event = "state_initialized",
        "Application state initialized"
    );

    for (i, key) in state.settings.api_keys.iter().enumerate() {
        info!(
            key_index = i,
            key_length = key.len(),
            event = "api_key_configured",
            "API key available - use with X-API-Key header"
        );
    }

    state.initialize().await?;
    let loaded = load_persisted_data(&state).await;

    // Same gate for its keyboard shortcuts. GNOME forgets the keys of those
    // that are not in the first list.
    crate::services::shortcuts::watch(&state, &loaded);

    crate::services::browsers::keep_current(&state.settings);

    // At boot the service can be up before the login that grants access to
    // /dev/uinput.
    tokio::spawn(crate::services::input_devices::wait_for_input_devices(
        state.clone(),
        crate::services::input_devices::RETRY,
    ));

    // Startup sweep: any SFTP mounts left mounted by a previous crash
    // must be released here, before the daemon accepts new connections.
    // The sweep uses fusermount3 only — it does NOT require sshfs to be
    // installed, so a fresh host that just installed the daemon still
    // gets a clean restart.
    let released = state.plugins.sftp.startup_sweep().await;
    if !released.is_empty() {
        info!(
            count = released.len(),
            mounts = ?released,
            event = "sftp_startup_sweep",
            "Released stale SFTP mounts from previous run"
        );
    }

    Ok(state)
}

/// The devices of the last run are known. Only loading them makes one.
pub(crate) struct Loaded(());

/// Loads persisted device registry and pairing state from disk, then drops
/// device records that no longer correspond to anything.
async fn load_persisted_data(state: &Arc<AppState>) -> Loaded {
    match state.registry.load_from_disk().await {
        Ok(()) => {}
        Err(e) => {
            warn!(error = %e, "Failed to load device registry from disk, starting with empty state");
        }
    }
    match state.pairing_handler.load_from_disk().await {
        Ok(()) => {}
        Err(e) => {
            warn!(error = %e, "Failed to load pairing state from disk, starting with empty state");
        }
    }

    // Prune AFTER the pairing store has loaded — it is the authority for
    // what counts as paired, and an empty one would prune everything.
    let paired_ids: std::collections::HashSet<String> = state
        .pairing_handler
        .paired_devices()
        .await
        .into_iter()
        .collect();
    let pruned = state.registry.prune_stale_devices(&paired_ids).await;
    if !pruned.is_empty() {
        info!(
            count = pruned.len(),
            event = "stale_devices_pruned",
            "Pruned stale device records at startup"
        );
    }
    Loaded(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::test_support::set_dir_mode;
    use std::path::PathBuf;

    /// Panel P1 (review-20260820T235242Z, codex + grok-46): without
    /// `--config`, the default config path was never read, so a documented
    /// `config.toml` edit configured nothing. These run against the pure
    /// resolver — mutating process-wide XDG env vars would race parallel
    /// tests (panel p2 ca718267).
    #[test]
    fn test_effective_config_path_precedence() {
        let temp = tempfile::TempDir::new().expect("tempdir");

        // (a) No flag, default file present -> the default path is used.
        let default_dir = temp.path().join("rust-connect");
        std::fs::create_dir_all(&default_dir).expect("mkdir");
        let default_file = default_dir.join("config.toml");
        std::fs::write(&default_file, "device_name = \"from-default-path\"\n")
            .expect("write config");
        match effective_config_path(None, &default_file) {
            EffectiveConfig::Default(p) => assert_eq!(p, default_file),
            _ => panic!("expected the default path to be selected"),
        }

        // (b) An explicit `--config` path wins over the default path.
        let explicit = temp.path().join("explicit.toml");
        std::fs::write(&explicit, "device_name = \"explicit-path\"\n").expect("write explicit");
        match effective_config_path(Some(explicit.to_str().expect("utf8")), &default_file) {
            EffectiveConfig::Explicit(p) => assert_eq!(p, explicit),
            _ => panic!("expected the explicit path to win"),
        }

        // (c) An explicit path that does not exist -> Missing (warns, defaults).
        match effective_config_path(Some("/nonexistent/config.toml"), &default_file) {
            EffectiveConfig::Missing(p) => assert_eq!(p, "/nonexistent/config.toml"),
            _ => panic!("expected Missing for a nonexistent explicit path"),
        }

        // (d) No flag and no default file -> None.
        let absent = temp.path().join("absent").join("config.toml");
        match effective_config_path(None, &absent) {
            EffectiveConfig::None => {}
            _ => panic!("expected None when no file exists anywhere"),
        }
    }

    /// A `--config` path inside a directory this process cannot search.
    /// The returned flag says whether the mode is enforced here — root
    /// ignores it, and then there is nothing to test. The caller must
    /// restore the directory's mode (`set_dir_mode(&locked, 0o700)`).
    fn unreadable_explicit_path(temp: &tempfile::TempDir) -> (PathBuf, PathBuf, bool) {
        let locked = temp.path().join("locked");
        std::fs::create_dir_all(&locked).expect("mkdir");
        set_dir_mode(&locked, 0o000);
        let explicit = locked.join("config.toml");
        let enforced = explicit.try_exists().is_err();
        (locked, explicit, enforced)
    }

    /// An explicit `--config` path whose parent cannot be read is not a
    /// missing file: the stat fails with a permission error, and reading
    /// that as "not found" hides the misconfiguration behind a silent
    /// fall back to the defaults.
    #[test]
    fn test_effective_config_path_reports_an_unreadable_explicit_path() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let (locked, explicit, enforced) = unreadable_explicit_path(&temp);

        let default_path = temp.path().join("default.toml");
        let resolved = effective_config_path(Some(explicit.to_str().expect("utf8")), &default_path);

        // Put the directory back before asserting, so a failure cannot
        // leave an unreadable directory behind.
        set_dir_mode(&locked, 0o700);

        if !enforced {
            eprintln!(
                "skipping test_effective_config_path_reports_an_unreadable_explicit_path: this \
                 process ignores the read-only directory mode"
            );
            return;
        }

        match resolved {
            EffectiveConfig::Unreadable { path, error } => {
                assert_eq!(path, explicit.to_str().expect("utf8"));
                assert!(!error.is_empty(), "the stat error is carried: {error}");
            }
            _ => panic!("expected Unreadable for an unreadable explicit path"),
        }
    }

    /// An unreadable explicit path falls back to the defaults — and says
    /// so, so the operator knows the config they asked for was not read.
    #[test]
    fn test_load_config_reports_an_unreadable_explicit_path() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let (locked, explicit, enforced) = unreadable_explicit_path(&temp);

        let outcome = load_config(
            Some(explicit.to_str().expect("utf8")),
            None,
            None,
            None,
            None,
            false,
            None,
        );

        set_dir_mode(&locked, 0o700);

        if !enforced {
            eprintln!(
                "skipping test_load_config_reports_an_unreadable_explicit_path: this process \
                 ignores the read-only directory mode"
            );
            return;
        }

        let (settings, deferred) = outcome.expect("load_config should fall back to the defaults");
        assert_eq!(
            settings.api_port,
            AppSettings::default().api_port,
            "the defaults must be used"
        );
        assert!(
            deferred
                .lines()
                .iter()
                .any(|(_, line)| line.contains("config_explicit_path_unreadable")),
            "the unreadable path must be reported: {:?}",
            deferred.lines()
        );
    }

    /// The resolver feeds `load_config` end to end: an explicit config file
    /// is actually parsed and applied.
    #[test]
    fn test_load_config_applies_explicit_file() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let explicit = temp.path().join("config.toml");
        std::fs::write(
            &explicit,
            "device_name = \"from-default-path\"\napi_port = 19090\n",
        )
        .expect("write config");

        let (settings, _deferred) = load_config(
            Some(explicit.to_str().expect("utf8 path")),
            None,
            None,
            None,
            None,
            false,
            None,
        )
        .expect("load_config should succeed");

        assert_eq!(settings.device_name, "from-default-path");
        assert_eq!(settings.api_port, 19090);
    }

    /// The warnings raised while the configuration is loaded used to go
    /// nowhere: the logging subscriber is installed afterwards. They must
    /// be captured and handed back so the caller can replay them.
    #[test]
    fn test_load_config_captures_the_missing_config_warning() {
        let (_settings, deferred) = load_config(
            Some("/nonexistent/path.toml"),
            None,
            None,
            None,
            None,
            false,
            None,
        )
        .expect("load_config should succeed with defaults");

        assert!(
            deferred
                .lines()
                .iter()
                .any(|(_, line)| line.contains("Config file not found")),
            "the missing-config warning must be captured: {:?}",
            deferred.lines()
        );
    }
}
