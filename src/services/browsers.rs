//! What lets the GSConnect extension of a browser reach this daemon
//!
//! Single Responsibility: the files by which browsers know the program
//! behind that extension. Firefox and the relatives of Chromium start it and
//! talk to it ("native messaging"); `cli::commands::browser` is the talking.
//!
//! The extension is the one of GSConnect, in the stores of Firefox and
//! Chrome: it sends a page, link or picture to a device. It is told of one
//! program by name, so here that is this one.
//!
//! The program is a script in the daemon's own folder. The files for the
//! browsers are where the packaged service cannot write, so the daemon has
//! the command `rust-connect browser-setup` do it outside its sandbox.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::config::{api_key, settings::AppSettings};
use crate::utils::errors::{Error, Result};
use crate::utils::replace_file::replace_file;

/// What runs [`Folders::set`].
pub const COMMAND: &str = "browser-setup";

/// The program, as the extension asks for it.
const NAME: &str = "org.gnome.shell.extensions.gsconnect";
const FIREFOX: &str = "gsconnect@andyholmes.github.io";
const CHROME: &str = "chrome-extension://jfnifeihccihocjbfcfhicmmgpjicaec/";

/// Below the folder for settings. Those that are not there are no browsers
/// of this user.
const CHROMIUMS: [&str; 13] = [
    "chromium",
    "google-chrome",
    "google-chrome-beta",
    "google-chrome-unstable",
    "BraveSoftware/Brave-Browser",
    "BraveSoftware/Brave-Browser-Beta",
    "BraveSoftware/Brave-Browser-Nightly",
    "microsoft-edge",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "vivaldi",
    "vivaldi-snapshot",
    "opera",
];

/// The user's folders.
pub struct Folders {
    pub home: PathBuf,
    pub config: PathBuf,
    /// This program's own.
    pub data: PathBuf,
}

/// A browser starts the program from a folder of its own, so this is the whole
/// path.
fn data_of(settings: &AppSettings) -> PathBuf {
    let data = &settings.data_dir;
    std::path::absolute(data).unwrap_or_else(|_| data.clone())
}

/// Whether the extension reaches this daemon.
pub(super) fn is_on(settings: &AppSettings) -> bool {
    Folders::of_user(data_of(settings)).is_some_and(|folders| folders.is_on())
}

/// Have it reach this daemon, or not.
pub(super) async fn set(settings: &AppSettings, on: bool) -> Result<()> {
    let data = data_of(settings);
    if on {
        write_program(settings)?;
    }
    if cfg!(any(test, feature = "test-helpers")) {
        if let Some(folders) = Folders::of_user(data) {
            folders.set(on)?;
        }
    } else {
        let wanted = if on { "on" } else { "off" };
        let args = [COMMAND.into(), wanted.into(), data.into()];
        crate::utils::outside::run_this_program(args.into()).await;
    }
    if is_on(settings) == on {
        return if on { Ok(()) } else { remove_program(settings) };
    }
    let why = if on {
        "no browser of yours was found that takes it: start the browser once, then turn this on"
    } else {
        "the files for the browsers could not be removed"
    };
    Err(Error::ServiceUnavailable(why.to_string()))
}

/// What browsers start, below `data`. They add arguments that are not ours.
fn program(data: &Path) -> PathBuf {
    data.join("browser-host")
}

/// What the daemon listens on, its key and where this program is may be
/// others since it ran before.
pub(crate) fn keep_current(settings: &AppSettings) {
    if !program(&settings.data_dir).exists() {
        return;
    }
    if let Err(error) = write_program(settings) {
        tracing::warn!(%error, event = "browser_program_failed", "The browser's way to this program may be outdated");
    }
}

fn write_program(settings: &AppSettings) -> Result<()> {
    let data = &data_of(settings);
    let at = program(data);
    let this = crate::utils::outside::this_program()?;
    // It finds the key that the daemon made itself.
    let key = settings.api_keys.first();
    let key = key.filter(|key| api_key::read_valid(data).as_ref() != Some(key));
    let script = match settings.local_url() {
        Some(url) => script(data, &url, key.map(String::as_str), &this),
        // The daemon cannot listen, so nobody it could ask is the daemon.
        None => "#!/bin/sh\nexit 1\n".to_string(),
    };
    replace_file(&at, &script)?;
    std::fs::set_permissions(&at, PermissionsExt::from_mode(0o700))?;
    Ok(())
}

