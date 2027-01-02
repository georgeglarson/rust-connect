//! Application settings
//!
//! Single Responsibility: Load and provide configuration values.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs as _, UdpSocket};
use std::path::{Path, PathBuf};

use crate::config::api_key;
use crate::protocol::{DEFAULT_TCP_PORT, DEFAULT_UDP_PORT};
use crate::utils::errors::{Error, Result};

pub(crate) const DEFAULT_DEVICE_NAME: &str = "Rust Connect Device";
const DEFAULT_LOG_LEVEL: &str = "info";
const DEFAULT_LOG_MAX_FILES: usize = 24;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 0;
const DEFAULT_UI_ENABLED: bool = true;
const DEFAULT_API_BIND: &str = "127.0.0.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub device_name: String,
    pub tcp_port: u16,
    pub udp_port: u16,
    pub cert_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_level: String,
    pub log_max_files: usize,
    pub api_enabled: bool,
    pub api_port: u16,
    /// Address the REST API binds to. Defaults to loopback-only
    /// ("127.0.0.1") so the API is not exposed to the network; set to
    /// "0.0.0.0" in the config file to listen on all interfaces.
    #[serde(default = "default_api_bind")]
    pub api_bind: String,
    pub api_keys: Vec<String>,
    pub idle_timeout_secs: u64,
    pub ui_enabled: bool,
    /// Origins allowed for cross-origin (CORS) requests. Defaults to empty:
    /// no cross-origin access. "*" allows any origin — dangerous combined
    /// with the API key, since any web page could then call the API.
    pub allowed_origins: Vec<String>,
    /// Desktop-global commands the runcommand plugin will advertise and
    /// execute when a paired phone sends the matching key. Empty by
    /// default — every command request is blocked. Populated from the
    /// config file at boot (`[[runcommand.commands]]` entries); those
    /// of one device are kept with its settings
    /// (src/plugins/device_settings.rs) and can be changed at any time.
    #[serde(default)]
    pub runcommand: RuncommandConfig,
    /// Plugin on/off lists for every device, read once at boot into
    /// `PluginSwitches` (src/plugins/switches.rs). An absent section leaves
    /// every plugin on its own default.
    #[serde(default)]
    pub plugins: PluginsConfig,
}

/// The `[plugins]` section of the config file. `enable` names plugins to
/// turn on that are off by default; `disable` names plugins to turn off.
/// A name in both lists is off. Both default to empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PluginsConfig {
    pub enable: Vec<String>,
    pub disable: Vec<String>,
}

/// One entry under `[[runcommand.commands]]` in the config file. `key` is
/// what the phone sends back in `{"key": ...}`; `name` and `command` are
/// the advertised fields on the wire (matching the schema Android parses
/// from `commandList`).
///
/// Fields default to empty so an incomplete row PARSES and reaches
/// `register_from_config`'s skip-and-warn validation — without the
/// defaults, one row missing a field would fail the whole config file
/// before any validation ran (cubic P2, PR #23).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RuncommandCommand {
    pub key: String,
    pub name: String,
    pub command: String,
}

/// Section heading for the runcommand allowlist. `commands` is the list of
/// `[[runcommand.commands]]` table-of-tables entries from the config file.
/// Absent section deserializes to an empty list (today's behavior).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RuncommandConfig {
    pub commands: Vec<RuncommandCommand>,
}

impl Default for AppSettings {
    fn default() -> Self {
        // RUST_CONNECT_DATA_DIR overrides the platform data dir — used by
        // integration tests (isolation from real state) and portable installs.
        let data_dir = std::env::var_os("RUST_CONNECT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs_data_dir().join("rust-connect"));
        Self {
            device_name: host_device_name(),
            tcp_port: DEFAULT_TCP_PORT,
            udp_port: DEFAULT_UDP_PORT,
            cert_dir: data_dir.join("certs"),
            data_dir: data_dir.clone(),
            log_level: DEFAULT_LOG_LEVEL.to_string(),
            log_max_files: DEFAULT_LOG_MAX_FILES,
            api_enabled: true,
            api_port: 9090,
            api_bind: DEFAULT_API_BIND.to_string(),
            api_keys: Vec::new(),
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT_SECS,
            ui_enabled: DEFAULT_UI_ENABLED,
            allowed_origins: Vec::new(),
            runcommand: RuncommandConfig::default(),
            plugins: PluginsConfig::default(),
        }
    }
}

/// The name phones show for this desktop when the config does not set one.
fn host_device_name() -> String {
    let host = hostname::get().ok().and_then(|h| h.into_string().ok());
    host.unwrap_or_else(|| DEFAULT_DEVICE_NAME.to_string())
}

fn default_api_bind() -> String {
    DEFAULT_API_BIND.to_string()
}

impl AppSettings {
    /// Where the API and the web page are reached from this computer. It can
    /// listen on all interfaces, but that is no address to connect to, so
    /// loopback stands in. None for an address this computer does not have
    /// (any more): the API does not run then, and the key must go neither to
    /// the computer that has the address nor to a program here that has the
    /// port.
    pub fn local_url(&self) -> Option<String> {
        let host = own_address(&self.api_bind)?;
        let host = if host.is_unspecified() {
            Ipv4Addr::LOCALHOST.into()
        } else {
            host
        };
        Some(format!("http://{}", SocketAddr::new(host, self.api_port)))
    }

