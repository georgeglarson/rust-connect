//! Files from the devices
//!
//! Single Responsibility: take the files a device announces, one at a time,
//! and say what came of them.
//!
//! One at a time because kdeconnect-kde announces the next file while the
//! current one is still on its way and only then starts listening for a
//! connection to it (compositeuploadjob.cpp:100-160). GSConnect announces
//! every file at once, each on a port of its own, where it waits.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use tokio::sync::{Notify, RwLock};
use tracing::{info, warn};

use super::transfers::{Direction, Ongoing, Transfer, TransferState, Transfers};
use super::{folder, opening, showing, BatchTotals, UrlOpener};
use crate::config::alerts::Occasion;
use crate::device::DeviceRegistry;
use crate::plugins::desktop_popup::{DesktopPopups, Popup, Stays};
use crate::plugins::{DeviceSettings, DeviceSettingsStore, PluginEventBroadcaster};
use crate::protocol::crypto::CertificateManager;
use crate::protocol::payload_transfer::{PayloadTransfer, PayloadTransferInfo};
use crate::protocol::types::PayloadSize;
use crate::protocol::ConnectionManager;
use crate::utils::errors::{Error, Result};
use crate::utils::unique_file::create_unique_destination;

/// How many files of one device wait for their turn.
const MAX_WAITING: usize = 10_000;
/// How many files one transfer opens, whatever the device asks.
const MAX_OPENED: usize = 10;
/// How long the next file of a batch may take to be announced.
const NEXT_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 10_000 });
/// How long files of a cancelled batch are still refused.
const REFUSED_FOR: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 2_000 });
/// Why a file was refused.
const TURNED_OFF: &str = "receiving files is turned off for this device";
/// How many received files are remembered.
const MAX_RECEIVED_FILES: usize = 100;

#[derive(Debug, Clone)]
pub struct ReceivedFile {
    pub device_id: String,
    pub filename: String,
    pub path: PathBuf,
    pub size: u64,
}

/// A file a device has for us.
pub(super) struct Offer {
    /// Without a folder.
    pub(super) filename: String,
    /// Where to get it, or `None` when there is nothing in it.
    pub(super) payload: Option<(PayloadTransferInfo, PayloadSize)>,
    pub(super) modified: Option<SystemTime>,
    /// The device asks for it to be opened.
    pub(super) open: bool,
    pub(super) totals: Option<BatchTotals>,
}

impl Offer {
    fn size(&self) -> Option<u64> {
        self.payload
            .as_ref()
            .map_or(Some(0), |(_, size)| size.known())
    }
}

/// The files that go together, as far as they are announced.
struct Batch {
    waiting: VecDeque<Offer>,
    /// How many came, those that are done included.
    seen: u32,
    /// Their sizes, unless one has none.
    seen_bytes: Option<u64>,
    /// Zero for what was not announced.
    announced_files: u32,
    announced_bytes: u64,
    more: Arc<Notify>,
    ongoing: Arc<Ongoing>,
}

impl Batch {
    fn expected(&self) -> u32 {
        self.seen.max(self.announced_files)
    }

    /// A packet may leave out either, which says nothing about it.
    fn announced(&mut self, totals: BatchTotals) {
        if totals.number_of_files > 0 {
            self.announced_files = totals.number_of_files;
        }
        if totals.total_payload_size > 0 {
            self.announced_bytes = totals.total_payload_size;
        }
    }

    fn tell(&self) {
        self.ongoing.update(|t| {
            t.files = self.expected();
            t.bytes = self.seen_bytes.map(|seen| seen.max(self.announced_bytes));
        });
    }
}

/// Everything a transfer needs, which runs on its own.
#[derive(Clone)]
pub(super) struct Receiver {
    pub(super) download_dir: PathBuf,
    pub(super) device_settings: Arc<DeviceSettingsStore>,
    pub(super) certs: Option<Arc<CertificateManager>>,
    pub(super) connections: Option<Arc<ConnectionManager>>,
    pub(super) devices: Option<Arc<DeviceRegistry>>,
    pub(super) popups: Arc<DesktopPopups>,
    pub(super) opener: Arc<dyn UrlOpener>,
    pub(super) transfers: Arc<Transfers>,
    received: Arc<RwLock<VecDeque<ReceivedFile>>>,
    /// By device, while it is sending.
    batches: Arc<Mutex<HashMap<String, Batch>>>,
}

