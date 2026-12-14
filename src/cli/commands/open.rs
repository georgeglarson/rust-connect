//! What the desktop hands to this program
//!
//! Single Responsibility: open the web page signed in, and take the files
//! and links the applications menu, the file managers and other programs
//! pass on. Nobody looks at a terminal then: questions and outcomes are
//! popups.

use std::io::{IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{envelope_data, fetch_all_devices, files, is_paired, list_in, output, share};
use crate::cli::client::{percent_encode, ApiClient};
use crate::cli::CliError;
use crate::plugins::desktop_popup::{DesktopPopups, Popup, Stays};

/// How long a service that was just started may take to answer.
const START: Duration = Duration::from_secs(20);

/// The user, as far as a program without a window has them.
pub trait Screen {
    /// Which of `devices` to send `what` to; `None` if the question was
    /// closed.
    fn ask(&mut self, what: &str, devices: &[String]) -> Result<Option<usize>, CliError>;
    fn tell(&mut self, summary: &str, body: &str);
    /// Hand an address or a folder to the program for it.
    fn open(&mut self, address: &str) -> Result<(), CliError>;
    /// Have the daemon started, if it can be.
    fn start_daemon(&mut self) -> bool;
}

/// One of the devices something can be sent to.
#[derive(Clone)]
struct Choice {
    id: String,
    name: String,
    phone: bool,
}

/// What the items are, when they are not simply to be sent.
#[derive(Debug, PartialEq)]
enum Wanted {
    Page,
    /// A new message, as the page has it in its address.
    Message(String),
    /// The files of a device, and which of its folders.
    Files(String, PathBuf),
    Send,
}

/// `connect` finds the daemon; it cannot before the daemon's first start,
/// which makes the API key.
pub fn open(
    connect: &dyn Fn() -> Result<ApiClient, CliError>,
    items: &[PathBuf],
    device: Option<&str>,
    screen: &mut impl Screen,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let there = || connect().is_ok_and(|client| client.get("/api/v1/health").is_ok());
    let wait = || {
        let begun = Instant::now();
        while !there() && begun.elapsed() < START {
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    if !there() && screen.start_daemon() {
        wait();
    }
    match connect().and_then(|client| run(&client, items, device, screen)) {
        Ok(Some((summary, body))) => {
            screen.tell(&summary, &body);
            writeln!(out, "{summary}: {body}")?;
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(e) => {
            let why = match &e {
                CliError::Unreachable(_) => tr!("Rust Connect is not running.").to_string(),
                e => e.why(),
            };
            screen.tell(tr!("That did not work"), &why);
            Err(e)
        }
    }
}

type Outcome = Option<(String, String)>;

fn run(
    client: &ApiClient,
    items: &[PathBuf],
    device: Option<&str>,
    screen: &mut impl Screen,
) -> Result<Outcome, CliError> {
    let place = match wanted(items) {
        Wanted::Page => String::new(),
        Wanted::Message(message) => {
            let Some(to) = choose(client, device, true, tr!("Write the message with"), screen)?
            else {
                return Ok(None);
            };
            format!("write={}/{message}", to.id)
        }
        Wanted::Files(device, folder) => return browse(client, &device, &folder, screen),
        Wanted::Send => {
            let what = named(items);
            let calls = items
                .iter()
                .all(|item| scheme(item).as_deref() == Some("tel"));
            let Some(to) = choose(client, device, calls, &tr!("Send {what} to", what), screen)?
            else {
                return Ok(None);
            };
            share::send(client, &to.id, items, false, false, &mut std::io::sink())?;
            return Ok(Some((tr!("Sent to {name}", name = to.name), what)));
        }
    };
    let body = client.post_json("/api/v1/page", &json!({ "place": place }))?;
    let page = envelope_data(&body)?;
    let address = page["url"].as_str();
    let address =
        address.ok_or_else(|| CliError::Api("daemon reply has no address".to_string()))?;
    screen.open(address)?;
    Ok(None)
}

fn browse(
    client: &ApiClient,
    device: &str,
    folder: &Path,
    screen: &mut impl Screen,
) -> Result<Outcome, CliError> {
    let mut answer = Vec::new();
    files::mount(client, device, None, false, true, &mut answer)?;
    let mounted = envelope_data(&String::from_utf8_lossy(&answer))?;
    let path = mounted["path"].as_str();
    let path = path.ok_or_else(|| CliError::Api("daemon reply has no path".to_string()))?;
    screen.open(&Path::new(path).join(folder).to_string_lossy())?;
    Ok(None)
}

/// The scheme of a link, in small letters. A path has none.
fn scheme(item: &Path) -> Option<String> {
    let text = item.to_str()?;
    let (scheme, _) = text.split_once(':')?;
    share::is_link(item).then(|| scheme.to_ascii_lowercase())
}

fn wanted(items: &[PathBuf]) -> Wanted {
    let [item] = items else {
        return if items.is_empty() {
            Wanted::Page
        } else {
            Wanted::Send
        };
    };
    let text = item.to_string_lossy();
    let rest = text.split_once(':').map_or("", |(_, rest)| rest);
    match scheme(item).as_deref() {
        Some("sms" | "smsto") => Wanted::Message(message(rest)),
        Some("kdeconnect") => {
            let rest = rest.trim_start_matches('/');
            let (device, folder) = rest.split_once('/').unwrap_or((rest, ""));
            if device.is_empty() {
                return Wanted::Page;
            }
            let folder = format!("file:///{folder}");
            let folder = crate::utils::file_url::path(folder.as_bytes()).unwrap_or_default();
            // Down only: the rest is not the device's.
            let down = folder.components().filter_map(|part| match part {
                Component::Normal(name) => Some(name),
                _ => None,
            });
            Wanted::Files(device.to_string(), down.collect())
        }
        _ => Wanted::Send,
    }
}

/// `+1555,+1556?body=Hi%20there` (RFC 5724), with everything encoded that
/// the page's address takes no other way.
fn message(rest: &str) -> String {
    let (numbers, fields) = rest.split_once('?').unwrap_or((rest, ""));
    let numbers = decoded(numbers.trim_start_matches('/'));
    let body = fields
        .split('&')
        .filter_map(|field| field.split_once('='))
        .find(|(name, _)| name.eq_ignore_ascii_case("body"))
        .map_or_else(String::new, |(_, body)| decoded(body));
    let (numbers, body) = (percent_encode(&numbers), percent_encode(&body));
    format!("{numbers}/{body}")
}

fn decoded(text: &str) -> String {
    let url = format!("file:///{text}");
    let path = crate::utils::file_url::path(url.as_bytes()).unwrap_or_default();
    let text = path.to_string_lossy();
    text.strip_prefix('/').unwrap_or(&text).to_string()
}

/// The items in words: the one there is, or how many.
fn named(items: &[PathBuf]) -> String {
    let [item] = items else {
        return tr!("{count} items", count = items.len());
    };
    let text = item.to_string_lossy();
    let name = match scheme(item).as_deref() {
        Some("tel") => decoded(text.split_once(':').map_or("", |(_, number)| number)),
        Some(_) => text.into_owned(),
        None => {
            let path = share::from_url(item);
            let name = path.file_name().unwrap_or(path.as_os_str());
            name.to_string_lossy().into_owned()
        }
    };
    output::one_line(&name)
}

/// The device meant: the one named, the only one there is, or the one
/// chosen on the screen.
fn choose(
    client: &ApiClient,
    device: Option<&str>,
    phones: bool,
    question: &str,
    screen: &mut impl Screen,
) -> Result<Option<Choice>, CliError> {
    let devices = list_in(&fetch_all_devices(client)?, "devices")?;
    let there = devices
        .iter()
        .filter(|d| is_paired(d) && d["state"] == "connected");
    let text = |d: &serde_json::Value, key: &str| d[key].as_str().unwrap_or_default().to_string();
    let mut there: Vec<Choice> = there
        .map(|d| Choice {
            id: text(d, "id"),
            name: output::one_line(&text(d, "name")),
            phone: matches!(d["device_type"].as_str(), Some("phone" | "tablet")),
        })
        .collect();
    if let Some(device) = device {
        let id = super::resolve_device_id(client, device)?;
        there.retain(|choice| choice.id == id);
        if there.is_empty() {
            return Err(CliError::Usage(tr!(
                "{name} is not connected",
                name = device
            )));
        }
    }
    if phones && there.iter().any(|choice| choice.phone) {
        there.retain(|choice| choice.phone);
    }
    let chosen = match there.len() {
        0 => return Err(CliError::Usage(tr!("no device is connected").to_string())),
        1 => Some(0),
        _ => {
            let names: Vec<String> = there.iter().map(|choice| choice.name.clone()).collect();
            screen.ask(question, &names)?
        }
    };
    Ok(chosen.and_then(|chosen| there.get(chosen).cloned()))
}

/// The user's own desktop.
pub struct Desktop {
    popups: DesktopPopups,
}

impl Default for Desktop {
    fn default() -> Self {
        let popups = DesktopPopups::default();
        popups.enable(Arc::default());
        Self { popups }
    }
}

impl Desktop {
    /// Popups are told of elsewhere: on the bus, with the rest of this
    /// program waiting.
    fn wait<T>(&self, popup: impl std::future::Future<Output = T>) -> T {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(popup))
    }
}

impl Screen for Desktop {
    fn ask(&mut self, what: &str, devices: &[String]) -> Result<Option<usize>, CliError> {
        // This program ends with the answer.
        let buttons = devices.iter().enumerate().map(|(nth, name)| {
            let (nth, name): (&str, &str) = (nth.to_string().leak(), name.clone().leak());
            (nth, name)
        });
        let popup = Popup {
            summary: what.to_string(),
            buttons: buttons.collect(),
            stays: Stays::UntilClosed,
            ..Popup::default()
        };
        let answer = self.wait(async {
            let mut shown = self.popups.post("", popup).await?;
            Some(shown.answer().await)
        });
        let answer = answer.ok_or_else(|| {
            let why =
                tr!("several devices are connected, and no popup can ask which: use --device");
            CliError::Usage(why.to_string())
        })?;
        Ok(answer.and_then(|nth| nth.parse().ok()))
    }

    fn tell(&mut self, summary: &str, body: &str) {
        if std::io::stdout().is_terminal() {
            return;
        }
        let popup = Popup {
            summary: summary.to_string(),
            body: body.to_string(),
            ..Popup::default()
        };
        self.wait(self.popups.post("", popup));
    }

    fn open(&mut self, address: &str) -> Result<(), CliError> {
        // Where there is no desktop it knows, this waits for the program it
        // starts, and ends as that does; only these are its own errors.
        const NOT_OPENED: std::ops::RangeInclusive<i32> = 2..=4;
        // Not ours to share: a browser may be at the other end.
        let mut opener = std::process::Command::new("xdg-open");
        let opener = opener.stdin(Stdio::null()).stdout(Stdio::null());
        let opened = opener.arg(address).status();
        match opened.map(|status| status.code()) {
            Ok(code) if !code.is_some_and(|code| NOT_OPENED.contains(&code)) => Ok(()),
            _ => {
                let why = tr!("no program was found to open it with");
                Err(CliError::Usage(why.to_string()))
            }
        }
    }

    fn start_daemon(&mut self) -> bool {
        let start = ["--user", "start", "rust-connect.service"];
        let mut systemctl = std::process::Command::new("systemctl");
        let systemctl = systemctl.stdin(Stdio::null()).stdout(Stdio::null());
        let started = systemctl.args(start).status();
        started.is_ok_and(|status| status.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn what(items: &[&str]) -> Wanted {
        let items: Vec<PathBuf> = items.iter().map(PathBuf::from).collect();
        wanted(&items)
    }

    #[test]
    fn links_of_ours_are_told_from_what_is_to_be_sent() {
        let message = |text: &str| Wanted::Message(text.to_string());
        let files = |device: &str, folder: &str| Wanted::Files(device.into(), folder.into());
        assert_eq!(what(&[]), Wanted::Page);
        assert_eq!(what(&["kdeconnect:/"]), Wanted::Page);
        assert_eq!(what(&["kdeconnect://"]), Wanted::Page);
        assert_eq!(what(&["kdeconnect://abc"]), files("abc", ""));
        assert_eq!(
            what(&["kdeconnect://abc/My%20card/../../etc"]),
            files("abc", "My card/etc")
        );
        assert_eq!(what(&["SMS:+1555"]), message("%2B1555/"));
        assert_eq!(
            what(&["sms://+1555,+1556?x=1&body=a%26b%20c+d"]),
            message("%2B1555%2C%2B1556/a%26b%20c%2Bd")
        );
        assert_eq!(what(&["tel:+1555"]), Wanted::Send);
        assert_eq!(what(&["/home/me/sms:1"]), Wanted::Send);
        assert_eq!(what(&["sms:+1555", "sms:+1556"]), Wanted::Send);
    }

    #[test]
    fn what_is_sent_is_named_shortly() {
        let name = |items: &[&str]| {
            let items: Vec<PathBuf> = items.iter().map(PathBuf::from).collect();
            named(&items)
        };
        assert_eq!(name(&["file:///tmp/a%20b.pdf"]), "a b.pdf");
        assert_eq!(name(&["/tmp/a\nb"]), "a\u{fffd}b");
        assert_eq!(name(&["tel:+1%20555"]), "+1 555");
        assert_eq!(name(&["https://example.org/"]), "https://example.org/");
        assert_eq!(name(&["a", "b"]), "2 items");
    }
}