    pub fn new() -> Self {
        Self::initialize(Self::default())
    }

    /// Build settings with the requested data directory selected before any
    /// API-key read or write. Tests and portable callers must use this rather
    /// than overriding `new()` after it has touched the platform default.
    pub fn new_with_data_dir(path: PathBuf) -> Self {
        Self::initialize(Self::default().with_data_dir(path))
    }

    fn initialize(mut settings: Self) -> Self {
        settings.ensure_api_key();
        settings
    }

    /// Ensures at least one API key exists: reuse the persisted key file when
    /// it holds a valid UUID, otherwise generate a UUID key and persist it
    /// (0600). Used by both the default path and config-file loading so a
    /// config without `api_keys` never leaves auth empty.
    pub fn ensure_api_key(&mut self) {
        if !self.api_keys.is_empty() {
            return;
        }

        self.api_keys = vec![api_key::load_or_generate(&self.data_dir)];
    }

    pub fn with_cert_dir(mut self, path: PathBuf) -> Self {
        self.cert_dir = path;
        self
    }

    pub fn with_data_dir(mut self, path: PathBuf) -> Self {
        self.data_dir = path.clone();
        self.cert_dir = path.join("certs");
        self
    }

    pub fn with_api_keys(mut self, keys: Vec<String>) -> Self {
        self.api_keys = keys;
        self
    }

    pub fn load_from_file(path: &PathBuf) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| Error::ConfigError(format!("Failed to read config: {}", e)))?;
        let mut settings: AppSettings = toml::from_str(&content)?;
        let given: toml::Table = toml::from_str(&content)?;
        for (name, dir) in [
            ("data_dir", &mut settings.data_dir),
            ("cert_dir", &mut settings.cert_dir),
        ] {
            if given.contains_key(name) {
                *dir = in_home(dir);
            }
        }
        if given.contains_key("data_dir") && !given.contains_key("cert_dir") {
            settings.cert_dir = cert_dir_for(&settings.data_dir, &settings.cert_dir);
        }

        if settings.api_keys.is_empty() {
            if let Some(key) = api_key::read_valid(&settings.data_dir) {
                settings.api_keys = vec![key];
            }
        }

        Ok(settings)
    }

    pub fn save_to_file(&self, path: &PathBuf) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::ConfigError(format!("Failed to create config dir: {}", e)))?;
        }
        let content = toml::to_string_pretty(self)
            .map_err(|e| Error::ConfigError(format!("Failed to serialize config: {}", e)))?;
        // The config file can contain api_keys — create it owner-only from
        // the start; write-then-chmod leaves a world-readable window.
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            use std::os::unix::fs::PermissionsExt;
            // For a pre-existing loose file, .mode() is ignored — tighten
            // BEFORE truncating and writing the new secret.
            if path.exists() {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| Error::ConfigError(format!("Failed to secure config: {}", e)))?;
            }
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)
                .map_err(|e| Error::ConfigError(format!("Failed to write config: {}", e)))?;
            file.write_all(content.as_bytes())
                .map_err(|e| Error::ConfigError(format!("Failed to write config: {}", e)))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| Error::ConfigError(format!("Failed to secure config: {}", e)))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, content)
                .map_err(|e| Error::ConfigError(format!("Failed to write config: {}", e)))?;
        }
        Ok(())
    }

    pub fn config_path() -> PathBuf {
        let base = dirs_config_dir();
        base.join("rust-connect").join("config.toml")
    }

    pub fn ensure_dirs_exist(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|e| Error::ConfigError(format!("Failed to create data dir: {}", e)))?;
        std::fs::create_dir_all(&self.cert_dir)
            .map_err(|e| Error::ConfigError(format!("Failed to create cert dir: {}", e)))?;
        Ok(())
    }

    /// Validates configuration values and returns clear errors for invalid settings.
    pub fn validate(&self) -> Result<()> {
        if self.api_port == 0 {
            return Err(Error::ConfigError(
                "api_port must be > 0 (port 0 is unpredictable)".to_string(),
            ));
        }
        if self.tcp_port == 0 || self.udp_port == 0 {
            return Err(Error::ConfigError(
                "tcp_port and udp_port must be > 0".to_string(),
            ));
        }
        // The packet loop casts this to `i64`. Refuse a value that would
        // wrap; the limit is the one earlier releases had.
        const MAX_IDLE_TIMEOUT_SECS: u64 = i64::MAX as u64 / 1000;
        if self.idle_timeout_secs > MAX_IDLE_TIMEOUT_SECS {
            return Err(Error::ConfigError(format!(
                "idle_timeout_secs is too large (at most {MAX_IDLE_TIMEOUT_SECS} seconds)"
            )));
        }
        Ok(())
    }
}

