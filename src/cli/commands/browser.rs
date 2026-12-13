//! The program behind the GSConnect extension of a browser
//!
//! Single Responsibility: speak the extension's language on standard input
//! and output. The browser starts this and ends it. `services::browsers` is
//! what tells browsers of it.
//!
//! Messages are JSON after their length in four bytes. The extension asks
//! for `devices` and has things sent (`share`); it is told whether the
//! daemon is there (`connected`) and which devices are (GSConnect,
//! service/nativeMessagingHost.js).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::{json, Value};

use super::open::{open, Screen};
use super::{fetch_all_devices, is_paired, list_in};
use crate::cli::client::{percent_encode, ApiClient};
use crate::cli::CliError;

/// The daemon is looked for again after this long.
const AGAIN: Duration = Duration::from_secs(5);
/// A link may be a whole picture.
const MAX_MESSAGE: u32 = 64 * 1024 * 1024;

enum News {
    Asked(Value),
    /// Something happened at the daemon, or it came or went.
    Changed,
    Closed,
}

/// Until the browser closes `from`. `connect` finds the daemon.
pub fn host(
    connect: impl Fn() -> Result<ApiClient, CliError> + Clone + Send + 'static,
    from: impl Read + Send + 'static,
    to: &mut impl Write,
    screen: &mut impl Screen,
) -> Result<(), CliError> {
    let (says, news) = std::sync::mpsc::channel();
    let (asked, watched) = (says.clone(), connect.clone());
    std::thread::spawn(move || read(from, &asked));
    // Neither outlasts this program, which ends with the browser.
    std::thread::spawn(move || watch(&watched, &says));
    let mut told = None;
    while let Ok(one) = news.recv() {
        // Many things happen at once at times.
        let more: Vec<News> = std::iter::once(one).chain(news.try_iter()).collect();
        let mut asked = false;
        for one in &more {
            match one {
                News::Closed => return Ok(()),
                News::Changed => {}
                News::Asked(message) if message["type"] == "share" => {
                    share(&connect, &message["data"], screen);
                }
                News::Asked(message) => asked |= message["type"] == "devices",
            }
        }
        let now = connect().and_then(|client| devices(&client)).ok();
        // The extension asks for the devices each time it hears this.
        if told.as_ref().map(Option::is_some) != Some(now.is_some()) {
            write(to, &json!({ "type": "connected", "data": now.is_some() }))?;
        }
        if let Some(devices) = &now {
            if asked || told.as_ref() != Some(&now) {
                write(to, &json!({ "type": "devices", "data": devices }))?;
            }
        }
        told = Some(now);
    }
    Ok(())
}

/// The devices something can be sent to, as the extension lists them.
fn devices(client: &ApiClient) -> Result<Vec<Value>, CliError> {
    let devices = list_in(&fetch_all_devices(client)?, "devices")?;
    let there = devices
        .iter()
        .filter(|d| is_paired(d) && d["state"] == "connected");
    let listed = there.filter_map(|device| {
        let takes = |what: &str| {
            let takes = device["incoming_capabilities"].as_array();
            takes.is_some_and(|takes| takes.iter().any(|one| one == what))
        };
        let share = takes("kdeconnect.share.request");
        let telephony = takes("kdeconnect.sms.request");
        (share || telephony).then(|| {
            json!({
                "id": device["id"],
                "name": device["name"],
                "type": device["device_type"],
                "share": share,
                "telephony": telephony,
            })
        })
    });
    Ok(listed.collect())
}

fn write(to: &mut impl Write, message: &Value) -> Result<(), CliError> {
    let message = message.to_string();
    let length = u32::try_from(message.len()).unwrap_or(u32::MAX);
    to.write_all(&length.to_ne_bytes())?;
    to.write_all(message.as_bytes())?;
    Ok(to.flush()?)
}

/// What becomes of it is said in a popup.
fn share(
    connect: &dyn Fn() -> Result<ApiClient, CliError>,
    wanted: &Value,
    screen: &mut impl Screen,
) {
    let (Some(device), Some(url)) = (wanted["device"].as_str(), wanted["url"].as_str()) else {
        return;
    };
    let item = match wanted["action"].as_str() {
        Some("telephony") => format!("sms:?body={}", percent_encode(url)),
        _ => url.to_string(),
    };
    // A web page may be where this is from: no path.
    let scheme = item.split_once(':').map(|(scheme, _)| scheme);
    if scheme.is_none_or(|scheme| scheme.contains('/')) {
        return;
    }
    let items = [PathBuf::from(item)];
    let _ = open(connect, &items, Some(device), screen, &mut std::io::sink());
}

/// Say each time something happens at the daemon.
fn watch(connect: &dyn Fn() -> Result<ApiClient, CliError>, says: &Sender<News>) {
    struct Happens<'a>(&'a Sender<News>);
    impl Write for Happens<'_> {
        fn write(&mut self, what: &[u8]) -> std::io::Result<usize> {
            let said = self.0.send(News::Changed);
            said.map_err(|_| std::io::ErrorKind::BrokenPipe)?;
            Ok(what.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    loop {
        // Over once the daemon is gone, or before it is there.
        let _ = connect().and_then(|client| client.get_file("/api/v1/events", &mut Happens(says)));
        if says.send(News::Changed).is_err() {
            return;
        }
        std::thread::sleep(AGAIN);
    }
}

fn read(mut from: impl Read, says: &Sender<News>) {
    let mut next = || -> Option<Value> {
        let mut length = [0; 4];
        from.read_exact(&mut length).ok()?;
        let length = Some(u32::from_ne_bytes(length)).filter(|l| *l <= MAX_MESSAGE)?;
        let mut message = vec![0; length.try_into().ok()?];
        from.read_exact(&mut message).ok()?;
        serde_json::from_slice(&message).ok()
    };
    while let Some(message) = next() {
        if says.send(News::Asked(message)).is_err() {
            return;
        }
    }
    let _ = says.send(News::Closed);
}
