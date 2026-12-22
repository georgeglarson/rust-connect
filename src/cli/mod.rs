//! CLI client mode
//!
//! Single Responsibility: the command-line surface for driving the running
//! daemon's REST API. `rust-connect` with no subcommand still runs the
//! daemon; a subcommand (devices, pair, ping, …) talks to the daemon over
//! localhost HTTP instead.

pub mod client;
mod commands;
pub mod output;

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand, ValueEnum};

pub use commands::{browser, execute, open, run};

use crate::config::alerts::{Alert, Occasion};
use crate::config::settings::AppSettings;
use crate::plugins::device_settings::{on_off, DeviceSettingsChange, NotifyAppChange};

/// Default REST API base URL (mirrors `AppSettings::default().api_port` on
/// the loopback bind).
pub const DEFAULT_API_URL: &str = "http://127.0.0.1:9090";

/// Hint appended when the daemon cannot be reached.
pub const UNREACHABLE_HINT: &str =
    text!("is the daemon running? systemctl --user status rust-connect");

#[derive(Parser, Debug, Clone)]
#[command(
    name = "rust-connect",
    version = crate::BUILD_VERSION,
    about = "A modern, API-first reimplementation of KDE Connect in Rust"
)]
pub struct Cli {
    /// Path to configuration file (TOML)
    #[arg(short, long, global = true)]
    pub config: Option<String>,

    /// TCP/UDP port
    #[arg(short, long)]
    pub port: Option<u16>,

    /// API server port
    #[arg(long, global = true)]
    pub api_port: Option<u16>,

    /// Log level
    #[arg(long, value_parser = ["trace", "debug", "info", "warn", "error"])]
    pub log_level: Option<String>,

    /// Device name (default: hostname)
    #[arg(long)]
    pub device_name: Option<String>,

    /// Disable the REST API server
    #[arg(long)]
    pub no_api: bool,

    /// Idle timeout in seconds (0=disabled)
    #[arg(long)]
    pub idle_timeout: Option<u64>,

    /// Daemon REST API base URL (client mode)
    #[arg(long, global = true, env = "RUST_CONNECT_API_URL")]
    pub api_url: Option<String>,

    /// API key (client mode); default: the data-dir api_key file.
    ///
    /// A key passed on the command line is visible to every user on the box
    /// via the process listing (`ps`, `/proc/<pid>/cmdline`). Prefer
    /// `RUST_CONNECT_API_KEY` or the data-dir key file.
    #[arg(long, global = true, env = "RUST_CONNECT_API_KEY")]
    pub api_key: Option<String>,

    /// Machine-readable JSON output (client mode)
    #[arg(long, global = true)]
    pub json: bool,