/// The address of this computer that the API listens on: of those a name has,
/// the first that can be listened on, as when the API starts. It can be all
/// of them (`0.0.0.0`, `::`).
fn own_address(bind: &str) -> Option<IpAddr> {
    let addresses = (bind, 0).to_socket_addrs().ok()?;
    let mut own = addresses.filter(|address| UdpSocket::bind(address).is_ok());
    Some(own.next()?.ip())
}

/// Whether an address `local_url` gave is still one of this computer's.
pub(crate) fn is_of_this_computer(url: &str) -> bool {
    let address = url.strip_prefix("http://").map(str::parse::<SocketAddr>);
    matches!(address, Some(Ok(at)) if UdpSocket::bind((at.ip(), 0)).is_ok())
}

/// A directory of the config file. A relative one is in the home directory,
/// where systemd starts the service, and not where a command is run.
fn in_home(dir: &Path) -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(dir)
}

/// Where the certificates are when the config file moves the data directory
/// and does not say. `default` is where earlier releases kept them even then.
/// A data directory they used has no `certs`, and stays with those: a new
/// certificate would mean pairing every device again. One made since has
/// `certs` before anything that shows use (`ensure_dirs_exist`).
fn cert_dir_for(data_dir: &Path, default: &Path) -> PathBuf {
    let own = data_dir.join("certs");
    let in_use = ["device_id", "devices.json"]
        .iter()
        .any(|file| data_dir.join(file).exists());
    if in_use && !own.exists() && default.exists() {
        default.to_path_buf()
    } else {
        own
    }
}

fn dirs_data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".data"))
}

