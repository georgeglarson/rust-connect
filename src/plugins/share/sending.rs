//! Files to the devices
//!
//! Single Responsibility: announce files to a device and serve them, one at
//! a time, and say what came of them.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio::io::AsyncRead;
use tokio::sync::OwnedMutexGuard;

use super::showing;
use super::transfers::{Direction, Ongoing, Transfer, TransferState, Transfers};
use crate::plugins::desktop_popup::DesktopPopups;
use crate::protocol::payload_transfer::cancelled;
use crate::protocol::types::Packet;
use crate::protocol::ConnectionManager;
use crate::utils::errors::Result;

/// How long the next file of a batch may take to be handed over.
const NEXT_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 60_000 });

/// A file for a device.
#[derive(Debug, Clone, Default)]
pub struct FileToSend {
    /// Without a folder.
    pub filename: String,
    pub size: u64,
    /// Milliseconds since 1970, as the device gets it.
    pub modified: Option<u64>,
    pub created: Option<u64>,
    /// Ask the device to open it.
    pub open: bool,
    pub batch: Option<BatchOf>,
}

impl FileToSend {
    /// The file at `path`, and what is in it.
    pub(crate) async fn at(path: &Path, open: bool) -> std::io::Result<(Self, tokio::fs::File)> {
        // Before it is opened: that of a pipe would not end.
        let metadata = tokio::fs::metadata(path).await?;
        if !metadata.is_file() {
            return Err(std::io::Error::other("it is not a regular file"));
        }
        let since = |time: std::io::Result<SystemTime>| {
            let since = time.ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            u64::try_from(since.as_millis()).ok()
        };
        let name = path.file_name().unwrap_or_default();
        let file = Self {
            filename: name.to_string_lossy().into_owned(),
            size: metadata.len(),
            modified: since(metadata.modified()),
            created: since(metadata.created()),
            open,
            batch: None,
        };
        Ok((file, tokio::fs::File::open(path).await?))
    }
}

/// The files it goes together with.
#[derive(Debug, Clone)]
pub struct BatchOf {
    /// The same for each of them.
    pub name: String,
    pub files: u32,
    pub bytes: u64,
}

struct Batch {
    ongoing: Arc<Ongoing>,
    /// Files of it that are being sent, or wait for their turn.
    running: u32,
    /// How many came so far.
    seen: u64,
    turn: Turn,
}

/// One of a batch's `running`, however it ends.
struct Joined {
    sender: Arc<Sender>,
    key: Key,
}

impl Drop for Joined {
    fn drop(&mut self) {
        self.sender.leave(self.key.clone());
    }
}

/// A device's turn, while one has it. The files of a batch have it together,
/// from the first to the last: the device tells them from others only by when
/// they come.
type Turn = Arc<tokio::sync::Mutex<Option<OwnedMutexGuard<()>>>>;

/// Device and name.
type Key = (String, String);

pub struct Sender {
    transfers: Arc<Transfers>,
    popups: Arc<DesktopPopups>,
    batches: Mutex<HashMap<Key, Batch>>,
    /// One file at a time goes to a device.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Sender {
    pub(super) fn new(transfers: Arc<Transfers>, popups: Arc<DesktopPopups>) -> Self {
        Self {
            transfers,
            popups,
            batches: Mutex::default(),
            turns: Mutex::default(),
        }
    }