impl Receiver {
    pub(super) fn new(events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            // Desktops without a setting for it have none.
            download_dir: dirs::download_dir()
                .or_else(|| Some(dirs::home_dir()?.join("Downloads")))
                .unwrap_or_else(|| PathBuf::from("/tmp/rust-connect-downloads")),
            device_settings: Arc::default(),
            certs: None,
            connections: None,
            devices: None,
            popups: Arc::default(),
            opener: Arc::new(opening::XdgOpenUrlOpener),
            transfers: Arc::new(Transfers::new(events)),
            received: Arc::default(),
            batches: Arc::default(),
        }
    }

    fn batches(&self) -> MutexGuard<'_, HashMap<String, Batch>> {
        self.batches.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) async fn received(&self) -> Vec<ReceivedFile> {
        self.received.read().await.iter().cloned().collect()
    }

    pub(super) async fn record(&self, file: ReceivedFile) {
        let mut received = self.received.write().await;
        if received.len() >= MAX_RECEIVED_FILES {
            received.pop_front();
        }
        received.push_back(file);
    }

    /// Where what `device_id` sends is kept: the folder set for it, or the
    /// download dir when there is none or it cannot be written to (a drive
    /// that is not plugged in), so that nothing is lost.
    pub(super) async fn folder_for(&self, device_id: &str) -> PathBuf {
        let Some(folder) = self.settings(device_id).receive_folder else {
            return self.download_dir.clone();
        };
        let device = match &self.devices {
            Some(devices) => devices.get(&device_id.to_string()).await.ok(),
            None => None,
        };
        let name = device.map_or_else(String::new, |device| device.name);
        match folder::usable(&folder, &name).await {
            Ok(folder) => folder,
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    folder = ?folder,
                    error = %e,
                    event = "share_folder_unusable",
                    "Cannot write to the folder set for this device; using the download folder"
                );
                self.download_dir.clone()
            }
        }
    }

    pub(super) fn settings(&self, device_id: &str) -> DeviceSettings {
        self.device_settings.get(device_id)
    }

    /// The batch on its way got larger.
    pub(super) fn expect(&self, device_id: &str, totals: BatchTotals) {
        if let Some(batch) = self.batches().get_mut(device_id) {
            batch.announced(totals);
            batch.tell();
        }
    }

    /// Get this file once the ones before it are here.
    pub(super) fn take(&self, device_id: &str, offer: Offer) {
        let mut batches = self.batches();
        let new = !batches.contains_key(device_id);
        let batch = batches
            .entry(device_id.to_string())
            .or_insert_with(|| Batch {
                waiting: VecDeque::new(),
                seen: 0,
                seen_bytes: Some(0),
                announced_files: 0,
                announced_bytes: 0,
                more: Arc::default(),
                ongoing: Arc::new(self.transfers.start(Transfer {
                    filename: offer.filename.clone(),
                    bytes: offer.size(),
                    ..Transfer::new(device_id, Direction::Receiving)
                })),
            });
        if batch.waiting.len() >= MAX_WAITING {
            warn!(
                device_id = %device_id,
                event = "share_too_many_files",
                "Too many files are waiting; leaving out this one"
            );
            return;
        }
        batch.seen += 1;
        batch.seen_bytes = batch
            .seen_bytes
            .zip(offer.size())
            .map(|(sum, size)| sum.saturating_add(size));
        if let Some(totals) = offer.totals {
            batch.announced(totals);
        }
        batch.waiting.push_back(offer);
        batch.tell();
        batch.more.notify_one();
        if new {
            let (this, device_id) = (self.clone(), device_id.to_string());
            let (more, ongoing) = (batch.more.clone(), batch.ongoing.clone());
            tokio::spawn(async move { this.receive_batch(&device_id, &more, &ongoing).await });
        }
    }

    /// The next file, or `None` when there is no other: nothing more was
    /// promised, or it does not come.
    async fn next(&self, device_id: &str, more: &Notify, within: Duration) -> Option<Offer> {
        let late = tokio::time::sleep(within);
        tokio::pin!(late);
        let mut is_late = false;
        loop {
            {
                // Under one lock, so that a file announced now is either
                // found here or starts a batch of its own.
                let mut batches = self.batches();
                let batch = batches.get_mut(device_id)?;
                if let Some(offer) = batch.waiting.pop_front() {
                    return Some(offer);
                }
                if is_late || batch.seen >= batch.expected() {
                    batches.remove(device_id);
                    return None;
                }
            }
            tokio::select! {
                () = more.notified() => {}
                () = &mut late => is_late = true,
            }
        }
    }

    async fn receive_batch(&self, device_id: &str, more: &Notify, ongoing: &Arc<Ongoing>) {
        showing::follow(&self.popups, ongoing);
        let mut files = Vec::new();
        let mut opened = 0;
        let cancelled = loop {
            let offer = tokio::select! {
                biased;
                () = ongoing.cancel.cancelled() => break true,
                offer = self.next(device_id, more, NEXT_WITHIN) => offer,
            };
            let Some(offer) = offer else { break false };
            if !self.settings(device_id).receive_files {
                ongoing.file_failed(TURNED_OFF.to_string());
                self.refuse(device_id, offer).await;
                break true;
            }
            ongoing.update(|t| t.filename.clone_from(&offer.filename));
            match self.receive(device_id, &offer, ongoing).await {
                Ok(path) => {
                    ongoing.file_done();
                    if offer.open && opened < MAX_OPENED && opening::is_only_shown(&path) {
                        opened += 1;
                        self.opener.open(&path.to_string_lossy()).await;
                    }
                    files.push(path);
                }
                Err(_) if ongoing.cancel.is_cancelled() => break true,
                Err(e) => {
                    warn!(
                        device_id = %device_id,
                        filename = ?offer.filename,
                        error = %e,
                        event = "file_receive_failed",
                        "Failed to receive file"
                    );
                    ongoing.file_failed(e.to_string());
                }
            }
        };
        ongoing.finish();
        super::recent::remember(&files);
        if cancelled {
            self.refuse_rest(device_id, more).await;
        }
        self.say(device_id, ongoing.now(), files);
    }

    /// Tell the device that its other files are not wanted either.
    async fn refuse_rest(&self, device_id: &str, more: &Notify) {
        while let Some(offer) = self.next(device_id, more, REFUSED_FOR).await {
            self.refuse(device_id, offer).await;
        }
    }

    async fn refuse(&self, device_id: &str, offer: Offer) {
        if let (Some((info, _)), Ok(transfer)) = (offer.payload, self.transfer(device_id).await) {
            // It may be gone already, which is as good.
            let _ = transfer.refuse(&transfer.with_address(info)).await;
        }
    }

    /// A popup whose buttons open what they stand for. A button for nothing
    /// is left out.
    pub(super) fn say_with_buttons<const N: usize>(
        &self,
        device_id: &str,
        summary: impl FnOnce(&str) -> String + Send + 'static,
        body: &str,
        buttons: [(Option<String>, &'static str); N],
    ) {
        let (popups, opener) = (self.popups.clone(), self.opener.clone());
        let (device_id, body) = (device_id.to_string(), body.to_string());
        tokio::spawn(async move {
            let Some(name) = popups.device_name(&device_id).await else {
                return;
            };
            let popup = Popup {
                summary: summary(&name),
                body,
                buttons: buttons
                    .iter()
                    .filter(|(what, _)| what.is_some())
                    .map(|(_, label)| (*label, *label))
                    .collect(),
                stays: Stays::AsUsual,
                about: Some(Occasion::Text),
                ..Popup::default()
            };
            let Some(mut shown) = popups.post(&device_id, popup).await else {
                return;
            };
            let pressed = shown.answer().await;
            let what = buttons
                .into_iter()
                .find(|(_, label)| pressed.as_deref() == Some(label));
            if let Some((Some(what), _)) = what {
                opener.open(&what).await;
            }
        });
    }

    /// A popup with what came of it, and buttons to look at it.
    fn say(&self, device_id: &str, transfer: Transfer, files: Vec<PathBuf>) {
        let (popups, opener) = (self.popups.clone(), self.opener.clone());
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            let Some(name) = popups.device_name(&device_id).await else {
                return;
            };
            let Some(mut popup) = showing::ending(&transfer, &name) else {
                return;
            };
            popup.buttons = opening::buttons(&files);
            if popup.body.is_empty() && transfer.state == TransferState::Done {
                let folder = files.last().and_then(|file| file.parent());
                popup.body = folder.map_or_else(String::new, |f| format!("in {}", f.display()));
            }
            let Some(mut shown) = popups.post(&device_id, popup).await else {
                return;
            };
            if let Some(button) = shown.answer().await {
                opening::pressed(opener.as_ref(), &button, &files).await;
            }
        });
    }

    /// What carries a file of this device. The link's address is read now,
    /// so a device that reconnected from a new one is held to that.
    async fn transfer(&self, device_id: &str) -> Result<PayloadTransfer> {
        let certs = self.certs.clone().ok_or_else(|| {
            Error::Internal("no certificates, and files never come unencrypted".to_string())
        })?;
        let link_peer = match &self.connections {
            Some(connections) => connections.get_peer_addr(&device_id.to_string()).await,
            None => None,
        };
        Ok(PayloadTransfer::new(certs, device_id.to_string()).with_link_peer(link_peer))
    }

    async fn receive(
        &self,
        device_id: &str,
        offer: &Offer,
        ongoing: &Arc<Ongoing>,
    ) -> Result<PathBuf> {
        let folder = self.folder_for(device_id).await;
        tokio::fs::create_dir_all(&folder).await?;
        let desired = folder.join(&offer.filename);
        let (size, path) = match &offer.payload {
            None => (0, create_unique_destination(&desired).await?.1),
            Some((info, size)) => {
                let transfer = self.transfer(device_id).await?.with_watch(ongoing.watch());
                let info = transfer.with_address(info.clone());
                transfer.receive_file_unique(&info, *size, &desired).await?
            }
        };
        if let Some(modified) = offer.modified {
            set_modified(&path, modified).await;
        }
        let filename = path.file_name().unwrap_or_default().to_string_lossy();
        info!(
            device_id = %device_id,
            filename = ?filename,
            bytes = size,
            path = ?path,
            event = "file_received",
            "File received successfully"
        );
        self.record(ReceivedFile {
            device_id: device_id.to_string(),
            filename: filename.into_owned(),
            path: path.clone(),
            size,
        })
        .await;
        Ok(path)
    }
}