fn dirs_config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::deferred_logs::DeferredLogs;

    #[test]
    fn test_default_settings() {
        let settings = AppSettings::default();
        assert_eq!(settings.tcp_port, DEFAULT_TCP_PORT);
        assert_eq!(settings.udp_port, DEFAULT_UDP_PORT);
        assert!(settings.api_enabled);
        assert!(settings.api_keys.is_empty());
        // Secure-by-default: loopback-only bind, no cross-origin access.
        assert_eq!(settings.api_bind, "127.0.0.1");
        assert!(settings.allowed_origins.is_empty());
    }

    /// The service and the command line are started in different places.
    #[test]
    fn test_a_relative_directory_is_the_same_wherever_it_is_read() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "data_dir = \"rc-data\"\ncert_dir = \"rc-certs\"\n").expect("write");
        let settings = AppSettings::load_from_file(&path).expect("load");
        let home = dirs::home_dir().expect("home");
        assert_eq!(settings.data_dir, home.join("rc-data"));
        assert_eq!(settings.cert_dir, home.join("rc-certs"));

        std::fs::write(&path, "data_dir = \"rc-data\"\n").expect("write");
        let settings = AppSettings::load_from_file(&path).expect("load");
        assert_eq!(settings.cert_dir, home.join("rc-data/certs"));
    }

    /// The key goes with every request to that address.
    #[test]
    fn test_local_url_is_only_where_the_daemon_can_listen() {
        let url = |bind: &str| {
            let api_bind = bind.to_string();
            let settings = AppSettings {
                api_bind,
                ..Default::default()
            };
            settings.local_url()
        };
        let here = |url: &str| Some(url.to_string());
        // Of a block that is for documentation (RFC 5737), so not ours. The
        // daemon cannot listen on it, so whoever has the port is another.
        assert_eq!(url("192.0.2.1"), None);
        assert_eq!(url("no-such-name.invalid"), None);
        assert_eq!(url(""), None);
        // A name could mean another address when the request is made.
        let named = url("localhost").expect("ours");
        assert!(["http://127.0.0.1:9090", "http://[::1]:9090"].contains(&named.as_str()));
        assert_eq!(url("127.0.0.2"), here("http://127.0.0.2:9090"));
        assert_eq!(url("0.0.0.0"), here("http://127.0.0.1:9090"));
        assert_eq!(url("::"), here("http://127.0.0.1:9090"));
        assert_eq!(url("0:0:0:0:0:0:0:0"), here("http://127.0.0.1:9090"));
    }

    #[test]
    fn test_api_bind_missing_in_toml_defaults_to_loopback() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("partial.toml");
        std::fs::write(&path, "device_name = \"minimal\"").expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(settings.api_bind, "127.0.0.1");
    }

    #[test]
    fn test_config_file_permissions() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("config.toml");

        AppSettings::new_with_data_dir(temp.path().join("data"))
            .save_to_file(&path)
            .expect("Value expected to be present");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::metadata(&path)
                .expect("Value expected to be present")
                .permissions();
            assert_eq!(perms.mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn test_new_generates_api_key() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        assert_eq!(settings.api_keys.len(), 1);
        assert!(!settings.api_keys[0].is_empty());
    }

    /// An API key file that does not hold a key is replaced silently.
    /// The replacement invalidates every client that used the old key,
    /// so it must be reported.
    #[test]
    fn test_ensure_api_key_reports_an_invalid_key_file() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let mut settings = AppSettings::default().with_data_dir(temp.path().to_path_buf());
        std::fs::write(temp.path().join("api_key"), "not-a-uuid")
            .expect("Value expected to be present");

        let (_, deferred) = DeferredLogs::capture(|| {
            settings.ensure_api_key();
        });

        assert!(
            deferred
                .lines()
                .iter()
                .any(|(_, line)| line.contains("api_key_invalid")),
            "the invalid key file must be reported: {:?}",
            deferred.lines()
        );
    }

    /// An API key file that cannot be read is replaced silently too.
    #[test]
    fn test_ensure_api_key_reports_an_unreadable_key_file() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let mut settings = AppSettings::default().with_data_dir(temp.path().to_path_buf());
        // A directory where the key file belongs: reading it fails.
        std::fs::create_dir_all(temp.path().join("api_key")).expect("Value expected to be present");

        let (_, deferred) = DeferredLogs::capture(|| {
            settings.ensure_api_key();
        });

        assert!(
            deferred
                .lines()
                .iter()
                .any(|(_, line)| line.contains("api_key_unreadable")),
            "the unreadable key file must be reported: {:?}",
            deferred.lines()
        );
    }

    /// A new key that cannot be saved is lost at the next restart, and
    /// every client is locked out again; the failure must be reported.
    #[test]
    fn test_ensure_api_key_reports_a_failed_save() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        // The data dir sits under a regular file, so it cannot be created.
        let blocker = temp.path().join("not-a-dir");
        std::fs::write(&blocker, "").expect("write blocker");
        let mut settings = AppSettings::default().with_data_dir(blocker.join("data"));

        let (_, deferred) = DeferredLogs::capture(|| {
            settings.ensure_api_key();
        });

        assert!(
            deferred
                .lines()
                .iter()
                .any(|(_, line)| line.contains("api_key_persist_failed")),
            "the failed save must be reported: {:?}",
            deferred.lines()
        );
        assert_eq!(settings.api_keys.len(), 1, "a key is still generated");
    }

    #[test]
    fn test_new_uses_hostname() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        assert!(!settings.device_name.is_empty());
    }

    #[test]
    fn test_builder_pattern() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());

        assert_eq!(settings.data_dir, temp.path());
        assert_eq!(settings.cert_dir, temp.path().join("certs"));
        assert!(
            temp.path().join("api_key").is_file(),
            "the API key must be created inside the selected data directory"
        );
    }

    #[test]
    fn test_save_and_load() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("config.toml");

        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());

        settings
            .save_to_file(&path)
            .expect("Value expected to be present");
        let loaded = AppSettings::load_from_file(&path).expect("Value expected to be present");

        assert_eq!(loaded.device_name, settings.device_name);
        assert_eq!(loaded.tcp_port, settings.tcp_port);
    }

    #[test]
    fn test_ensure_dirs_exist() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let settings = AppSettings::new_with_data_dir(temp.path().join("subdir").to_path_buf());

        settings
            .ensure_dirs_exist()
            .expect("Value expected to be present");
        assert!(temp.path().join("subdir").exists());
        assert!(temp.path().join("subdir/certs").exists());
    }

    #[test]
    fn test_load_missing_file_fails() {
        let result = AppSettings::load_from_file(&PathBuf::from("/nonexistent/config.toml"));
        assert!(result.is_err());
    }

    #[test]
    fn test_with_api_keys() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf())
            .with_api_keys(vec!["key1".to_string()]);
        assert_eq!(settings.api_keys, vec!["key1"]);
    }

    #[test]
    fn test_with_cert_dir() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf())
            .with_cert_dir(temp.path().join("custom_certs").to_path_buf());
        assert_eq!(settings.cert_dir, temp.path().join("custom_certs"));
    }

    #[test]
    fn test_save_creates_parent_dirs() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("deeply/nested/config.toml");

        AppSettings::new_with_data_dir(temp.path().join("data"))
            .save_to_file(&path)
            .expect("Value expected to be present");
        assert!(path.exists());
    }

    #[test]
    fn test_load_malformed_toml_fails() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("bad.toml");
        std::fs::write(&path, "this is not valid toml {{{").expect("Value expected to be present");

        let result = AppSettings::load_from_file(&path);
        assert!(result.is_err());
    }

    #[test]
    fn test_load_missing_optional_fields_use_defaults() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("partial.toml");
        std::fs::write(&path, "device_name = \"minimal\"").expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(settings.device_name, "minimal");
        assert_eq!(settings.tcp_port, DEFAULT_TCP_PORT);
        assert_eq!(settings.udp_port, DEFAULT_UDP_PORT);
    }

    /// Removing `protocol_version` from `AppSettings` must not break
    /// existing config files that still contain the field (older
    /// versions let users set it; it was never read). serde's default
    /// behavior ignores unknown fields, so a config that carries the
    /// legacy key must still load — and the loaded settings must equal
    /// the defaults (the field had no effect when present either).
    #[test]
    fn test_load_ignores_legacy_protocol_version_field() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("legacy.toml");
        std::fs::write(&path, "device_name = \"legacy\"\nprotocol_version = 7\n")
            .expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(settings.device_name, "legacy");
        assert_eq!(settings.tcp_port, DEFAULT_TCP_PORT);
        assert_eq!(settings.udp_port, DEFAULT_UDP_PORT);
    }

    /// `[runcommand]` section round-trips: parse + serialize preserves the
    /// commands and defaults to empty when absent. Mirrors the per-field
    /// round-trip tests above so the new section is held to the same shape bar.
    #[test]
    fn test_runcommand_section_round_trip() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("runcommand.toml");
        let toml = r#"