    fn batches(&self) -> MutexGuard<'_, HashMap<Key, Batch>> {
        self.batches.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Send the file once those before it are through. Returns when the
    /// device has all of it.
    pub async fn send(
        self: &Arc<Self>,
        connections: &ConnectionManager,
        device_id: &str,
        file: FileToSend,
        content: impl AsyncRead + Send + Unpin + 'static,
    ) -> Result<()> {
        let key = file
            .batch
            .as_ref()
            .map(|b| (device_id.to_string(), b.name.clone()));
        let (ongoing, turn, joined) = match key {
            Some(key) => {
                let (ongoing, turn) = self.join(&key, &file);
                let sender = self.clone();
                (ongoing, turn, Some(Joined { sender, key }))
            }
            None => (self.start(device_id, &file), Turn::default(), None),
        };
        let sent = self
            .send_one(connections, device_id, &file, content, &ongoing, &turn)
            .await;
        match &sent {
            Ok(()) => ongoing.file_done(),
            Err(e) => ongoing.file_failed(e.to_string()),
        }
        if joined.is_none() {
            self.finish(&ongoing);
        }
        sent
    }

    fn start(&self, device_id: &str, file: &FileToSend) -> Arc<Ongoing> {
        let batch = file.batch.as_ref();
        let ongoing = Arc::new(self.transfers.start(Transfer {
            filename: file.filename.clone(),
            batch: batch.map(|b| b.name.clone()),
            files: batch.map_or(1, |b| b.files.max(1)),
            bytes: Some(batch.map_or(file.size, |b| b.bytes.max(file.size))),
            ..Transfer::new(device_id, Direction::Sending)
        }));
        showing::follow(&self.popups, &ongoing);
        ongoing
    }

    fn join(&self, key: &Key, file: &FileToSend) -> (Arc<Ongoing>, Turn) {
        let mut batches = self.batches();
        let batch = batches.entry(key.clone()).or_insert_with(|| Batch {
            ongoing: self.start(&key.0, file),
            running: 0,
            seen: 0,
            turn: Turn::default(),
        });
        batch.running += 1;
        batch.seen += 1;
        (batch.ongoing.clone(), batch.turn.clone())
    }

    /// A file of the batch is through. The last one ends it, and so does
    /// waiting for a next one that does not come.
    fn leave(self: &Arc<Self>, key: Key) {
        let (ongoing, seen, turn) = {
            let mut batches = self.batches();
            let Some(batch) = batches.get_mut(&key) else {
                return;
            };
            batch.running -= 1;
            if batch.running > 0 {
                return;
            }
            let now = batch.ongoing.now();
            if now.files_done + now.files_failed >= now.files {
                let ongoing = batch.ongoing.clone();
                batches.remove(&key);
                drop(batches);
                return self.finish(&ongoing);
            }
            (
                batch.ongoing.clone(),
                batch.seen,
                Arc::downgrade(&batch.turn),
            )
        };
        let this = self.clone();
        // None is left when the daemon ends.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let too_late = tokio::time::sleep(NEXT_WITHIN);
            tokio::pin!(too_late);
            tokio::select! {
                () = &mut too_late => {}
                // Nothing more of it goes there, and the next one may.
                () = ongoing.cancel.cancelled() => {
                    this.finish(&ongoing);
                    if let Some(turn) = turn.upgrade() {
                        turn.lock().await.take();
                    }
                    too_late.await;
                }
            }
            let mut batches = this.batches();
            // Another may have the name by now.
            let is_it = |b: &Batch| Arc::ptr_eq(&b.ongoing, &ongoing) && b.seen == seen;
            if batches.get(&key).is_some_and(is_it) {
                let batch = batches.remove(&key);
                drop(batches);
                if let Some(batch) = batch {
                    this.finish(&batch.ongoing);
                }
            }
        });
    }

    fn finish(&self, ongoing: &Ongoing) {
        if ongoing.now().state != TransferState::Running {
            return;
        }
        ongoing.finish();
        showing::sent(&self.popups, ongoing);
    }

    /// Wait until it is this file's turn, in its batch and at the device.
    async fn turn_of<'a>(
        &self,
        device_id: &str,
        turn: &'a Turn,
    ) -> tokio::sync::MutexGuard<'a, Option<OwnedMutexGuard<()>>> {
        let mut has = turn.lock().await;
        if has.is_none() {
            let device = {
                let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
                turns.entry(device_id.to_string()).or_default().clone()
            };
            *has = Some(device.lock_owned().await);
        }
        has
    }

    async fn send_one(
        &self,
        connections: &ConnectionManager,
        device_id: &str,
        file: &FileToSend,
        content: impl AsyncRead + Send + Unpin + 'static,
        ongoing: &Arc<Ongoing>,
        turn: &Turn,
    ) -> Result<()> {
        let _turn = tokio::select! {
            biased;
            () = ongoing.cancel.cancelled() => {
                return Err(cancelled());
            }
            turn = self.turn_of(device_id, turn) => turn,
        };
        ongoing.update(|t| t.filename.clone_from(&file.filename));
        let packet = announcement(file);
        if file.size == 0 {
            // Upstream sends no payload for it either: its name says it all.
            return connections
                .send_packet(&device_id.to_string(), &packet)
                .await;
        }
        let (plugin, watch) = (super::PLUGIN_NAME, ongoing.watch());
        connections
            .send_packet_with_payload(plugin, device_id, packet, file.size, content, watch)
            .await
    }
}