fn remove_program(settings: &AppSettings) -> Result<()> {
    match std::fs::remove_file(program(&settings.data_dir)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn script(data: &Path, url: &str, key: Option<&str>, this: &Path) -> String {
    let quoted = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let key = match key {
        Some(key) => format!("export RUST_CONNECT_API_KEY={}", quoted(key)),
        // One that the browser was started with may be for something else.
        None => "unset RUST_CONNECT_API_KEY".to_string(),
    };
    format!(
        "#!/bin/sh\n\
         export RUST_CONNECT_DATA_DIR={}\n\
         export RUST_CONNECT_API_URL={}\n\
         {}\n\
         exec {} browser-host\n",
        quoted(&data.to_string_lossy()),
        quoted(url),
        key,
        quoted(&this.to_string_lossy()),
    )
}

impl Folders {
    pub fn of_user(data: PathBuf) -> Option<Self> {
        // Never the browsers of whoever runs the tests.
        if cfg!(any(test, feature = "test-helpers")) {
            let (home, config) = (data.join("home"), data.join("config"));
            return Some(Self { home, config, data });
        }
        Some(Self {
            home: dirs::home_dir()?,
            config: dirs::config_dir()?,
            data,
        })
    }

    /// The file for each browser, and who may use it as that browser has it.
    fn files(&self) -> Vec<(PathBuf, &'static str, &'static str)> {
        let file = format!("{NAME}.json");
        let firefoxes = [
            self.home.join(".mozilla"),
            self.config.join("mozilla"),
            self.home.join(".librewolf"),
        ];
        let firefoxes = firefoxes.into_iter().filter(|folder| folder.is_dir());
        let firefoxes = firefoxes.map(|folder| {
            let path = folder.join("native-messaging-hosts").join(&file);
            (path, "allowed_extensions", FIREFOX)
        });
        let chromiums = CHROMIUMS.iter().map(|name| self.config.join(name));
        let chromiums = chromiums.filter(|folder| folder.is_dir());
        let chromiums = chromiums.map(|folder| {
            let path = folder.join("NativeMessagingHosts").join(&file);
            (path, "allowed_origins", CHROME)
        });
        firefoxes.chain(chromiums).collect()
    }

    fn is_ours(&self, file: &Path) -> bool {
        let named = std::fs::read(file).ok();
        let named = named.and_then(|n| serde_json::from_slice::<serde_json::Value>(&n).ok());
        named.is_some_and(|named| {
            named["path"].as_str().map(Path::new) == Some(&program(&self.data))
        })
    }

    /// Whether the extension reaches this daemon, in one browser at least.
    pub fn is_on(&self) -> bool {
        self.files().iter().any(|(file, ..)| self.is_ours(file))
    }

    /// Have it reach this daemon, or nothing any more. What GSConnect put
    /// there is replaced when turned on, and left alone when turned off. A
    /// browser that cannot be told does not keep the others from it.
    pub fn set(&self, on: bool) -> io::Result<()> {
        let mut all = Ok(());
        if !on {
            for (file, ..) in self.files() {
                if self.is_ours(&file) {
                    all = all.and(std::fs::remove_file(file));
                }
            }
            return all;
        }
        for (file, who, extension) in self.files() {
            let host = serde_json::json!({
                "name": NAME,
                "description": "Rust Connect, for the GSConnect extension",
                "path": program(&self.data),
                "type": "stdio",
                who: [extension],
            });
            all = all.and(replace_file(&file, &format!("{host:#}\n")));
        }
        all
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_browsers_there_are_know_the_program_until_it_is_turned_off() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let at = |path: &str| root.join(path);
        let folders = Folders {
            home: at("home"),
            config: at("config"),
            data: at("data"),
        };
        folders.set(true).unwrap();
        assert!(!folders.is_on(), "no browser");
        std::fs::create_dir_all(at("home/.mozilla")).unwrap();
        std::fs::create_dir_all(at("config/BraveSoftware/Brave-Browser")).unwrap();
        folders.set(true).unwrap();
        assert!(folders.is_on());
        assert!(!at("config/chromium").exists());

        let read = |path: &str| {
            let text = std::fs::read(at(path)).unwrap();
            serde_json::from_slice::<serde_json::Value>(&text).unwrap()
        };
        let firefox =
            "home/.mozilla/native-messaging-hosts/org.gnome.shell.extensions.gsconnect.json";
        let brave = "config/BraveSoftware/Brave-Browser/NativeMessagingHosts/org.gnome.shell.extensions.gsconnect.json";
        let program = at("data/browser-host");
        assert_eq!(read(firefox)["allowed_extensions"][0], FIREFOX);
        assert_eq!(read(firefox)["path"], program.to_str().unwrap());
        assert_eq!(read(firefox)["type"], "stdio");
        assert_eq!(read(firefox)["name"], NAME);
        assert_eq!(read(brave)["allowed_origins"][0], CHROME);
        assert!(read(brave).get("allowed_extensions").is_none());
        // One that cannot be told does not keep the others from it.
        folders.set(false).unwrap();
        std::fs::create_dir_all(at("config/google-chrome")).unwrap();
        for browser in ["google-chrome", "BraveSoftware/Brave-Browser"] {
            let hosts = at(&format!("config/{browser}/NativeMessagingHosts"));
            let _ = std::fs::remove_dir_all(&hosts);
            if browser == "google-chrome" {
                std::fs::write(&hosts, "no folder").unwrap();
            }
        }
        folders.set(true).unwrap_err();
        assert!(at(firefox).exists() && at(brave).exists());
        // Nor does one whose file cannot be removed.
        if !crate::utils::test_support::bypasses_readonly_dir() {
            let hosts = at(firefox).parent().unwrap().to_path_buf();
            let may =
                |mode| std::fs::set_permissions(&hosts, PermissionsExt::from_mode(mode)).unwrap();
            may(0o500);
            folders.set(false).unwrap_err();
            may(0o700);
            assert!(at(firefox).exists() && !at(brave).exists());
        } else {
            eprintln!("skipped: this process writes into a read-only directory");
        }
        // GSConnect came back for one of them.
        std::fs::write(at(brave), r#"{"path":"/gsconnect"}"#).unwrap();
        folders.set(false).unwrap();
        assert!(!folders.is_on());
        assert!(!at(firefox).exists() && at(brave).exists());
        folders.set(false).unwrap();
    }

    #[test]
    fn the_program_reaches_the_daemon_as_it_is_now() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_path_buf();
        let mut settings = AppSettings::default().with_data_dir(data.clone());
        let read = || std::fs::read_to_string(program(&data)).ok();
        keep_current(&settings);
        assert_eq!(read(), None, "only when it is on");

        settings.api_keys.clear();
        settings.ensure_api_key();
        write_program(&settings).unwrap();
        // One that the browser was started with is not for this daemon.
        assert!(read().unwrap().contains("\nunset RUST_CONNECT_API_KEY\n"));
        let mode = std::fs::metadata(program(&data))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);

        // Another start, with a key of the user's and another port.
        settings.api_keys = vec!["it's".to_string(), "other".to_string()];
        settings.api_port = 9191;
        keep_current(&settings);
        let this = std::env::current_exe().unwrap();
        let expected = format!(
            "#!/bin/sh\nexport RUST_CONNECT_DATA_DIR='{}'\nexport RUST_CONNECT_API_URL='http://127.0.0.1:9191'\nexport RUST_CONNECT_API_KEY='it'\\''s'\nexec '{}' browser-host\n",
            data.display(),
            this.display()
        );
        assert_eq!(read().unwrap(), expected);

        // Not where it was, nor anywhere else, while it can listen nowhere.
        // That it is on is not forgotten.
        settings.api_bind = "192.0.2.1".to_string();
        keep_current(&settings);
        assert_eq!(read().unwrap(), "#!/bin/sh\nexit 1\n");
        settings.api_bind = "127.0.0.1".to_string();
        keep_current(&settings);
        assert_eq!(read().unwrap(), expected);
        remove_program(&settings).unwrap();
        remove_program(&settings).unwrap();
        assert_eq!(read(), None);
    }

    #[test]
    fn browsers_are_told_whole_paths() {
        let settings = AppSettings::default().with_data_dir("some/data".into());
        let here = std::env::current_dir().unwrap();
        assert_eq!(data_of(&settings), here.join("some/data"));
    }
}