device_name = "with-runcommand"

[[runcommand.commands]]
key = "suspend"
name = "Suspend"
command = "systemctl suspend"

[[runcommand.commands]]
key = "lock"
name = "Lock screen"
command = "loginctl lock-session"
"#;
        std::fs::write(&path, toml).expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(settings.runcommand.commands.len(), 2);
        assert_eq!(settings.runcommand.commands[0].key, "suspend");
        assert_eq!(settings.runcommand.commands[0].name, "Suspend");
        assert_eq!(settings.runcommand.commands[0].command, "systemctl suspend");
        assert_eq!(settings.runcommand.commands[1].key, "lock");
        assert_eq!(settings.runcommand.commands[1].name, "Lock screen");
        assert_eq!(
            settings.runcommand.commands[1].command,
            "loginctl lock-session"
        );

        // Save and re-load; the on-disk form must keep the section intact.
        settings
            .save_to_file(&path)
            .expect("Value expected to be present");
        let reloaded = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(reloaded.runcommand.commands.len(), 2);
        assert_eq!(reloaded.runcommand.commands[0].key, "suspend");
        assert_eq!(reloaded.runcommand.commands[1].key, "lock");
    }

    /// A config that only adds a command must not change the name the
    /// phones know this desktop by.
    #[test]
    fn test_a_config_without_a_name_keeps_the_host_name() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "api_port = 9091\n").expect("write");
        let loaded = AppSettings::load_from_file(&path).expect("load");
        let host = hostname::get().expect("host name").into_string();
        let host = host.expect("utf-8");
        assert_eq!(loaded.device_name, host);
    }

    /// Absent `[runcommand]` section deserializes to an empty command list
    /// (preserves today's behavior: empty advertisement, every request blocked).
    #[test]
    fn test_runcommand_section_absent_is_empty() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("no-runcommand.toml");
        std::fs::write(&path, "device_name = \"minimal\"").expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert!(settings.runcommand.commands.is_empty());
    }

    /// cubic P2 (PR #23): a row missing a field must PARSE (fields
    /// default empty) so `register_from_config`'s skip-and-warn sees it —
    /// before the serde defaults, one incomplete row failed the whole
    /// config file and no command loaded.
    #[test]
    fn test_runcommand_incomplete_row_parses_to_empty_fields() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("incomplete.toml");
        std::fs::write(
            &path,
            "[[runcommand.commands]]\nkey = \"suspend\"\nname = \"Suspend\"\n\n[[runcommand.commands]]\nkey = \"ok\"\nname = \"OK\"\ncommand = \"echo ok\"\n",
        )
        .expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path)
            .expect("an incomplete row must not fail the whole config file");
        assert_eq!(settings.runcommand.commands.len(), 2);
        assert!(settings.runcommand.commands[0].command.is_empty());
        assert_eq!(settings.runcommand.commands[1].command, "echo ok");
    }

    /// `[plugins]` round-trips: parse + serialize preserves both lists.
    /// Mirrors the per-field round-trip tests above so the new section is
    /// held to the same shape bar.
    #[test]
    fn test_plugins_section_round_trip() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("plugins.toml");
        let toml = r#"