    /// Client subcommand; omit to run the daemon
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// Show daemon health and device count
    Status,
    /// List known devices
    Devices(DeviceList),
    /// Print this computer's own ID
    Id,
    /// Announce this computer again, for devices that did not show up
    Search,
    /// Stop this computer ringing for a device that looks for it
    Found,
    /// Ask GitHub now whether there is a newer version. Nothing is
    /// downloaded or installed
    CheckForUpdates,
    /// Show or change this computer's name, who can find it, and where else
    /// it announces itself
    Computer {
        /// The name other devices show; "" for this computer's own
        #[arg(long)]
        name: Option<String>,
        /// Let devices that are not paired find this computer
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        visible: Option<bool>,
        /// Show an icon in the desktop's tray
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        tray: Option<bool>,
        /// Have the desktop ask you for keys that ring a device, send it the
        /// clipboard and so on (Plasma, GNOME, Hyprland). Elsewhere, bind
        /// commands like `rust-connect ring NAME` in the desktop's settings
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        shortcuts: Option<bool>,
        /// Have devices connect over the network
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        lan: Option<bool>,
        /// Have devices that are paired in your Bluetooth settings also
        /// connect over Bluetooth
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        bluetooth: Option<bool>,
        /// Have the GSConnect extension of Firefox, Chrome and the like send
        /// pages, links and pictures with this program
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        browser: Option<bool>,
        /// Say when there is a new version. Asks GitHub once an hour. Nothing
        /// about your devices is sent
        #[arg(
            long,
            value_name = "on|off",
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        update_check: Option<bool>,
        /// What tells you of a kind of event: popup, sound, both or
        /// nothing, and a sound file if you like (call=both:/path/ring.ogg)
        #[arg(long, value_name = "KIND=HOW", value_parser = alert)]
        alert: Vec<(Occasion, Alert)>,
        /// Announce it to this IP address or host name too, for a device
        /// on a VPN or a network that blocks broadcasts
        #[arg(long, value_name = "ADDRESS")]
        add_address: Vec<String>,
        /// Stop announcing it to this address
        #[arg(long, value_name = "ADDRESS")]
        remove_address: Vec<String>,
    },
    /// Pair with a device (shows the verification code and waits)
    Pair {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Accept an incoming pairing request without prompting
        #[arg(long)]
        yes: bool,
        /// Reject the device's pairing request, or take back the one sent to it
        #[arg(long, conflicts_with = "yes")]
        cancel: bool,
    },
    /// Show the key and certificate fingerprints of a paired device
    Encryption {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Unpair a device
    Unpair {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Send a ping to a device
    Ping {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// What it shows instead of "Ping!"
        message: Option<String>,
    },
    /// Lock a device that can be locked, such as another computer
    Lock {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Unlock it
    Unlock {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Use another computer as an extra monitor of this one
    ///
    /// This computer needs KRDP (the program krdpserver) for it, the other one
    /// a program for remote desktops, such as KRDC.
    Monitor {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Use it no longer
        #[arg(long)]
        stop: bool,
    },
    /// Show a device's battery
    Battery {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Show a phone's signal, for each SIM
    Signal {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// List a phone's calls since it connected
    Calls {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Stop it ringing instead
        #[arg(long)]
        mute: bool,
    },
    /// List a phone's contacts
    Contacts {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Only those with this in their name, numbers or addresses
        search: Option<String>,
    },
    /// List a device's notifications, or answer one
    Notifications {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        #[command(subcommand)]
        action: Option<NotificationsAction>,
    },
    /// Show a notification on a device
    Notify {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        title: String,
        #[arg(default_value = "")]
        text: String,
        /// Which application it says it is from
        #[arg(long, default_value = "rust-connect")]
        app: String,
    },
    /// List the commands another device offers, or run one
    Run {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Its name or key, from the list
        command: Option<String>,
        /// Open the list on the device's own screen, to change it
        #[arg(long, conflicts_with = "command")]
        edit: bool,
    },
    /// Type on a device
    Type(Keys),
    /// Show what plays on a device, or control it
    Media {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        #[command(flatten)]
        change: PlayerChange,
    },
    /// Show the sound outputs of another computer, or change one
    Volume {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        #[command(flatten)]
        change: OutputChange,
    },
    /// Ring a phone so it can be found
    Ring {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// List the plugins and whether each is on for a device
    Plugins {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Turn one plugin on or off for a device
    Plugin {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Plugin name, as listed by `rust-connect plugins <device-id>`
        name: String,
        #[arg(
            action = clap::ArgAction::Set,
            value_parser = on_off()
        )]
        enabled: bool,
    },
    /// Show or change what is set for a device
    Settings {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        #[command(flatten)]
        change: DeviceSettingsChange,
    },
    /// List the applications whose notifications a device is sent, or change one
    NotifyApps {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// Application to change, named as in the list
        #[arg(requires = "NotifyAppChange")]
        app: Option<String>,
        #[command(flatten)]
        change: NotifyAppChange,
    },
    /// List the commands a device can run on this computer, add or remove one
    Commands {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        #[command(subcommand)]
        change: Option<CommandsChange>,
    },
    /// Send files, links or a text to a device
    Share {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// The files, as paths or file:// URLs, and the links
        #[arg(required_unless_present = "text")]
        files: Vec<PathBuf>,
        /// Send this text
        #[arg(long, conflicts_with_all = ["files", "open"])]
        text: Option<String>,
        /// Ask the device to open the file once it has it
        #[arg(long)]
        open: bool,
    },
    /// List a phone's conversations, read one, send a message, or save a file
    /// from one
    Messages {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        #[command(subcommand)]
        action: Option<MessagesAction>,
    },
    /// Show the files being sent and received, or cancel a transfer
    Transfers {
        /// The number of the transfer to cancel
        #[arg(long, value_name = "NUMBER")]
        cancel: Option<u64>,
    },
    /// Open a device's files in the file manager, mounting them if need be
    Browse {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
        /// The folder to open, by its name, when the device has several
        folder: Option<String>,
    },
    /// Mount a device's files and show where they are
    Mount {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Unmount a device's files
    Unmount {
        /// Device name or ID, or the start of its ID (see `rust-connect devices`)
        device_id: String,
    },
    /// Open Rust Connect, or send files and links to a device that is asked
    /// for on the screen
    ///
    /// What the applications menu and the file managers start. `sms:` links
    /// open a new message, `kdeconnect:` ones a device's files.
    Open {
        items: Vec<PathBuf>,
        /// Send it to this device, without asking
        #[arg(long, value_name = "DEVICE")]
        device: Option<String>,
    },
    /// Keep a detailed log, to attach to a report of something that does not
    /// work
    Report {
        #[command(subcommand)]
        action: ReportAction,
    },
    /// Print what makes a shell complete these commands
    Completion { shell: Shell },
    /// What a command line can go on with. The shells use this.
    #[command(hide = true)]
    Complete {
        #[arg(last = true)]
        words: Vec<String>,
    },
    /// Keep the devices' folders in the file managers' side panels. The
    /// daemon uses this.
    #[command(hide = true)]
    SidePanel {
        root: PathBuf,
        folders: Vec<PathBuf>,
    },
    /// Have browsers start `browser-host`, or not. The daemon uses this.
    #[command(hide = true)]
    BrowserSetup {
        #[arg(action = clap::ArgAction::Set, value_parser = on_off())]
        on: bool,
        data_dir: PathBuf,
    },
    /// Talk to the extension of a browser. The browser starts this.
    #[command(hide = true)]
    BrowserHost,
    /// Add files to the desktop's list of recent files. The daemon uses this.
    #[command(hide = true)]
    RememberFiles { files: Vec<PathBuf> },
    /// Get or set the shared clipboard (default: get)
    Clipboard {
        #[command(subcommand)]
        action: Option<ClipboardAction>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

#[derive(clap::Args, Debug, Clone, Default)]
pub struct DeviceList {
    /// Only those that are paired and connected
    #[arg(long)]
    pub available: bool,
    /// Print their full IDs, one for each line
    #[arg(long)]
    pub ids: bool,
    /// Print their names; after the ID with --ids
    #[arg(long)]
    pub names: bool,
}

#[derive(Subcommand, Debug, Clone)]
pub enum NotificationsAction {
    /// Answer one that takes a reply
    Reply {
        /// Its id from the list, or a part only it has
        id: String,
        text: String,
    },
    /// Press one of its buttons
    Press {
        /// Its id from the list, or a part only it has
        id: String,
        button: String,
    },
    /// Clear it on the device
    Dismiss {
        /// Its id from the list, or a part only it has
        id: String,
    },
}

#[derive(clap::Args, Debug, Clone, Default)]
pub struct Keys {
    /// Device name or ID, or the start of its ID (see `rust-connect devices`)
    pub device_id: String,
    /// The text; "-" reads it from standard input
    #[arg(required_unless_present = "key")]
    pub text: Option<String>,
    /// Press this key, after the text; repeat it for more
    #[arg(long, value_name = "KEY", value_parser = commands::special_keys())]
    pub key: Vec<String>,
    #[arg(long)]
    pub ctrl: bool,
    #[arg(long)]
    pub alt: bool,
    #[arg(long)]
    pub shift: bool,
    /// The key with a logo on it
    #[arg(long = "super")]
    pub super_key: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum PlayerAction {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

#[derive(clap::Args, Debug, Clone, Default)]
pub struct PlayerChange {
    pub action: Option<PlayerAction>,
    /// Which player. Default: the one that plays
    #[arg(long)]
    pub player: Option<String>,
    /// Go on so many seconds, or back with a minus
    #[arg(
        long,
        value_name = "SECONDS",
        allow_negative_numbers = true,
        conflicts_with = "position"
    )]
    pub seek: Option<f64>,
    /// Go to so many seconds from the start
    #[arg(long, value_name = "SECONDS")]
    pub position: Option<f64>,
    /// 0 to 100
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub volume: Option<u8>,
    #[arg(long, value_parser = ["off", "track", "list"])]
    pub repeat: Option<String>,
    #[arg(long, value_name = "on|off", action = clap::ArgAction::Set, value_parser = on_off())]
    pub shuffle: Option<bool>,
}

#[derive(clap::Args, Debug, Clone, Default)]
pub struct OutputChange {
    /// How loud, 0 to 100
    #[arg(value_parser = clap::value_parser!(u8).range(0..=100))]
    pub level: Option<u8>,
    /// Which output, from the list. Default: the one in use
    #[arg(long, value_name = "NAME")]
    pub output: Option<String>,
    #[arg(long, value_name = "on|off", action = clap::ArgAction::Set, value_parser = on_off())]
    pub mute: Option<bool>,
    /// Make it the one the computer uses
    #[arg(long = "use", requires = "output")]
    pub r#use: bool,
}

#[derive(Subcommand, Debug, Clone)]
pub enum CommandsChange {
    /// Add a command
    Add {
        /// What the device shows
        name: String,
        /// What `/bin/sh -c` runs here. Not needed for lock, restart,
        /// log out, power off and suspend
        command: Option<String>,
        /// Change the command with this key, from the list, instead
        #[arg(long)]
        key: Option<String>,
    },
    /// Remove a command
    Remove {
        /// Its key, from the list
        key: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum MessagesAction {
    /// Print a conversation
    Show {
        /// Its number, from the list
        conversation: i64,
        /// Only the last so many messages
        #[arg(long, default_value_t = 20)]
        last: usize,
    },
    /// Send a message
    #[command(group = clap::ArgGroup::new("who").required(true))]
    Send {
        /// What it says. Can be left out when a file goes with it
        #[arg(required_unless_present = "file", default_value = "")]
        text: String,
        /// Number to send it to; repeat it for a group
        #[arg(long, group = "who", value_name = "NUMBER")]
        to: Vec<String>,
        /// Conversation to send it to, by its number from the list
        #[arg(long, group = "who", value_name = "NUMBER")]
        conversation: Option<i64>,
        /// File to go with it; repeat it for more
        #[arg(long, value_name = "PATH")]
        file: Vec<PathBuf>,
        /// SIM to use, as the phone numbers them
        #[arg(long)]
        sim: Option<i32>,
    },
    /// Save a picture or file from a message
    Save {
        /// Its number, as `show` prints it
        file: i64,
        /// Where to
        path: PathBuf,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ReportAction {
    /// Start it. Then do what does not work
    Start,
    /// End it and write it to a file
    ///
    /// The names of this computer, its user and the devices are left out.
    /// Look through it before you give it away: the names of files and of
    /// what is played can be in it.
    Save {
        #[arg(default_value = "rust-connect-log.txt")]
        file: PathBuf,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ClipboardAction {
    /// Print the current clipboard content
    Get,
    /// Set the clipboard content on connected devices
    Set {
        /// Text to put on the clipboard
        text: String,
    },
    /// Send the clipboard, text or a file, to one device
    Send {
        /// Device name or ID, or the start of its ID
        device_id: String,
        /// Send this text instead
        text: Option<String>,
    },
    /// Put the last text a device sent on the clipboard here
    Take {
        /// Device name or ID, or the start of its ID
        device_id: String,
    },
}

/// Client-mode failure, classified by exit code.
#[derive(Debug)]
pub enum CliError {
    /// Transport-level failure (connection refused, timeout) — exit 2.
    Unreachable(String),
    /// The daemon answered with an error envelope or non-2xx status — exit 1.
    Api(String),
    /// Local usage error (unreadable file, missing API key) — exit 1.
    Usage(String),
    /// Writing output failed — exit 1.
    Io(std::io::Error),
}

impl CliError {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Unreachable(_) => 2,
            Self::Api(_) | Self::Usage(_) | Self::Io(_) => 1,
        }
    }

    /// What went wrong, in the user's language where it is one of ours.
    pub fn why(&self) -> String {
        match self {
            Self::Unreachable(why) | Self::Api(why) | Self::Usage(why) => {
                crate::l10n::text(why).to_string()
            }
            Self::Io(error) => error.to_string(),
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&tr!("error: {why}", why = self.why()))?;
        match self {
            Self::Unreachable(_) => write!(f, "\n{}", crate::l10n::text(UNREACHABLE_HINT)),
            _ => Ok(()),
        }
    }
}

impl std::error::Error for CliError {}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Resolved client-mode connection settings.
pub struct ClientOpts {
    pub api_url: String,
    pub api_key: String,
}

impl Cli {
    /// Resolve the API base URL and key for client mode: `--api-url` /
    /// `RUST_CONNECT_API_URL` (clap `env` already folded into the field),
    /// then `--api-key` / `RUST_CONNECT_API_KEY`, then the daemon's own
    /// config (api_bind/api_port for the URL, api_keys or the data-dir key
    /// file for auth), then the default data-dir `api_key` file the daemon
    /// persists on first run. The config is the `--config` file, or else
    /// the default `config.toml` when it exists, as the daemon reads it.
    pub fn resolve_client_opts(&self) -> Result<ClientOpts, CliError> {
        self.resolve_client_opts_with(&AppSettings::config_path())
    }

    /// `resolve_client_opts`, with the default config file at `default_config`.
    fn resolve_client_opts_with(&self, default_config: &Path) -> Result<ClientOpts, CliError> {
        // With the address and the key both given, nothing is taken from
        // the default file, so a broken one does not stand in the way.
        let flags_say_all =
            (self.api_url.is_some() || self.api_port.is_some()) && self.api_key.is_some();
        let file_settings =
            match &self.config {
                Some(path) => Some(AppSettings::load_from_file(&PathBuf::from(path)).map_err(
                    |e| CliError::Usage(tr!("cannot read --config {path}: {why}", path, why = e)),
                )?),
                // The daemon started without --config (as the systemd unit
                // starts it) reads this file: so must its client, or it looks
                // for the daemon on another port or with another key.
                None if !flags_say_all && default_config.exists() => Some(
                    AppSettings::load_from_file(&default_config.to_path_buf()).map_err(|e| {
                        CliError::Usage(tr!(
                            "cannot read {path}: {why}",
                            path = default_config.display(),
                            why = e
                        ))
                    })?,
                ),
                None => None,
            };

        let api_url = self.api_url.clone().unwrap_or_else(|| {
            // Explicit flag beats config file; config beats the default.
            self.api_port
                .map(|p| format!("http://127.0.0.1:{p}"))
                .or_else(|| file_settings.as_ref().map(AppSettings::local_url))
                .unwrap_or_else(|| DEFAULT_API_URL.to_string())
        });
        let api_key = match &self.api_key {
            Some(key) => key.clone(),
            None => {
                let from_config = file_settings
                    .as_ref()
                    .and_then(|s| s.api_keys.first().cloned());
                let data_dir = file_settings
                    .as_ref()
                    .map(|s| s.data_dir.clone())
                    .unwrap_or_else(default_data_dir);
                // The key file is only the fallback: with a key in the
                // config, a broken key file must not stop the CLI.
                let from_key_file = match from_config {
                    Some(_) => None,
                    None => read_api_key_file(&data_dir)?,
                };
                from_config.or(from_key_file).ok_or_else(|| {
                    CliError::Usage(tr!(
                        "no API key: pass --api-key, set RUST_CONNECT_API_KEY, \
                         or start the daemon once so it writes {path}",
                        path = data_dir.join("api_key").display()
                    ))
                })?
            }
        };
        Ok(ClientOpts { api_url, api_key })
    }
}

/// The daemon's data directory: `RUST_CONNECT_DATA_DIR` when set (tests,
/// portable installs), otherwise the platform data dir — same rule as
/// `AppSettings::default`.
fn default_data_dir() -> PathBuf {
    std::env::var_os("RUST_CONNECT_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_dir()
                .unwrap_or_else(|| PathBuf::from(".data"))
                .join("rust-connect")
        })
}

/// Read the persisted API key from `<data_dir>/api_key` (whitespace-trimmed).
///
/// A MISSING key file is not an error: the daemon writes it on first
/// run, so "start the daemon once" is the right advice. A key file that
/// exists but is empty or unreadable is a different matter — the same
/// advice would not help, so it is reported as a usage error.
fn read_api_key_file(data_dir: &Path) -> Result<Option<String>, CliError> {
    let path = data_dir.join("api_key");
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(CliError::Usage(tr!(
                "cannot read the API key file {path}: {why}",
                path = path.display(),
                why = e
            )));
        }
    };
    let key = content.trim();
    if key.is_empty() {
        return Err(CliError::Usage(tr!(
            "the API key file {path} is empty",
            path = path.display()
        )));
    }
    // The daemon takes nothing else from this file.
    if uuid::Uuid::parse_str(key).is_err() {
        return Err(CliError::Usage(tr!(
            "cannot read the API key file {path}: {why}",
            path = path.display(),
            why = "there is no valid key in it; restart the service, which writes a new one"
        )));
    }
    Ok(Some(key.to_string()))
}

/// `ping=sound`, `call=both:/path/ring.ogg`.
fn alert(text: &str) -> Result<(Occasion, Alert), String> {
    let (kind, how) = text.split_once('=').ok_or("there is no = in it")?;
    let occasion = Occasion::from_str(kind, true).map_err(|_| {
        let kinds = Occasion::value_variants().iter();
        let kinds = kinds.filter_map(|kind| Some(kind.to_possible_value()?.get_name().to_string()));
        format!("the kinds are {}", kinds.collect::<Vec<_>>().join(", "))
    })?;
    let (how, sound_file) = how.split_once(':').unwrap_or((how, ""));
    let (popup, sound) = match how {
        "popup" => (true, false),
        "sound" => (false, true),
        "both" => (true, true),
        "nothing" => (false, false),
        _ => return Err("it is popup, sound, both or nothing".to_string()),
    };
    let sound_file = sound_file.to_string();
    let alert = Alert {
        popup,
        sound,
        sound_file,
    };
    Ok((occasion, alert))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(args)
    }

    #[test]
    fn test_no_subcommand_is_daemon_mode() {
        let cli = parse(&["rust-connect"]).expect("parse");
        assert!(cli.command.is_none());
        let cli = parse(&["rust-connect", "--port", "1716", "--no-api"]).expect("parse");
        assert!(cli.command.is_none());
        assert_eq!(cli.port, Some(1716));
        assert!(cli.no_api);
    }

    #[test]
    fn test_subcommands_parse() {
        let cli = parse(&["rust-connect", "status"]).expect("parse");
        assert!(matches!(cli.command, Some(Command::Status)));

        let cli = parse(&["rust-connect", "devices"]).expect("parse");
        assert!(matches!(cli.command, Some(Command::Devices(_))));

        let cli = parse(&["rust-connect", "pair", "abc123"]).expect("parse");
        match cli.command {
            Some(Command::Pair { device_id, .. }) => assert_eq!(device_id, "abc123"),
            other => panic!("expected pair, got {other:?}"),
        }

        let cli = parse(&["rust-connect", "pair", "abc123", "--cancel"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Pair { cancel: true, .. })
        ));
        assert!(parse(&["rust-connect", "pair", "abc123", "--yes", "--cancel"]).is_err());

        let cli = parse(&["rust-connect", "encryption", "abc123"]).expect("parse");
        assert!(matches!(cli.command, Some(Command::Encryption { .. })));

        let cli = parse(&["rust-connect", "unpair", "abc123"]).expect("parse");
        assert!(matches!(cli.command, Some(Command::Unpair { .. })));

        let cli = parse(&["rust-connect", "ping", "abc123"]).expect("parse");
        assert!(matches!(cli.command, Some(Command::Ping { .. })));

        let cli = parse(&["rust-connect", "ring", "abc123"]).expect("parse");
        assert!(matches!(cli.command, Some(Command::Ring { device_id }) if device_id == "abc123"));

        let cli = parse(&["rust-connect", "share", "abc123", "/tmp/f.pdf"]).expect("parse");
        match cli.command {
            Some(Command::Share {
                device_id,
                files,
                open,
                text: None,
            }) => {
                assert_eq!(device_id, "abc123");
                assert_eq!(files, [PathBuf::from("/tmp/f.pdf")]);
                assert!(!open);
            }
            other => panic!("expected share, got {other:?}"),
        }
    }

    #[test]
    fn test_plugins_subcommand_parses() {
        let cli = parse(&["rust-connect", "plugins", "abc123"]).expect("parse");
        match cli.command {
            Some(Command::Plugins { device_id }) => assert_eq!(device_id, "abc123"),
            other => panic!("expected plugins, got {other:?}"),
        }
    }

    #[test]
    fn test_plugin_subcommand_parses_on_and_off() {
        for (state, enabled) in [("on", true), ("off", false)] {
            let cli =
                parse(&["rust-connect", "plugin", "abc123", "battery", state]).expect("parse");
            match cli.command {
                Some(Command::Plugin {
                    device_id,
                    name,
                    enabled: parsed,
                }) => {
                    assert_eq!(device_id, "abc123");
                    assert_eq!(name, "battery");
                    assert_eq!(parsed, enabled, "{state}");
                }
                other => panic!("expected plugin, got {other:?}"),
            }
        }
    }

    /// The two plugin subcommands say what they do, and the plugin
    /// argument says where its names come from.
    #[test]
    fn test_plugin_subcommands_say_what_they_do() {
        use clap::CommandFactory;
        let said = |text: Option<&clap::builder::StyledStr>| text.map(ToString::to_string);
        let mut command = Cli::command();
        let plugins = command
            .find_subcommand_mut("plugins")
            .expect("Value expected to be present");
        assert_eq!(
            said(plugins.get_about()),
            Some("List the plugins and whether each is on for a device".to_string())
        );
        let plugin = command
            .find_subcommand_mut("plugin")
            .expect("Value expected to be present");
        assert_eq!(
            said(plugin.get_about()),
            Some("Turn one plugin on or off for a device".to_string())
        );
        let name = plugin
            .get_arguments()
            .find(|argument| argument.get_id() == "name")
            .expect("Value expected to be present");
        assert_eq!(
            said(name.get_help()),
            Some("Plugin name, as listed by `rust-connect plugins <device-id>`".to_string())
        );
    }

    /// `on` and `off` are the only states the third argument takes. Each
    /// is a usage error: clap refuses it before any request is made.
    #[test]
    fn test_plugin_subcommand_takes_only_on_or_off() {
        for state in ["maybe", "true", "1", "", "ON", "On", " on", "off "] {
            let err = parse(&["rust-connect", "plugin", "abc123", "battery", state])
                .expect_err("only `on` and `off` parse");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::InvalidValue,
                "{state:?}"
            );
            assert_eq!(err.exit_code(), 2, "{state:?}: a usage error");
        }
        // A missing state is a usage error too.
        let err = parse(&["rust-connect", "plugin", "abc123", "battery"])
            .expect_err("the state is required");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn test_clipboard_actions() {
        let cli = parse(&["rust-connect", "clipboard"]).expect("parse");
        match cli.command {
            Some(Command::Clipboard { action }) => assert!(action.is_none()),
            other => panic!("expected clipboard, got {other:?}"),
        }

        let cli = parse(&["rust-connect", "clipboard", "get"]).expect("parse");
        match cli.command {
            Some(Command::Clipboard {
                action: Some(ClipboardAction::Get),
            }) => {}
            other => panic!("expected clipboard get, got {other:?}"),
        }

        let cli = parse(&["rust-connect", "clipboard", "set", "hello world"]).expect("parse");
        match cli.command {
            Some(Command::Clipboard {
                action: Some(ClipboardAction::Set { text }),
            }) => assert_eq!(text, "hello world"),
            other => panic!("expected clipboard set, got {other:?}"),
        }
    }

    #[test]
    fn test_client_flags_work_before_and_after_subcommand() {
        let cli = parse(&["rust-connect", "--json", "devices"]).expect("parse");
        assert!(cli.json);
        let cli = parse(&["rust-connect", "devices", "--json"]).expect("parse");
        assert!(cli.json);

        let cli = parse(&[
            "rust-connect",
            "devices",
            "--api-url",
            "http://127.0.0.1:1234",
            "--api-key",
            "k",
        ])
        .expect("parse");
        assert_eq!(cli.api_url.as_deref(), Some("http://127.0.0.1:1234"));
        assert_eq!(cli.api_key.as_deref(), Some("k"));
    }

    #[test]
    fn test_unknown_subcommand_rejected() {
        assert!(parse(&["rust-connect", "frobnicate"]).is_err());
    }

    #[test]
    fn test_resolve_opts_flag_wins_and_defaults_apply() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let no_config = temp.path().join("config.toml");
        let cli = parse(&["rust-connect", "devices", "--api-key", "flag-key"]).expect("parse");
        let opts = cli.resolve_client_opts_with(&no_config).expect("resolve");
        assert_eq!(opts.api_key, "flag-key");
        assert_eq!(opts.api_url, DEFAULT_API_URL);
    }

    /// Without --config the daemon reads the default config.toml
    /// (bootstrap::load_settings), so the CLI finds it there too: on the
    /// port and with the key that file gives.
    #[test]
    fn test_resolve_opts_reads_the_default_config_as_the_daemon_does() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        std::fs::create_dir_all(&data_dir).expect("data dir");
        let key = "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
        std::fs::write(data_dir.join("api_key"), key).expect("key file");
        let config = temp.path().join("config.toml");
        std::fs::write(
            &config,
            format!(
                "api_port = 19191\ndata_dir = {:?}\n",
                data_dir.display().to_string()
            ),
        )
        .expect("config");

        let cli = parse(&["rust-connect", "devices"]).expect("parse");
        let opts = cli.resolve_client_opts_with(&config).expect("resolve");
        assert_eq!(opts.api_url, "http://127.0.0.1:19191");
        assert_eq!(opts.api_key, key);

        // Flags still win over it.
        let cli = parse(&["rust-connect", "devices", "--api-port", "9191"]).expect("parse");
        let opts = cli.resolve_client_opts_with(&config).expect("resolve");
        assert_eq!(opts.api_url, "http://127.0.0.1:9191");
        let cli = parse(&["rust-connect", "devices", "--api-url", "http://h:1"]).expect("parse");
        let opts = cli.resolve_client_opts_with(&config).expect("resolve");
        assert_eq!(opts.api_url, "http://h:1");

        // And --config names another file instead.
        let other = temp.path().join("other.toml");
        std::fs::write(&other, "api_port = 9393\napi_keys = [\"other-key\"]\n").expect("other");
        let other = other.to_str().expect("utf-8 path");
        let cli = parse(&["rust-connect", "devices", "--config", other]).expect("parse");
        let opts = cli.resolve_client_opts_with(&config).expect("resolve");
        assert_eq!(opts.api_url, "http://127.0.0.1:9393");
        assert_eq!(opts.api_key, "other-key");
    }

    /// A default config.toml the daemon could not start with is reported,
    /// not passed over for the defaults.
    #[test]
    fn test_resolve_opts_reports_a_broken_default_config() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let config = temp.path().join("config.toml");
        std::fs::write(&config, "api_port = \"not a port\"\n").expect("config");
        let cli = parse(&["rust-connect", "devices", "--api-key", "k"]).expect("parse");
        // ClientOpts holds the key, so it has no Debug for expect_err.
        let Err(err) = cli.resolve_client_opts_with(&config) else {
            panic!("a broken config is an error");
        };
        assert!(
            err.to_string().contains(&config.display().to_string()),
            "unexpected error: {err}"
        );

        // Unless the flags say all the file would.
        let cli = parse(&[
            "rust-connect",
            "devices",
            "--api-port",
            "9191",
            "--api-key",
            "k",
        ])
        .expect("parse");
        let opts = cli.resolve_client_opts_with(&config).expect("resolve");
        assert_eq!(opts.api_url, "http://127.0.0.1:9191");
        assert_eq!(opts.api_key, "k");
    }

    /// Without a key, the advice names the key file of the data dir the
    /// config gives, which is where it was looked for.
    #[test]
    fn test_resolve_opts_missing_key_names_the_configs_data_dir() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        let config = temp.path().join("config.toml");
        std::fs::write(
            &config,
            format!("data_dir = {:?}\n", data_dir.display().to_string()),
        )
        .expect("config");
        let cli = parse(&["rust-connect", "devices"]).expect("parse");
        let Err(err) = cli.resolve_client_opts_with(&config) else {
            panic!("there is no key");
        };
        let key_file = data_dir.join("api_key").display().to_string();
        assert!(
            err.to_string().contains(&key_file),
            "unexpected error: {err}"
        );
    }

    /// A key in the config is used even when the data dir's key file is
    /// broken: the key file is only the fallback.
    #[test]
    fn test_resolve_opts_config_key_wins_over_a_broken_key_file() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        std::fs::create_dir_all(&data_dir).expect("data dir");
        std::fs::write(data_dir.join("api_key"), "  \n").expect("empty key file");
        let config = temp.path().join("config.toml");
        std::fs::write(
            &config,
            format!(
                "api_keys = [\"config-key\"]\ndata_dir = {:?}\n",
                data_dir.display().to_string()
            ),
        )
        .expect("config");
        let cli = parse(&[
            "rust-connect",
            "devices",
            "--config",
            config.to_str().expect("utf-8 path"),
        ])
        .expect("parse");

        let opts = cli
            .resolve_client_opts()
            .expect("the config key must be used");
        assert_eq!(opts.api_key, "config-key");
    }

    #[test]
    fn test_read_api_key_file() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        // A missing key file is not an error: the daemon writes it on
        // first run, so the CLI's advice stands.
        assert!(read_api_key_file(temp.path())
            .expect("a missing key file is not an error")
            .is_none());

        std::fs::write(
            temp.path().join("api_key"),
            "  6f9619ff-8b86-4d01-b42d-00cf4fc964ff\n",
        )
        .expect("write");
        assert_eq!(
            read_api_key_file(temp.path())
                .expect("a readable key file is not an error")
                .as_deref(),
            Some("6f9619ff-8b86-4d01-b42d-00cf4fc964ff")
        );
    }

    /// rest-g3: an empty key file is a broken key file, not a missing
    /// one — the advice to "start the daemon once" would not help.
    #[test]
    fn test_read_api_key_file_empty_is_an_error() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        std::fs::write(temp.path().join("api_key"), "  \n").expect("write");
        let err = read_api_key_file(temp.path()).expect_err("an empty key file is an error");
        assert!(
            err.to_string().contains("is empty"),
            "unexpected error: {err}"
        );
    }

    /// The service would refuse what is in it, and not say why.
    #[test]
    fn test_read_api_key_file_without_a_key_is_an_error() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        std::fs::write(temp.path().join("api_key"), "3f2a\u{fffd}broken").expect("write");
        let err = read_api_key_file(temp.path()).expect_err("a damaged key file is an error");
        assert!(
            err.to_string().contains("cannot read the API key file")
                && !err.to_string().contains("3f2a"),
            "unexpected error: {err}"
        );
    }

    /// rest-g3: a key file that exists but cannot be read is a broken
    /// key file too — and "start the daemon once" would not help
    /// either.
    #[cfg(unix)]
    #[test]
    fn test_read_api_key_file_unreadable_is_an_error() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::TempDir::new().expect("tempdir");
        let path = temp.path().join("api_key");
        std::fs::write(&path, "some-key").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        if std::fs::read_to_string(&path).is_ok() {
            // The read would succeed and the test would prove nothing.
            eprintln!("skipped: root ignores the permissions");
            return;
        }

        let err = read_api_key_file(temp.path()).expect_err("an unreadable key file is an error");
        assert!(
            err.to_string().contains("cannot read the API key file"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_exit_codes() {
        assert_eq!(CliError::Unreachable("x".into()).exit_code(), 2);
        assert_eq!(CliError::Api("x".into()).exit_code(), 1);
        assert_eq!(CliError::Usage("x".into()).exit_code(), 1);
        assert!(CliError::Unreachable("x".into())
            .to_string()
            .contains("systemctl --user status rust-connect"));
    }
}
