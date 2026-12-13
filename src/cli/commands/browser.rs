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
use super::{envelope_data, fetch_all_devices, is_paired, list_in};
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
    // The list does not say what they take.
    // One that is gone since is left out.
    let listed = there.filter_map(|device| {
        let path = format!("/api/v1/devices/{}", percent_encode(device["id"].as_str()?));
        let device = client.get(&path).and_then(|device| envelope_data(&device));
        let device = device.ok()?;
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
    // An address as a browser has it, also of a file that is open there. No
    // path.
    let scheme = item.split_once(':').map(|(scheme, _)| scheme);
    if scheme.is_none_or(|scheme| scheme.contains('/')) {
        return;
    }
    let items = [PathBuf::from(item)];
    let _ = open(connect, &items, Some(device), screen, &mut std::io::sink());
}

/// Say each time something happens at the daemon.
fn watch(connect: &dyn Fn() -> Result<ApiClient, CliError>, says: &Sender<News>) {
    struct Happens<'a>(&'a Sender<News>, Vec<u8>);
    impl Write for Happens<'_> {
        fn write(&mut self, what: &[u8]) -> std::io::Result<usize> {
            for part in what.split_inclusive(|byte| *byte == b'\n') {
                self.1.extend(part);
                if part.ends_with(b"\n") && is_of_devices(&std::mem::take(&mut self.1)) {
                    let said = self.0.send(News::Changed);
                    said.map_err(|_| std::io::ErrorKind::BrokenPipe)?;
                }
            }
            Ok(what.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    loop {
        // Over once the daemon is gone, or before it is there.
        let mut happens = Happens(says, Vec::new());
        let _ = connect().and_then(|client| client.get_file("/api/v1/events", &mut happens));
        if says.send(News::Changed).is_err() {
            return;
        }
        std::thread::sleep(AGAIN);
    }
}

/// Whether this line of the daemon's events is of the devices there are: that
/// something became of one, or how all are, which comes first and again when
/// events were missed.
fn is_of_devices(line: &[u8]) -> bool {
    let line = String::from_utf8_lossy(line);
    let Some(data) = line.strip_prefix("data:") else {
        return line.starts_with("event: snapshot") || line.starts_with("event: lagged");
    };
    let data = serde_json::from_str::<Value>(data).unwrap_or_default();
    let kind = data["kind"].as_str();
    kind.is_some_and(|kind| kind.starts_with("device."))
}

fn read(mut from: impl Read, says: &Sender<News>) {
    let mut next = || -> Option<Value> {
        let mut length = [0; 4];
        from.read_exact(&mut length).ok()?;
        let length = Some(u32::from_ne_bytes(length)).filter(|l| *l <= MAX_MESSAGE)?;
        let mut message = vec![0; length.try_into().ok()?];
        from.read_exact(&mut message).ok()?;
        // One that cannot be read is none of those known.
        Some(serde_json::from_slice(&message).unwrap_or_default())
    };
    while let Some(message) = next() {
        if message.is_null() {
            continue;
        }
        if says.send(News::Asked(message)).is_err() {
            return;
        }
    }
    let _ = says.send(News::Closed);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, PEER_ID};
    use crate::device::{Device, DeviceType};

    #[test]
    fn only_what_is_of_devices_has_them_asked_for() {
        let lines = [
            (": keepalive", false),
            ("id: 4", false),
            (
                r#"data: {"kind":"plugin.transfer_update","name":"device."}"#,
                false,
            ),
            (r#"data: {"kind":"device.connected","device_id":"a"}"#, true),
            ("event: snapshot", true),
            ("event: lagged", true),
            ("", false),
        ];
        for (line, expected) in lines {
            assert_eq!(
                is_of_devices(format!("{line}\n").as_bytes()),
                expected,
                "{line}"
            );
        }
    }

    #[test]
    fn what_cannot_be_read_does_not_end_it() {
        let mut from = Vec::new();
        for message in [&b"{"[..], b"{\"type\":\"devices\"}"] {
            from.extend(u32::try_from(message.len()).unwrap().to_ne_bytes());
            from.extend(message);
        }
        let (says, news) = std::sync::mpsc::channel();
        read(&from[..], &says);
        let heard: Vec<News> = news.try_iter().collect();
        assert!(
            matches!(&heard[..], [News::Asked(asked), News::Closed] if asked["type"] == "devices")
        );
    }

    /// The daemon itself, and not what a test believes it answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_daemons_devices_are_those_the_extension_lists() {
        let (state, _temp) = test_state();
        let _peer = connect_paired_peer(&state).await;
        let mut device = Device::new(PEER_ID.into(), "Peer".into(), DeviceType::Phone, 8);
        device.incoming_capabilities = vec!["kdeconnect.share.request".to_string()];
        state.registry.add_announced(device).await.unwrap();
        let key = state.settings.api_keys[0].clone();
        let client = move |url: String| {
            ApiClient::new(crate::cli::client::ClientConfig {
                base_url: url,
                api_key: key,
            })
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = client(format!("http://{}", listener.local_addr().unwrap()));
        let router = crate::api::router::build_router(state);
        tokio::spawn(async move { axum::serve(listener, router).await });
        let listed = tokio::task::spawn_blocking(move || devices(&client).unwrap());
        let expected = json!({ "id": PEER_ID, "name": "Peer", "type": "phone",
            "share": true, "telephony": false });
        assert_eq!(listed.await.unwrap(), [expected]);
    }
}