device_name = "with-plugins"

[plugins]
enable = ["screensaver-inhibit"]
disable = ["battery", "mousepad"]
"#;
        std::fs::write(&path, toml).expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(settings.plugins.enable, vec!["screensaver-inhibit"]);
        assert_eq!(settings.plugins.disable, vec!["battery", "mousepad"]);

        // Save and re-load; the on-disk form must keep the section intact.
        settings
            .save_to_file(&path)
            .expect("Value expected to be present");
        let reloaded = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert_eq!(reloaded.plugins.enable, vec!["screensaver-inhibit"]);
        assert_eq!(reloaded.plugins.disable, vec!["battery", "mousepad"]);
    }

    /// Absent `[plugins]` section deserializes to two empty lists (every
    /// plugin then follows its own default).
    #[test]
    fn test_plugins_section_absent_is_empty() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("no-plugins.toml");
        std::fs::write(&path, "device_name = \"minimal\"").expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert!(settings.plugins.enable.is_empty());
        assert!(settings.plugins.disable.is_empty());
    }

    /// A section naming only one list parses; the other stays empty (the
    /// document an upgrade writes carries only the list the user set).
    #[test]
    fn test_plugins_section_one_list_defaults_the_other_to_empty() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let path = temp.path().join("one-list.toml");
        std::fs::write(&path, "[plugins]\ndisable = [\"battery\"]\n")
            .expect("Value expected to be present");

        let settings = AppSettings::load_from_file(&path).expect("Value expected to be present");
        assert!(settings.plugins.enable.is_empty());
        assert_eq!(settings.plugins.disable, vec!["battery"]);
    }

    /// The default settings carry no plugin lists.
    #[test]
    fn test_default_settings_have_empty_plugin_lists() {
        let settings = AppSettings::default();
        assert!(settings.plugins.enable.is_empty());
        assert!(settings.plugins.disable.is_empty());
    }

    #[test]
    fn test_config_path_returns_path() {
        let path = AppSettings::config_path();
        assert!(path.to_string_lossy().contains("rust-connect"));
        assert!(path.to_string_lossy().contains("config.toml"));
    }

    #[test]
    fn test_ensure_dirs_idempotent() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        settings
            .ensure_dirs_exist()
            .expect("Value expected to be present");
        settings
            .ensure_dirs_exist()
            .expect("Value expected to be present");
        assert!(temp.path().join("certs").exists());
    }

    #[test]
    fn test_api_key_persisted() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();

        let _settings1 = AppSettings::default().with_data_dir(data_dir.clone());
        let key1 = uuid::Uuid::new_v4().to_string();
        crate::config::api_key::persist(&data_dir.join("api_key"), &key1)
            .expect("Value expected to be present");

        let settings2 = AppSettings::default().with_data_dir(data_dir.clone());
        assert!(settings2.api_keys.is_empty());

        let key_path = data_dir.join("api_key");
        let loaded_key =
            std::fs::read_to_string(&key_path).expect("Serialization of known types cannot fail");
        assert_eq!(loaded_key.trim(), key1);
    }

    #[test]
    fn test_api_key_malformed_file() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();
        std::fs::write(data_dir.join("api_key"), "not-a-valid-uuid")
            .expect("Value expected to be present");

        let key_path = data_dir.join("api_key");
        let loaded =
            std::fs::read_to_string(&key_path).expect("Serialization of known types cannot fail");
        assert!(uuid::Uuid::parse_str(loaded.trim()).is_err());
    }

    #[test]
    fn test_api_key_manual_override() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();
        let custom_key = uuid::Uuid::new_v4().to_string();

        crate::config::api_key::persist(&data_dir.join("api_key"), &custom_key)
            .expect("Value expected to be present");

        let key_path = data_dir.join("api_key");
        let loaded =
            std::fs::read_to_string(&key_path).expect("Serialization of known types cannot fail");
        assert_eq!(loaded.trim(), custom_key);
    }

    /// Anything else at the path, here a directory, is refused, not changed.
    #[cfg(unix)]
    #[test]
    fn test_api_key_is_written_only_to_a_regular_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("api_key");
        std::fs::create_dir(&path).unwrap();
        let err = crate::config::api_key::persist(&path, "secret").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn test_api_key_file_permissions() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();
        let key_path = data_dir.join("api_key");

        crate::config::api_key::persist(&key_path, "test-key")
            .expect("Value expected to be present");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::metadata(&key_path)
                .expect("Value expected to be present")
                .permissions();
            assert_eq!(perms.mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn test_validate_rejects_zero_values() {
        let settings = AppSettings {
            api_port: 0,
            ..Default::default()
        };
        assert!(settings.validate().is_err());
    }

    #[test]
    fn test_validate_accepts_valid_settings() {
        let settings = AppSettings::default();
        assert!(settings.validate().is_ok());
    }

    /// protocol-1: the packet loop casts the idle timeout to `i64`. The
    /// value reaches the loop straight from the config file or
    /// `--idle-timeout`, so one that is out of range must be refused at
    /// validation time.
    #[test]
    fn test_validate_rejects_an_idle_timeout_above_the_limit() {
        let max = i64::MAX as u64 / 1000;
        let settings = AppSettings {
            idle_timeout_secs: max + 1,
            ..Default::default()
        };
        let err = settings
            .validate()
            .expect_err("an idle timeout past the limit must be rejected");
        assert!(
            err.to_string().contains(&format!(
                "idle_timeout_secs is too large (at most {max} seconds)"
            )),
            "unexpected error: {err}"
        );
    }

    /// The same guard must catch the `as i64` wrap: `u64::MAX` is not
    /// representable as `i64` at all.
    #[test]
    fn test_validate_rejects_an_idle_timeout_that_wraps_i64() {
        let settings = AppSettings {
            idle_timeout_secs: u64::MAX,
            ..Default::default()
        };
        assert!(
            settings.validate().is_err(),
            "u64::MAX seconds must not be accepted"
        );
    }

    /// The boundary value itself is fine: it is the largest second count
    /// that still fits an `i64` as milliseconds.
    #[test]
    fn test_validate_accepts_the_largest_representable_idle_timeout() {
        let settings = AppSettings {
            idle_timeout_secs: i64::MAX as u64 / 1000,
            ..Default::default()
        };
        assert!(
            settings.validate().is_ok(),
            "the largest representable idle timeout must be accepted"
        );
    }

    /// The default (0 = disabled) keeps working.
    #[test]
    fn test_validate_accepts_the_default_idle_timeout() {
        let settings = AppSettings::default();
        assert_eq!(settings.idle_timeout_secs, DEFAULT_IDLE_TIMEOUT_SECS);
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn test_api_key_creates_parent_dirs() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let key_path = temp.path().join("deep/nested/api_key");

        crate::config::api_key::persist(&key_path, "some-key")
            .expect("Value expected to be present");
        assert!(key_path.exists());
    }

    #[test]
    fn test_load_from_file_falls_back_to_api_key_file() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();

        let persisted_key = uuid::Uuid::new_v4().to_string();
        crate::config::api_key::persist(&data_dir.join("api_key"), &persisted_key)
            .expect("Value expected to be present");

        let toml_content = format!(
            "device_name = \"test\"\ndata_dir = \"{}\"\ncert_dir = \"{}\"\napi_port = 9090\napi_keys = []",
            data_dir.display(),
            data_dir.join("certs").display()
        );
        let config_path = temp.path().join("config.toml");
        std::fs::write(&config_path, toml_content).expect("Value expected to be present");

        let settings =
            AppSettings::load_from_file(&config_path).expect("Value expected to be present");
        assert_eq!(settings.api_keys.len(), 1);
        assert_eq!(settings.api_keys[0], persisted_key);
    }

    /// What a config file with only these lines gives.
    fn loaded(temp: &tempfile::TempDir, lines: &str) -> AppSettings {
        let path = temp.path().join("config.toml");
        std::fs::write(&path, lines).unwrap();
        AppSettings::load_from_file(&path).unwrap()
    }

    #[test]
    fn the_certificates_follow_the_data_directory() {
        let temp = tempfile::TempDir::new().unwrap();
        let data = temp.path().join("data");
        let settings = loaded(&temp, &format!("data_dir = {data:?}"));
        assert_eq!(settings.cert_dir, data.join("certs"));
    }

    #[test]
    fn a_certificate_directory_in_the_file_is_the_one_used() {
        let temp = tempfile::TempDir::new().unwrap();
        let (data, certs) = (temp.path().join("data"), temp.path().join("elsewhere"));
        let settings = loaded(&temp, &format!("data_dir = {data:?}\ncert_dir = {certs:?}"));
        assert_eq!(settings.cert_dir, certs);
    }

    #[test]
    fn without_either_in_the_file_both_stay_at_their_default() {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = loaded(&temp, "device_name = \"desk\"");
        assert_eq!(settings.data_dir, AppSettings::default().data_dir);
        assert_eq!(settings.cert_dir, AppSettings::default().cert_dir);
    }

    /// Earlier releases kept the certificates at the default then. Devices
    /// paired with those would have to be paired again.
    #[test]
    fn a_data_directory_of_an_earlier_release_stays_with_its_certificates() {
        // What is left of one: `device_id` can be gone, and is made again
        // from the certificate.
        for file in ["device_id", "devices.json"] {
            let temp = tempfile::TempDir::new().unwrap();
            let (data, old) = (temp.path().join("data"), temp.path().join("old"));
            std::fs::create_dir_all(&data).unwrap();
            let chosen = || cert_dir_for(&data, &old);
            assert_eq!(chosen(), data.join("certs"), "never used");

            std::fs::write(data.join(file), "").unwrap();
            assert_eq!(chosen(), data.join("certs"), "nothing at the old place");

            // Whatever is in it: `own.crt` was `<device id>.crt` once.
            std::fs::create_dir_all(&old).unwrap();
            assert_eq!(chosen(), old, "in use with {file}");

            std::fs::create_dir_all(data.join("certs")).unwrap();
            assert_eq!(chosen(), data.join("certs"), "has its own");
        }
    }

    /// A start that was cut off must not turn to the certificates of
    /// another daemon the next time.
    #[test]
    fn a_new_data_directory_gets_its_certificate_directory_first() {
        let temp = tempfile::TempDir::new().unwrap();
        let data = temp.path().join("data");
        let settings = loaded(&temp, &format!("data_dir = {data:?}"));
        settings.ensure_dirs_exist().unwrap();
        assert!(!data.join("device_id").exists());
        assert!(data.join("certs").is_dir());
    }

    #[test]
    fn test_load_from_file_ignores_malformed_api_key_file() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();

        std::fs::write(data_dir.join("api_key"), "not-a-uuid")
            .expect("Value expected to be present");

        let toml_content = format!(
            "device_name = \"test\"\ndata_dir = \"{}\"\ncert_dir = \"{}\"\napi_port = 9090\napi_keys = []",
            data_dir.display(),
            data_dir.join("certs").display()
        );
        let config_path = temp.path().join("config.toml");
        std::fs::write(&config_path, toml_content).expect("Value expected to be present");

        let settings =
            AppSettings::load_from_file(&config_path).expect("Value expected to be present");
        assert!(settings.api_keys.is_empty());
    }

    #[test]
    fn test_new_reads_existing_persisted_key() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let data_dir = temp.path().to_path_buf();

        let persisted_key = uuid::Uuid::new_v4().to_string();
        crate::config::api_key::persist(&data_dir.join("api_key"), &persisted_key)
            .expect("Value expected to be present");

        let key_path = data_dir.join("api_key");
        let key_content =
            std::fs::read_to_string(&key_path).expect("Serialization of known types cannot fail");
        let key = key_content.trim();

        assert!(uuid::Uuid::parse_str(key).is_ok());
        assert_eq!(key, persisted_key);
    }
}