async fn set_modified(path: &Path, modified: SystemTime) {
    let file = tokio::fs::OpenOptions::new().write(true).open(path).await;
    let set = match file {
        Ok(file) => file.into_std().await.set_modified(modified),
        Err(e) => Err(e),
    };
    if let Err(e) = set {
        warn!(path = ?path, error = %e, event = "share_date_not_set", "Could not set a file's date");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::SharePlugin;
    use super::*;
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::plugins::desktop_popup::registry_with;
    use crate::plugins::{OpenLinks, Plugin};
    use crate::protocol::types::Packet;
    use serde_json::{json, Value};
    use tokio::io::AsyncWriteExt;
    use tokio::task::JoinHandle;

    const OUR_ID: &str = "share-client-aaaaaaaaaaaaaaaaaaa";
    const PHONE: &str = "share-peer-aaaaaaaaaaaaaaaaaaaaa";

    #[derive(Default)]
    struct Opened(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl UrlOpener for Opened {
        async fn open(&self, url: &str) -> bool {
            self.0.lock().unwrap().push(url.to_string());
            true
        }
    }

    /// A linked phone that shares files with the plugin.
    struct Phone {
        plugin: SharePlugin,
        certs: Arc<CertificateManager>,
        desktop: Desktop,
        opened: Arc<Opened>,
        link: JoinHandle<()>,
        dir: tempfile::TempDir,
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            self.link.abort();
        }
    }

    impl Phone {
        async fn new() -> Self {
            let (cm, link, dir) = crate::utils::test_support::live_link(OUR_ID, PHONE).await;
            crate::utils::test_support::pin_link(&cm, PHONE).await;
            // Both ends share their certificates.
            let certs = cm.cert_manager.clone();
            let cert = cm.get_peer_certificate(&PHONE.to_string()).await.unwrap();
            certs.store_peer_certificate(OUR_ID, &cert).unwrap();
            let desktop = Desktop::start().await;
            let popups = Arc::new(DesktopPopups::default());
            desktop
                .show(&popups, registry_with(PHONE, "Phone").await)
                .await;
            let opened = Arc::new(Opened::default());
            let plugin = SharePlugin::new()
                .with_download_dir(dir.path().join("got"))
                .with_cert_manager(certs.clone())
                .with_connection_manager(cm)
                .with_popups(popups)
                .with_url_opener(opened.clone());
            Self {
                plugin,
                certs,
                desktop,
                opened,
                link,
                dir,
            }
        }

        async fn say(&self, kind: &str, body: Value, payload: Option<(u64, Value)>) {
            let mut packet = Packet::new(kind.to_string(), body);
            if let Some((size, info)) = payload {
                packet = packet
                    .with_payload_size(size)
                    .with_payload_transfer_info(info);
            }
            self.plugin.handle_packet(PHONE, packet).await.unwrap();
        }

        /// Announce a file and serve it from `content`.
        async fn share(
            &self,
            body: Value,
            size: u64,
            content: impl tokio::io::AsyncRead + Send + Unpin + 'static,
        ) -> JoinHandle<Result<()>> {
            let (info, sent) = PayloadTransfer::new(self.certs.clone(), OUR_ID.to_string())
                .send_from(content, size, "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
            let info = json!({"port": info.port});
            self.say("kdeconnect.share.request", body, Some((size, info)))
                .await;
            sent
        }

        async fn over(&self, transfer: usize) -> Transfer {
            until(|| {
                let all = self.plugin.transfers().all();
                all.get(transfer)
                    .is_some_and(|t| t.state != TransferState::Running)
            })
            .await;
            self.plugin.transfers().all()[transfer].clone()
        }

        fn got(&self, name: &str) -> Option<Vec<u8>> {
            std::fs::read(self.dir.path().join("got").join(name)).ok()
        }
    }

    /// As kdeconnect-kde does: the second file is announced while the first
    /// is on its way.
    #[tokio::test]
    async fn the_next_file_waits_for_its_turn() {
        let phone = Phone::new().await;
        let (mut first, reader) = tokio::io::duplex(64);
        let body = |name| {
            json!({"filename": name, "numberOfFiles": 2, "totalPayloadSize": 8,
                   "lastModified": 1_000_000_000_000u64})
        };
        phone.share(body("a.txt"), 5, reader).await;
        first.write_all(b"fir").await.unwrap();
        until(|| phone.plugin.transfers().all()[0].bytes_done == 3).await;
        phone.share(body("a.txt"), 3, &b"2nd"[..]).await;
        let now = phone.plugin.transfers().all();
        assert_eq!(now.len(), 1, "they go together");
        assert_eq!((now[0].files, now[0].bytes), (2, Some(8)));
        assert_eq!(now[0].files_done, 0);

        first.write_all(b"st").await.unwrap();
        let done = phone.over(0).await;
        assert_eq!((done.state, done.files_done), (TransferState::Done, 2));
        assert_eq!(done.bytes_done, 8);
        assert_eq!(phone.got("a.txt").unwrap(), b"first");
        assert_eq!(phone.got("a (1).txt").unwrap(), b"2nd");
        let file = std::fs::metadata(phone.dir.path().join("got/a.txt")).unwrap();
        let modified = file.modified().unwrap();
        let since = modified.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(since.as_secs(), 1_000_000_000);

        let popup = phone.desktop.popup(1).await;
        assert_eq!(popup.summary, "Received 2 files from Phone");
        assert!(popup.body.ends_with("/got"), "{}", popup.body);
        assert_eq!(popup.buttons, ["show", "Show in folder"]);
        phone.desktop.press(1, "show").await;
        until(|| phone.opened.0.lock().unwrap().len() == 1).await;
        assert!(phone.opened.0.lock().unwrap()[0].ends_with("/got"));
    }

    #[tokio::test]
    async fn an_empty_file_comes_as_its_name() {
        let phone = Phone::new().await;
        let body = json!({"filename": "empty.txt"});
        phone.say("kdeconnect.share.request", body, None).await;
        assert_eq!(phone.over(0).await.state, TransferState::Done);
        assert_eq!(phone.got("empty.txt").unwrap(), b"");
        assert_eq!(phone.plugin.received_files().await[0].size, 0);
        let popup = phone.desktop.popup(1).await;
        assert_eq!(popup.summary, "Received empty.txt from Phone");
    }

    #[tokio::test]
    async fn one_that_fails_does_not_hold_up_the_next() {
        let phone = Phone::new().await;
        // Held, so that nobody else listens there.
        let dead = tokio::net::TcpSocket::new_v4().unwrap();
        dead.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = dead.local_addr().unwrap().port();
        let nowhere = Some((9, json!({"port": port})));
        let body = json!({"filename": "lost", "numberOfFiles": 2});
        phone.say("kdeconnect.share.request", body, nowhere).await;
        phone.share(json!({"filename": "b"}), 1, &b"b"[..]).await;
        let over = phone.over(0).await;
        assert_eq!(over.state, TransferState::Failed);
        assert_eq!((over.files_done, over.files_failed), (1, 1));
        assert!(phone.got("lost").is_none());
        assert_eq!(phone.got("b").unwrap(), b"b");
        let popup = phone.desktop.popup(1).await;
        assert_eq!(popup.summary, "Received 1 of 2 files from Phone");
        assert!(popup.body.contains("connect"), "{}", popup.body);
    }

    /// More are promised, after the fact too, and never come.
    #[tokio::test]
    async fn promised_files_are_not_waited_for_forever() {
        let phone = Phone::new().await;
        let (mut first, reader) = tokio::io::duplex(64);
        phone.share(json!({"filename": "a"}), 1, reader).await;
        let more = json!({"numberOfFiles": 3});
        phone
            .say("kdeconnect.share.request.update", more, None)
            .await;
        // What an update leaves out stays as it was.
        let more = json!({"totalPayloadSize": 30});
        phone
            .say("kdeconnect.share.request.update", more.clone(), None)
            .await;
        let now = &phone.plugin.transfers().all()[0];
        assert_eq!((now.files, now.bytes), (3, Some(30)));
        first.write_all(b"a").await.unwrap();
        let over = phone.over(0).await;
        assert_eq!(over.state, TransferState::Failed);
        assert_eq!((over.files_done, over.files_failed), (1, 2));

        // With nothing on its way there is nothing to count.
        phone
            .say("kdeconnect.share.request.update", more, None)
            .await;
        phone.share(json!({"filename": "b"}), 1, &b"b"[..]).await;
        assert_eq!(phone.over(1).await.files, 1);
    }

    #[tokio::test]
    async fn cancelling_ends_the_whole_batch() {
        let phone = Phone::new().await;
        let (mut first, reader) = tokio::io::duplex(64);
        let body = |name| json!({"filename": name, "numberOfFiles": 2});
        phone.share(body("a"), 5, reader).await;
        first.write_all(b"fir").await.unwrap();
        until(|| phone.plugin.transfers().all()[0].bytes_done == 3).await;
        let second = phone.share(body("b"), 1, &b"b"[..]).await;
        let id = phone.plugin.transfers().all()[0].id;
        assert!(phone.plugin.transfers().cancel(id));
        assert_eq!(phone.over(0).await.state, TransferState::Cancelled);
        // The second is told no at once, not left to wait.
        let told = tokio::time::timeout(Duration::from_secs(5), second).await;
        assert!(told.unwrap().unwrap().is_err());
        assert!(phone.got("a").is_none() && phone.got("b").is_none());

        tokio::time::sleep(REFUSED_FOR * 2).await;
        phone.share(json!({"filename": "c"}), 1, &b"c"[..]).await;
        assert_eq!(phone.over(1).await.state, TransferState::Done);
        let popup = phone.desktop.popup(1).await;
        assert_eq!(
            popup.summary, "Received c from Phone",
            "none for the cancelled"
        );
    }

    #[tokio::test]
    async fn a_file_is_opened_when_asked_unless_it_could_run() {
        let phone = Phone::new().await;
        for (name, open) in [("a.pdf", true), ("b.sh", true), ("c.pdf", false)] {
            let body = json!({"filename": name, "open": open, "numberOfFiles": 3});
            phone.share(body, 1, &b"x"[..]).await;
        }
        assert_eq!(phone.over(0).await.files_done, 3);
        let opened = phone.opened.0.lock().unwrap().clone();
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert!(opened[0].ends_with("/got/a.pdf"));
    }

    #[tokio::test]
    async fn a_batch_does_not_fill_the_screen() {
        let phone = Phone::new().await;
        for i in 0..=MAX_OPENED {
            let files = MAX_OPENED + 1;
            let body =
                json!({"filename": format!("{i}.pdf"), "open": true, "numberOfFiles": files});
            phone.share(body, 1, &b"x"[..]).await;
        }
        assert_eq!(phone.over(0).await.files_done as usize, MAX_OPENED + 1);
        assert_eq!(phone.opened.0.lock().unwrap().len(), MAX_OPENED);
    }

    impl Phone {
        async fn set(&self, change: impl FnOnce(&mut DeviceSettings)) {
            let settings = &self.plugin.receiver.device_settings;
            settings.change(PHONE, change).await.unwrap();
        }

        fn opened(&self) -> Vec<String> {
            self.opened.0.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn files_are_refused_when_they_are_not_wanted() {
        let phone = Phone::new().await;
        phone.set(|s| s.receive_files = false).await;
        let mut sending = Vec::new();
        for name in ["a", "b"] {
            let body = json!({"filename": name, "numberOfFiles": 2});
            sending.push(phone.share(body, 1, &b"x"[..]).await);
        }
        for told in sending {
            let told = tokio::time::timeout(Duration::from_secs(5), told).await;
            assert!(told.unwrap().unwrap().is_err());
        }
        assert_eq!(phone.over(0).await.state, TransferState::Failed);
        assert!(phone.got("a").is_none() && phone.got("b").is_none());
        let popup = phone.desktop.popup(1).await;
        assert_eq!(popup.summary, "Received 0 of 2 files from Phone");
        assert_eq!(popup.body, TURNED_OFF);

        tokio::time::sleep(REFUSED_FOR * 2).await;
        phone.set(|s| s.receive_files = true).await;
        phone.share(json!({"filename": "c"}), 1, &b"c"[..]).await;
        assert_eq!(phone.over(1).await.state, TransferState::Done);
    }

    #[tokio::test]
    async fn a_folder_may_have_the_devices_name() {
        let mut phone = Phone::new().await;
        phone.plugin =
            std::mem::take(&mut phone.plugin).with_devices(registry_with(PHONE, "My phone").await);
        let folder = phone.dir.path().join("%1").to_str().unwrap().to_string();
        phone.set(|s| s.receive_folder = Some(folder)).await;
        phone.share(json!({"filename": "a"}), 1, &b"a"[..]).await;
        assert_eq!(phone.over(0).await.state, TransferState::Done);
        let path = phone.dir.path().join("My phone/a");
        assert_eq!(std::fs::read(path).unwrap(), b"a");
    }

    #[tokio::test]
    async fn a_shared_text_can_be_edited_and_its_link_opened() {
        let phone = Phone::new().await;
        let share = |text| phone.say("kdeconnect.share.request", json!({"text": text}), None);
        share("KDE\nhttps://kde.org/").await;
        let popup = phone.desktop.popup(1).await;
        assert_eq!(popup.summary, "Text from Phone");
        let (edit, link) = ("Open in text editor", "Open link");
        assert_eq!(popup.buttons, [edit, edit, link, link]);
        phone.desktop.press(1, link).await;
        until(|| phone.opened() == ["https://kde.org/"]).await;

        share("only words").await;
        assert_eq!(phone.desktop.popup(2).await.buttons, [edit, edit]);
        phone.desktop.press(2, edit).await;
        until(|| phone.opened().len() == 2).await;
        let file = phone.opened()[1].clone();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "only words");
    }

    #[tokio::test]
    async fn links_open_by_themselves_as_set() {
        use crate::plugins::OpenLinks::{Links, Never, Text};
        let link = "https://kde.org/";
        for (open, for_text, for_link) in [
            (Never, false, false),
            (Links, false, true),
            (Text, true, true),
        ] {
            let phone = Phone::new().await;
            phone.set(|s| s.open_links = open).await;
            let share = |body| phone.say("kdeconnect.share.request", body, None);
            share(json!({"text": format!("KDE {link}")})).await;
            assert!(phone.opened().is_empty(), "not a link of its own");
            share(json!({"text": format!("KDE\n{link}")})).await;
            assert_eq!(phone.opened().len(), usize::from(for_text), "{open:?}");
            share(json!({"url": link})).await;
            let opened = usize::from(for_text) + usize::from(for_link);
            assert_eq!(phone.opened().len(), opened, "{open:?}");
        }
    }

    /// Nothing the device shares goes by unseen.
    #[tokio::test]
    async fn a_link_that_is_not_opened_is_shown() {
        let phone = Phone::new().await;
        phone.set(|s| s.open_links = OpenLinks::Never).await;
        for (id, link, buttons) in [
            (1, "https://kde.org/", vec!["Open link", "Open link"]),
            (2, "file:///etc/passwd", vec![]),
        ] {
            let body = json!({ "url": link });
            phone.say("kdeconnect.share.request", body, None).await;
            let popup = phone.desktop.popup(id).await;
            assert_eq!(popup.summary, "Link from Phone");
            assert_eq!(
                (popup.body.as_str(), popup.buttons),
                (link, buttons.iter().map(ToString::to_string).collect())
            );
        }
        phone.desktop.press(1, "Open link").await;
        until(|| phone.opened() == ["https://kde.org/"]).await;
    }
}