/// Body keys from compositeuploadjob.cpp:105-120 and shareplugin.cpp:262-280.
fn announcement(file: &FileToSend) -> Packet {
    let (files, bytes) = match &file.batch {
        Some(batch) => (batch.files.max(1), batch.bytes.max(file.size)),
        None => (1, file.size),
    };
    let mut body = json!({
        "filename": file.filename,
        "numberOfFiles": files,
        "totalPayloadSize": bytes,
        "open": file.open,
    });
    if let Some(modified) = file.modified {
        body["lastModified"] = modified.into();
    }
    if let Some(created) = file.created {
        body["creationTime"] = created.into();
    }
    Packet::new("kdeconnect.share.request".to_string(), body)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::TransferState;
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, OUR_ID, PEER_ID};
    use crate::app::AppState;
    use crate::plugins::desktop_popup::fake::until;
    use crate::protocol::payload_transfer::PayloadTransfer;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const API_KEY: &str = "a-key";

    /// A linked phone that gets files from us.
    struct Phone {
        state: Arc<AppState>,
        link: Arc<ConnectionManager>,
        server: tokio::task::JoinHandle<()>,
        dirs: [tempfile::TempDir; 2],
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    impl Phone {
        async fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let settings = crate::config::settings::AppSettings {
                api_keys: vec![API_KEY.to_string()],
                ..crate::config::settings::AppSettings::new_with_data_dir(dir.path().into())
            };
            let state = Arc::new(AppState::new_without_input(settings).unwrap());
            let (link, server, phone_dir) = connect_paired_peer(&state).await;
            let (here, there) = (&state.cert_manager, &link.cert_manager);
            for (own, id, other) in [(here, OUR_ID, there), (there, PEER_ID, here)] {
                own.ensure_own_certificate(id, "X").unwrap();
                let (pem, _) = own.load_own_certificate().unwrap();
                let cert = openssl::x509::X509::from_pem(&pem).unwrap();
                let cert = cert.to_der().unwrap();
                other.store_peer_certificate(id, &cert).unwrap();
            }
            let dirs = [dir, phone_dir];
            Self {
                state,
                link,
                server,
                dirs,
            }
        }

        fn send(
            &self,
            file: FileToSend,
            content: &'static [u8],
        ) -> tokio::task::JoinHandle<Result<()>> {
            let state = self.state.clone();
            tokio::spawn(async move {
                let sender = state.plugins.share.sender();
                let to = &state.connection_manager;
                sender.send(to, PEER_ID, file, content).await
            })
        }

        async fn packet(&self) -> Packet {
            let packet = self.link.recv_packet(&OUR_ID.to_string()).await.unwrap();
            assert_eq!(packet.packet_type, "kdeconnect.share.request");
            packet
        }

        /// Get the file a packet announces.
        async fn get(&self, packet: &Packet) -> Result<Vec<u8>> {
            let info = packet.payload_transfer_info.clone().unwrap();
            let info = serde_json::from_value(info).unwrap();
            let path = self.dirs[1].path().join("got");
            let _ = std::fs::remove_file(&path);
            let size = packet.payload_size.unwrap().known().unwrap();
            PayloadTransfer::new(self.link.cert_manager.clone(), OUR_ID.to_string())
                .with_link_peer(Some("127.0.0.1:1".parse().unwrap()))
                .receive_file(&info, size, &path)
                .await?;
            Ok(std::fs::read(path).unwrap())
        }

        fn transfers(&self) -> Vec<Transfer> {
            self.state.plugins.share.transfers().all()
        }
    }

    fn named(filename: &str, size: u64) -> FileToSend {
        FileToSend {
            filename: filename.to_string(),
            size,
            ..FileToSend::default()
        }
    }

    fn in_batch(filename: &str, size: u64, files: u32, bytes: u64) -> FileToSend {
        let name = "photos".to_string();
        FileToSend {
            batch: Some(BatchOf { name, files, bytes }),
            ..named(filename, size)
        }
    }

    #[tokio::test]
    async fn a_file_arrives_with_all_that_is_known_of_it() {
        let phone = Phone::new().await;
        let file = FileToSend {
            modified: Some(2000),
            created: Some(1000),
            open: true,
            ..named("a.txt", 5)
        };
        let sent = phone.send(file, b"hello");
        let packet = phone.packet().await;
        let expected = json!({"filename": "a.txt", "numberOfFiles": 1, "totalPayloadSize": 5,
            "open": true, "lastModified": 2000, "creationTime": 1000});
        assert_eq!(packet.body, expected);
        assert_eq!(phone.transfers()[0].state, TransferState::Running);
        assert_eq!(phone.get(&packet).await.unwrap(), b"hello");
        sent.await.unwrap().unwrap();
        let over = phone.transfers().remove(0);
        assert_eq!((over.state, over.bytes_done), (TransferState::Done, 5));
        assert_eq!(over.direction, Direction::Sending);
    }

    #[tokio::test]
    async fn an_empty_file_is_its_name() {
        let phone = Phone::new().await;
        phone.send(named("empty", 0), b"").await.unwrap().unwrap();
        let packet = phone.packet().await;
        assert_eq!(packet.body["filename"], "empty");
        assert!(packet.payload_size.is_none() && packet.payload_transfer_info.is_none());
        assert_eq!(phone.transfers()[0].state, TransferState::Done);
    }

    #[tokio::test]
    async fn the_files_of_a_batch_are_one_transfer() {
        let phone = Phone::new().await;
        let first = phone.send(in_batch("a", 1, 2, 3), b"a");
        let a = phone.packet().await;
        // Handed over early, it still waits for its turn.
        let second = phone.send(in_batch("b", 2, 2, 3), b"bb");
        until(|| {
            phone
                .state
                .plugins
                .share
                .sender()
                .batches()
                .values()
                .any(|b| b.running == 2)
        })
        .await;
        assert_eq!(phone.transfers()[0].filename, "a");
        assert_eq!(phone.get(&a).await.unwrap(), b"a");
        first.await.unwrap().unwrap();
        let b = phone.packet().await;
        assert_eq!(b.body["numberOfFiles"], 2);
        assert_eq!(b.body["totalPayloadSize"], 3);
        assert_eq!(phone.get(&b).await.unwrap(), b"bb");
        second.await.unwrap().unwrap();
        let all = phone.transfers();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].state, all[0].files_done), (TransferState::Done, 2));
        assert_eq!(all[0].batch.as_deref(), Some("photos"));
        assert!(phone.state.plugins.share.sender().batches().is_empty());
    }

    /// Whoever was sending them is gone.
    #[tokio::test]
    async fn a_batch_without_its_next_file_has_failed() {
        let phone = Phone::new().await;
        let sent = phone.send(in_batch("a", 1, 2, 3), b"a");
        let a = phone.packet().await;
        phone.get(&a).await.unwrap();
        sent.await.unwrap().unwrap();
        assert_eq!(phone.transfers()[0].state, TransferState::Running);
        until(|| phone.transfers()[0].state == TransferState::Failed).await;
        assert_eq!(phone.transfers()[0].files_failed, 1);
    }

    /// A file that takes long keeps its batch, whether it was handed over
    /// before or after the one ahead of it was through.
    #[tokio::test]
    async fn a_slow_file_is_not_a_missing_one() {
        let phone = Phone::new().await;
        let first = phone.send(in_batch("a", 1, 4, 4), b"a");
        let a = phone.packet().await;
        let second = phone.send(in_batch("b", 1, 4, 4), b"b");
        let sender = phone.state.plugins.share.sender().clone();
        until(|| sender.batches().values().any(|b| b.running == 2)).await;
        phone.get(&a).await.unwrap();
        first.await.unwrap().unwrap();
        let b = phone.packet().await;
        tokio::time::sleep(NEXT_WITHIN * 2).await;
        assert_eq!(phone.transfers()[0].state, TransferState::Running);
        phone.get(&b).await.unwrap();
        second.await.unwrap().unwrap();
        let third = phone.send(in_batch("c", 1, 4, 4), b"c");
        let c = phone.packet().await;
        tokio::time::sleep(NEXT_WITHIN * 2).await;
        assert_eq!(phone.transfers()[0].state, TransferState::Running);
        phone.get(&c).await.unwrap();
        third.await.unwrap().unwrap();
        assert_eq!(phone.transfers().len(), 1);
    }

    #[tokio::test]
    async fn a_cancelled_batch_sends_nothing_more() {
        let phone = Phone::new().await;
        let first = phone.send(in_batch("a", 1, 3, 3), b"a");
        phone.packet().await;
        let second = phone.send(in_batch("b", 1, 3, 3), b"b");
        let transfers = phone.state.plugins.share.transfers();
        assert!(transfers.cancel(phone.transfers()[0].id));
        assert!(first.await.unwrap().is_err());
        assert!(second.await.unwrap().is_err());
        // It is over at once, and no longer says that it runs.
        let asked = std::time::Instant::now();
        until(|| phone.transfers()[0].state == TransferState::Cancelled).await;
        assert!(asked.elapsed() < NEXT_WITHIN / 2);
        let third = phone.send(in_batch("c", 1, 3, 3), b"c");
        let error = third.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("cancelled"), "{error}");
        assert_eq!(phone.transfers().len(), 1);
        assert_eq!(phone.transfers()[0].state, TransferState::Cancelled);
    }

    /// The device would count another's file as one of the batch.
    #[tokio::test]
    async fn another_file_waits_for_the_whole_batch() {
        let phone = Phone::new().await;
        let first = phone.send(in_batch("a", 1, 2, 2), b"a");
        let a = phone.packet().await;
        let other = phone.send(named("z", 1), b"z");
        until(|| phone.transfers().len() == 2).await;
        phone.get(&a).await.unwrap();
        first.await.unwrap().unwrap();
        let second = phone.send(in_batch("b", 1, 2, 2), b"b");
        for (name, sent) in [("b", second), ("z", other)] {
            let packet = phone.packet().await;
            assert_eq!(packet.body["filename"], name);
            phone.get(&packet).await.unwrap();
            sent.await.unwrap().unwrap();
        }
    }

    /// Whole although its files came one after another, like an upload's.
    #[tokio::test]
    async fn a_whole_batch_lets_the_next_one_go_at_once() {
        let phone = Phone::new().await;
        for name in ["a", "b"] {
            let sent = phone.send(in_batch(name, 0, 2, 0), b"");
            phone.packet().await;
            sent.await.unwrap().unwrap();
        }
        let alone = phone.send(named("alone", 0), b"");
        let alone = tokio::time::timeout(NEXT_WITHIN / 2, alone).await;
        alone.expect("it waits for the batch").unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_batch_that_ends_early_lets_the_next_one_go() {
        let phone = Phone::new().await;
        let sender = phone.state.plugins.share.sender().clone();
        let first = phone.send(in_batch("a", 1, 2, 2), b"a");
        let a = phone.packet().await;
        phone.get(&a).await.unwrap();
        first.await.unwrap().unwrap();
        let transfers = phone.state.plugins.share.transfers();
        assert!(transfers.cancel(phone.transfers()[0].id));
        let next = phone.send(named("z", 1), b"z");
        let packet = phone.packet().await;
        assert_eq!(sender.batches().len(), 1, "not only when it was too late");
        phone.get(&packet).await.unwrap();
        next.await.unwrap().unwrap();
        until(|| sender.batches().is_empty()).await;

        // Whoever was handing it over went away in the middle of it.
        let gone = phone.send(in_batch("c", 1, 2, 2), b"c");
        phone.packet().await;
        gone.abort();
        let next = phone.send(named("y", 1), b"y");
        let packet = phone.packet().await;
        assert_eq!(packet.body["filename"], "y");
        assert!(sender.batches().is_empty());
        phone.get(&packet).await.unwrap();
        next.await.unwrap().unwrap();
    }

    /// A batch may be called what an earlier one was.
    #[tokio::test]
    async fn a_batch_is_not_ended_for_an_earlier_one_of_its_name() {
        let phone = Phone::new().await;
        for _ in 0..2 {
            let a = phone.send(in_batch("a", 1, 2, 2), b"a");
            let packet = phone.packet().await;
            phone.get(&packet).await.unwrap();
            a.await.unwrap().unwrap();
            if phone.transfers().len() == 1 {
                let b = phone.send(in_batch("b", 1, 2, 2), b"b");
                let packet = phone.packet().await;
                phone.get(&packet).await.unwrap();
                b.await.unwrap().unwrap();
                tokio::time::sleep(NEXT_WITHIN * 2 / 3).await;
            }
        }
        tokio::time::sleep(NEXT_WITHIN * 2 / 3).await;
        assert_eq!(phone.transfers()[1].state, TransferState::Running);
    }

    #[tokio::test]
    async fn content_that_ends_early_is_a_failure() {
        let phone = Phone::new().await;
        let sent = phone.send(named("a", 9), b"short");
        let packet = phone.packet().await;
        assert!(phone.get(&packet).await.is_err());
        assert!(sent.await.unwrap().is_err());
        let over = phone.transfers().remove(0);
        assert_eq!(over.state, TransferState::Failed);
        assert!(over.error.is_some());
    }

    /// Over the API, the device gets a file while it is still coming in.
    #[tokio::test]
    async fn an_upload_goes_straight_to_the_device() {
        let phone = Phone::new().await;
        let app = crate::api::build_router(phone.state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let mut upload = tokio::net::TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST /api/v1/devices/{PEER_ID}/share/send?filename=a.txt&last_modified=7 HTTP/1.1\r\n\
             Host: x\r\nX-API-Key: {API_KEY}\r\nContent-Length: 10\r\nConnection: close\r\n\r\nfirst"
        );
        upload.write_all(head.as_bytes()).await.unwrap();
        let packet = phone.packet().await;
        assert_eq!(packet.body["lastModified"], 7);
        let (got, ()) = tokio::join!(phone.get(&packet), async {
            until(|| phone.transfers()[0].bytes_done == 5).await;
            upload.write_all(b"-last").await.unwrap();
        });
        assert_eq!(got.unwrap(), b"first-last");
        let mut answer = String::new();
        upload.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.contains(r#""size":10"#), "{answer}");
        server.abort();
    }
}
