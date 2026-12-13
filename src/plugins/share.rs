//! Share plugin
//!
//! Single Responsibility: Handle kdeconnect.share.request packets — a file
//! (received via payload transfer), a block of text (staged in the download
//! dir), or a URL (handed to xdg-open behind a scheme allowlist) — plus the
//! kdeconnect.share.request.update batch-progress packet.
//!
//! Upstream reference: kdeconnect-kde plugins/share/shareplugin.cpp:97-239
//! (receive) and :262-299 (send); kdeconnect-android
//! plugins/share/SharePlugin.java:205-346.

pub(crate) mod folder;
mod opening;
mod receiving;
pub mod recent;
mod sending;
mod showing;
mod transfers;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tracing::{error, info, warn};

pub use opening::{UrlOpener, XdgOpenUrlOpener};
pub use receiving::ReceivedFile;
use receiving::{Offer, Receiver};
pub use sending::{BatchOf, FileToSend, Sender};
pub use transfers::{Direction, Transfer, TransferState, Transfers};

use crate::protocol::payload_transfer::PayloadTransferInfo;
use crate::protocol::types::{Packet, PayloadSize};
use crate::utils::errors::Result;

use super::plugin::Plugin;
use super::{OpenLinks, PluginEvent, PluginEventBroadcaster};

/// Batch-progress metadata for a multi-file transfer. Both upstream senders
/// put these two keys on every `kdeconnect.share.request` in a batch
/// (CompositeUploadFileJob.java:148-152; compositeuploadjob.cpp:109-110) and
/// also send them alone as `kdeconnect.share.request.update` when files are
/// appended to a batch already in flight
/// (CompositeUploadFileJob.java:186-193; compositeuploadjob.cpp:209-217).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchTotals {
    pub number_of_files: u32,
    pub total_payload_size: u64,
    /// A present value did not fit its field's type and was read as zero.
    pub rejected: bool,
}

/// Read the batch-progress keys off a packet body. Either key may be absent:
/// kde's receiver checks them with two independent `has()` calls
/// (compositefiletransferjob.cpp:59-66), so a packet carrying only one is
/// legal and the missing half reads as zero. `None` means neither was present.
pub fn parse_batch_totals(body: &serde_json::Value) -> Option<BatchTotals> {
    let present = |key: &str| !matches!(body.get(key), None | Some(serde_json::Value::Null));
    if !present("numberOfFiles") && !present("totalPayloadSize") {
        return None;
    }
    let number_of_files = body
        .get("numberOfFiles")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    let total_payload_size = body.get("totalPayloadSize").and_then(|v| v.as_u64());
    // A present value that does not fit its field's type (too large,
    // negative, not a number) is read as zero, and the rejection is
    // reported so the caller can say so.
    let rejected = (present("numberOfFiles") && number_of_files.is_none())
        || (present("totalPayloadSize") && total_payload_size.is_none());
    Some(BatchTotals {
        number_of_files: number_of_files.unwrap_or(0),
        total_payload_size: total_payload_size.unwrap_or(0),
        rejected,
    })
}

/// Cap on the `text` body of a share request, applied in both directions.
/// The wire packet reader caps a whole line at 512 KiB
/// (protocol/packet.rs:76, mirroring Android's MAX_IDENTITY_PACKET_SIZE at
/// LanLinkProvider.java:68) and JSON escaping inflates text, so half of that
/// keeps anything we send comfortably inside the peer's reader.
pub const MAX_SHARE_TEXT_BYTES: usize = 256 * 1024;

/// Schemes we are willing to hand to the desktop's URL handler. Upstream
/// opens whatever it is given (shareplugin.cpp:232-235 calls
/// QDesktopServices::openUrl unconditionally; SharePlugin.java:236-245 fires
/// an unconditional ACTION_VIEW). Handing an arbitrary scheme to the desktop's
/// handler registry on the say-so of a paired device is a
/// remote-code-execution shape we decline to reproduce, so the set is closed.
const ALLOWED_URL_SCHEMES: &[&str] = &["http", "https", "ftp", "ftps", "mailto", "tel"];

/// The lowercased scheme of `url` when it is one we will open, `None`
/// otherwise. Rejects: an empty string, any control character, a missing or
/// empty scheme, an empty remainder, a scheme that does not match RFC 3986's
/// `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`, and anything outside
/// ALLOWED_URL_SCHEMES.
pub fn allowed_url_scheme(url: &str) -> Option<String> {
    if url.is_empty() || url.chars().any(|c| c.is_control()) {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    if rest.is_empty() {
        return None;
    }
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    ALLOWED_URL_SCHEMES
        .contains(&scheme.as_str())
        .then_some(scheme)
}

pub struct SharePlugin {
    receiver: Receiver,
    sender: Arc<Sender>,
    plugin_events: Arc<PluginEventBroadcaster>,
    clipboard: Option<Arc<super::ClipboardPlugin>>,
}

impl Default for SharePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SharePlugin {
    pub fn new() -> Self {
        let plugin_events = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let receiver = Receiver::new(plugin_events.clone());
        Self {
            sender: Arc::new(Sender::new(
                receiver.transfers.clone(),
                receiver.popups.clone(),
            )),
            receiver,
            plugin_events,
            clipboard: None,
        }
    }

    /// Wire the daemon's certificate manager — required for payload TLS.
    /// Without it, incoming file transfers are refused (never silently
    /// plaintext, never a throwaway cert store).
    pub fn with_cert_manager(
        mut self,
        cert_manager: Arc<crate::protocol::crypto::CertificateManager>,
    ) -> Self {
        self.receiver.certs = Some(cert_manager);
        self
    }

    /// Wire the daemon's connection manager — used to resolve the sender's
    /// address when Android sends a `{port}`-only payloadTransferInfo.
    pub fn with_connection_manager(
        mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        self.receiver.connections = Some(connection_manager);
        self
    }

    /// Wire the daemon's plugin-event broadcaster. Without it the plugin
    /// still works; its events just go to a broadcaster nobody subscribed to.
    pub fn with_events(mut self, plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        self.receiver.transfers = Arc::new(Transfers::new(plugin_events.clone()));
        self.renew_sender();
        self.plugin_events = plugin_events;
        self
    }

    /// Where shared text goes. Without it the text is only stored.
    pub fn with_clipboard(mut self, clipboard: Arc<super::ClipboardPlugin>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// Where each device's folder is set. Without it everything goes to the
    /// download dir.
    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.receiver.device_settings = settings;
        self
    }

    /// The devices, for their names.
    pub fn with_devices(mut self, devices: Arc<crate::device::DeviceRegistry>) -> Self {
        self.receiver.devices = Some(devices);
        self
    }

    /// Show on the desktop what arrives.
    pub fn with_popups(mut self, popups: Arc<super::desktop_popup::DesktopPopups>) -> Self {
        self.receiver.popups = popups;
        self.renew_sender();
        self
    }

    /// It shares the transfers and popups with the receiving side.
    fn renew_sender(&mut self) {
        let (transfers, popups) = (&self.receiver.transfers, &self.receiver.popups);
        self.sender = Arc::new(Sender::new(transfers.clone(), popups.clone()));
    }

    /// What sends files to the devices.
    pub fn sender(&self) -> &Arc<Sender> {
        &self.sender
    }

    /// Replace the URL opener. Production uses `XdgOpenUrlOpener`; tests
    /// substitute a recording one.
    pub fn with_url_opener(mut self, opener: Arc<dyn UrlOpener>) -> Self {
        self.receiver.opener = opener;
        self
    }

    /// The files on their way, and the latest that were.
    pub fn transfers(&self) -> &Arc<Transfers> {
        &self.receiver.transfers
    }

    /// The batch totals a packet carries, if any.
    fn totals(device_id: &str, body: &serde_json::Value) -> Option<BatchTotals> {
        let totals = parse_batch_totals(body)?;
        if totals.rejected {
            warn!(
                device_id = %device_id,
                event = "share_batch_totals_invalid",
                "Share batch totals could not be read; treating them as 0"
            );
        }
        Some(totals)
    }

    pub fn with_download_dir(mut self, dir: PathBuf) -> Self {
        self.receiver.download_dir = dir;
        self
    }

    pub fn download_dir(&self) -> &PathBuf {
        &self.receiver.download_dir
    }

    pub async fn received_files(&self) -> Vec<ReceivedFile> {
        self.receiver.received().await
    }

    /// A staging filename in kdeconnect-kde's shape (shareplugin.cpp:201-203 uses
    /// the QTemporaryFile template `kdeconnect-XXXXXX.txt`). Random hex stands in
    /// for mkstemp; the exclusive create in `create_unique_destination` is what
    /// actually guarantees no clobber, so the randomness only keeps the retry
    /// loop short.
    fn text_filename() -> String {
        format!("kdeconnect-{:08x}.txt", rand::random::<u32>())
    }

    pub fn sanitize_filename(filename: &str) -> Option<String> {
        let path = Path::new(filename);

        if path.is_absolute() {
            warn!(filename = ?filename, event = "share_path_traversal", "Rejected absolute path");
            return None;
        }

        let components: Vec<_> = path.components().collect();
        for component in &components {
            if matches!(component, std::path::Component::ParentDir) {
                warn!(filename = ?filename, event = "share_path_traversal", "Rejected path traversal");
                return None;
            }
        }

        // Flatten to the basename: joining Normal components with '/' would
        // let a peer escape the download dir through a SYMLINKED intermediate
        // component (create_new blocks a symlink only as the final component).
        // kdeconnect-kde flattens the same way.
        let safe_name = components.iter().rev().find_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        });

        match safe_name {
            Some(name) => Some(name.to_string()),
            None => {
                warn!(filename = ?filename, event = "share_empty_filename", "Rejected empty filename");
                None
            }
        }
    }

    /// Put an incoming shared text on the clipboard and say so, as
    /// kdeconnect-kde (shareplugin.cpp:148-165) and Android
    /// (SharePlugin.java:249-250) do. It is also kept as a file in the
    /// download dir and broadcast on the plugin event stream.
    async fn receive_text(&self, device_id: &str, text: &str) {
        if text.len() > MAX_SHARE_TEXT_BYTES {
            warn!(
                device_id = %device_id,
                size = text.len(),
                limit = MAX_SHARE_TEXT_BYTES,
                event = "share_text_too_large",
                "Shared text exceeds the size cap — dropping"
            );
            return;
        }

        // The file first: nothing the desktop does with its clipboard can
        // then lose the text.
        let file = self.keep_text(device_id, text).await;

        let copied = match &self.clipboard {
            Some(clipboard) => clipboard.receive_shared_text(device_id, text).await,
            None => false,
        };
        let on_clipboard = if copied { ", on the clipboard" } else { "" };
        let link = opening::link_at_the_end(text);
        let opens = self.receiver.settings(device_id).open_links == OpenLinks::Text;
        if let Some(link) = link.filter(|_| opens) {
            self.receiver.opener.open(link).await;
        }
        let file = file.map(|path| path.to_string_lossy().into_owned());
        let buttons = [
            (file, "Open in text editor"),
            (link.map(str::to_string), "Open link"),
        ];
        self.receiver.say_with_buttons(
            device_id,
            move |name| format!("Text from {name}{on_clipboard}"),
            text,
            buttons,
        );
    }

    /// Keep a shared text as a file in the device's folder and announce it.
    async fn keep_text(&self, device_id: &str, text: &str) -> Option<PathBuf> {
        let folder = self.receiver.folder_for(device_id).await;
        if let Err(e) = tokio::fs::create_dir_all(&folder).await {
            error!(
                error = %e,
                dir = %folder.display(),
                event = "share_text_mkdir_failed",
                "Failed to create download directory"
            );
            return None;
        }

        let desired = folder.join(Self::text_filename());
        let (mut file, path) =
            match crate::utils::unique_file::create_unique_destination(&desired).await {
                Ok(created) => created,
                Err(e) => {
                    error!(
                        error = %e,
                        event = "share_text_create_failed",
                        "Failed to create the staging file for shared text"
                    );
                    return None;
                }
            };

        use tokio::io::AsyncWriteExt;
        if let Err(e) = file.write_all(text.as_bytes()).await {
            error!(error = %e, event = "share_text_write_failed", "Failed to write shared text");
            let _ = tokio::fs::remove_file(&path).await;
            return None;
        }
        // tokio's File buffers internally; a drop without shutdown can
        // discard buffered bytes (same reason api/handlers/share.rs:321-323
        // shuts down explicitly).
        if let Err(e) = file.shutdown().await {
            error!(error = %e, event = "share_text_flush_failed", "Failed to flush shared text");
            let _ = tokio::fs::remove_file(&path).await;
            return None;
        }

        let filename = path
            .strip_prefix(&folder)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();

        info!(
            device_id = %device_id,
            path = %path.display(),
            bytes = text.len(),
            event = "share_text_received",
            "Received shared text"
        );

        self.receiver
            .record(ReceivedFile {
                device_id: device_id.to_string(),
                filename,
                path: path.clone(),
                size: text.len() as u64,
            })
            .await;

        self.plugin_events.broadcast(PluginEvent::ShareText {
            device_id: device_id.to_string(),
            text: text.to_string(),
            path: path.to_string_lossy().into_owned(),
        });
        Some(path)
    }

    /// Hand an incoming shared URL to the desktop and surface it. kde opens
    /// it and stages nothing (shareplugin.cpp:232-235); Android fires
    /// ACTION_VIEW (SharePlugin.java:236-245). One that is not opened, because
    /// the user wants to be asked or its scheme is not allowed, is shown.
    async fn receive_url(&self, device_id: &str, url: &str) {
        let asks = self.receiver.settings(device_id).open_links == OpenLinks::Never;
        let scheme = allowed_url_scheme(url);
        let link = scheme.is_some().then(|| url.to_string());
        let opened = match scheme {
            Some(scheme) => {
                info!(
                    device_id = %device_id,
                    scheme = %scheme,
                    event = "share_url_received",
                    "Received shared URL"
                );
                !asks && self.receiver.opener.open(url).await
            }
            None => {
                warn!(
                    device_id = %device_id,
                    event = "share_url_scheme_rejected",
                    "Shared URL has no allowed scheme — surfacing without opening"
                );
                false
            }
        };

        if !opened {
            let summary = |name: &str| format!("Link from {name}");
            let buttons = [(link, "Open link")];
            self.receiver
                .say_with_buttons(device_id, summary, url, buttons);
        }

        self.plugin_events.broadcast(PluginEvent::ShareUrl {
            device_id: device_id.to_string(),
            url: url.to_string(),
            opened,
        });
    }
}

/// The share plugin's name, as its switch knows it.
pub const PLUGIN_NAME: &str = "share";

#[async_trait::async_trait]
impl Plugin for SharePlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.share.request".to_string(),
            // Consumed, never sent: see the module note on why we have no
            // multi-file batch to report on.
            "kdeconnect.share.request.update".to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.share.request".to_string()]
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type == "kdeconnect.share.request.update" {
            if let Some(totals) = Self::totals(device_id, &packet.body) {
                self.receiver.expect(device_id, totals);
            }
            return Ok(None);
        }
        // Text, url and filename each drive an action (a copy, an open, a
        // file write): an unusable one refuses the packet
        // (plugins::peer_value), before anything (the batch totals
        // included) is recorded.
        use super::peer_value::action as read;
        let text = read(device_id, &packet.body, "text", serde_json::Value::as_str)?;
        let url = read(device_id, &packet.body, "url", serde_json::Value::as_str)?;
        let filename = read(
            device_id,
            &packet.body,
            "filename",
            serde_json::Value::as_str,
        )?;

        // The transfer info decides what is dialled and written: one that
        // does not parse refuses the packet, before anything is recorded.
        let transfer_info = match packet.payload_transfer_info.clone() {
            Some(value) => Some(
                serde_json::from_value::<PayloadTransferInfo>(value).map_err(|_| {
                    super::peer_value::refuse(
                        device_id,
                        "payloadTransferInfo",
                        "not the expected type or range",
                    )
                })?,
            ),
            None => None,
        };

        // A `filename` key, even null, marks a file share (as before).
        let has_file =
            packet.payload_transfer_info.is_some() || packet.body.get("filename").is_some();

        if !has_file {
            if let Some(text) = text {
                self.receive_text(device_id, text).await;
                return Ok(None);
            }
            if let Some(url) = url {
                self.receive_url(device_id, url).await;
                return Ok(None);
            }
            warn!(
                device_id = %device_id,
                event = "share_nothing_attached",
                "share.request carried neither a file, text, nor url"
            );
            return Ok(None);
        }

        let Some(filename) = Self::sanitize_filename(filename.unwrap_or("shared_file")) else {
            error!(
                device_id = %device_id,
                event = "share_filename_rejected",
                "Filename rejected for security reasons"
            );
            return Ok(None);
        };
        // payloadSize and payloadTransferInfo are fields of the packet, not
        // of its body (NetworkPacket.kt).
        let payload = match (transfer_info, packet.payload_size) {
            (Some(info), Some(size)) => Some((info, size)),
            // An empty file comes as its name alone.
            (None, None | Some(PayloadSize::Known(0))) => None,
            (info, size) => {
                warn!(
                    device_id = %device_id,
                    has_address = info.is_some(),
                    has_size = size.is_some(),
                    event = "share_payload_incomplete",
                    "A file came without its size or its address; leaving it out"
                );
                return Ok(None);
            }
        };
        info!(
            device_id = %device_id,
            has_payload = payload.is_some(),
            event = "share_received",
            "Received share request"
        );
        let modified = packet.body.get("lastModified").and_then(|v| v.as_u64());
        self.receiver.take(
            device_id,
            Offer {
                filename,
                payload,
                modified: modified
                    .and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))),
                open: packet.body.get("open").and_then(|v| v.as_bool()) == Some(true),
                totals: Self::totals(device_id, &packet.body),
            },
        );
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::log_capture::{capture_logs_async, has_event};

    #[tokio::test]
    async fn test_share_plugin() {
        let plugin = SharePlugin::new();
        assert_eq!(plugin.name(), "share");
    }

    #[tokio::test]
    async fn test_custom_download_dir() {
        let plugin = SharePlugin::new().with_download_dir(PathBuf::from("/tmp/test-downloads"));
        assert_eq!(plugin.download_dir(), &PathBuf::from("/tmp/test-downloads"));
    }

    #[tokio::test]
    async fn test_sanitize_filename_normal() {
        assert_eq!(
            SharePlugin::sanitize_filename("photo.jpg"),
            Some("photo.jpg".to_string())
        );
        assert_eq!(
            SharePlugin::sanitize_filename("my file.txt"),
            Some("my file.txt".to_string())
        );
    }

    #[tokio::test]
    async fn test_sanitize_filename_flattens_to_basename() {
        // Nested names flatten to the basename so a symlinked intermediate
        // directory in the download dir is never traversed.
        assert_eq!(
            SharePlugin::sanitize_filename("subdir/file.txt"),
            Some("file.txt".to_string())
        );
        assert_eq!(
            SharePlugin::sanitize_filename("a/b/c/evil.txt"),
            Some("evil.txt".to_string())
        );
        assert_eq!(
            SharePlugin::sanitize_filename("./file.txt"),
            Some("file.txt".to_string())
        );
    }

    #[tokio::test]
    async fn test_sanitize_filename_path_traversal() {
        assert!(SharePlugin::sanitize_filename("../etc/passwd").is_none());
        assert!(SharePlugin::sanitize_filename("../../etc/shadow").is_none());
        assert!(SharePlugin::sanitize_filename("foo/../../bar").is_none());
        assert!(SharePlugin::sanitize_filename("..").is_none());
        assert!(SharePlugin::sanitize_filename("./../test").is_none());
    }

    #[tokio::test]
    async fn test_sanitize_filename_absolute() {
        assert!(SharePlugin::sanitize_filename("/etc/passwd").is_none());
        assert!(SharePlugin::sanitize_filename("/tmp/evil").is_none());
    }

    #[tokio::test]
    async fn test_sanitize_filename_empty() {
        assert!(SharePlugin::sanitize_filename("").is_none());
        assert!(SharePlugin::sanitize_filename("/").is_none());
    }

    // F-2: a `{port}`-only payloadTransferInfo resolves its address from the
    // live link's peer address; the full form is used as-is; with neither an
    // ip nor a link the transfer is dropped.

    const LINK_OUR_ID: &str = "share-client-aaaaaaaaaaaaaaaaaaa";
    const LINK_PEER_ID: &str = "share-peer-aaaaaaaaaaaaaaaaaaaaa";

    /// A ConnectionManager holding a live in-process TLS link to a peer, so
    /// `get_peer_addr` has a real address to hand out.
    async fn cm_with_live_link() -> (
        Arc<crate::protocol::ConnectionManager>,
        tokio::task::JoinHandle<()>,
        tempfile::TempDir,
    ) {
        crate::utils::test_support::live_link(LINK_OUR_ID, LINK_PEER_ID).await
    }

    /// The spawned receive must be handed the link's address: a transfer
    /// announced at the phone's own link address is dialled. (Without the
    /// address the receive refuses every dial.)
    #[tokio::test]
    async fn test_share_receive_dials_the_link_peer_address() {
        let (cm, _server, temp) = cm_with_live_link().await;
        let transfer_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the transfer port");
        let port = transfer_listener.local_addr().expect("addr").port();
        let plugin = SharePlugin::new()
            .with_download_dir(temp.path().join("downloads"))
            .with_cert_manager(cm.cert_manager.clone())
            .with_connection_manager(cm);

        let announcement = Packet::new(
            "kdeconnect.share.request".to_string(),
            serde_json::json!({"filename": "photo.jpg"}),
        )
        .with_payload_size(16)
        .with_payload_transfer_info(serde_json::json!({ "port": port }));
        plugin
            .handle_packet(LINK_PEER_ID, announcement)
            .await
            .expect("handle the announcement");

        // Bounds one failure mode, a receive that never dials; a dial
        // lands in microseconds.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            transfer_listener.accept(),
        )
        .await
        .expect("the link's own address must be dialled")
        .expect("accept the dial");
    }

    /// A real `kdeconnect.share.request` carrying text. Body shape from
    /// kdeconnect-kde shareplugin.cpp:296-298 (`shareText`) and Android
    /// SharePlugin.java:339-341 (the non-URL branch of `share`).
    const WIRE_SHARE_TEXT: &str = r#"{"id":1754179200000,"type":"kdeconnect.share.request","body":{"text":"remember the milk"}}"#;

    fn wire_packet(json: &str) -> Packet {
        crate::protocol::packet::PacketSerializer::deserialize(json.as_bytes())
            .expect("fixture must parse as a wire packet")
    }

    #[tokio::test]
    async fn test_incoming_text_is_written_to_download_dir() {
        let dir = tempfile::TempDir::new().expect("Value expected to be present");
        let plugin = SharePlugin::new().with_download_dir(dir.path().to_path_buf());

        plugin
            .handle_packet("phone-1", wire_packet(WIRE_SHARE_TEXT))
            .await
            .expect("handling must not error");

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .expect("download dir exists")
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1, "exactly one staged text file");
        let path = entries[0].path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("Value expected to be present");
        assert!(name.starts_with("kdeconnect-"), "{name}");
        assert!(name.ends_with(".txt"), "{name}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("staged file readable"),
            "remember the milk"
        );
    }

    /// Each phone's things go to its own folder, set on the store the
    /// daemon's plugin was given; a folder that has become unusable does
    /// not cost the user what was sent.
    #[tokio::test]
    async fn test_a_device_has_its_own_folder() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let (downloads, own) = (temp.path().join("downloads"), temp.path().join("own"));
        let settings = Arc::new(crate::plugins::DeviceSettingsStore::default());
        let plugin = SharePlugin::new()
            .with_download_dir(downloads.clone())
            .with_device_settings(settings.clone());
        let set = own.to_str().expect("utf-8").to_string();
        settings
            .change("phone-1", |s| s.receive_folder = Some(set))
            .await
            .expect("set");
        std::fs::create_dir(&own).expect("mkdir");
        let count = |dir: &Path| std::fs::read_dir(dir).map_or(0, |d| d.count());

        for phone in ["phone-1", "phone-2"] {
            let packet = wire_packet(WIRE_SHARE_TEXT);
            plugin.handle_packet(phone, packet).await.expect("share");
        }
        assert_eq!((count(&own), count(&downloads)), (1, 1));

        // Gone, like a drive that is not plugged in.
        std::fs::remove_dir_all(&own).expect("remove");
        let packet = wire_packet(WIRE_SHARE_TEXT);
        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("share");
        assert_eq!(count(&downloads), 2);
        assert!(!own.exists(), "the folder is not made again");
    }

    #[tokio::test]
    async fn test_the_daemons_plugin_has_the_device_settings() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let settings = crate::config::settings::AppSettings::new_with_data_dir(temp.path().into());
        let state = crate::app::AppState::new_without_input(settings).expect("state");
        assert!(Arc::ptr_eq(
            &state.plugins.share.receiver.device_settings,
            &state.device_settings
        ));
    }

    #[tokio::test]
    async fn test_the_daemons_plugin_has_the_clipboard() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let settings = crate::config::settings::AppSettings::new_with_data_dir(temp.path().into());
        let state = crate::app::AppState::new_without_input(settings).expect("state");
        let clipboard = state.plugins.share.clipboard.as_ref().expect("wired");
        assert!(Arc::ptr_eq(clipboard, &state.plugins.clipboard));
    }

    #[tokio::test]
    async fn test_incoming_text_goes_on_the_clipboard_and_pops_up() {
        use crate::plugins::{desktop_popup::registry_with, ClipboardPlugin};
        struct Clipboard {
            works: bool,
            text: std::sync::Mutex<String>,
        }
        #[async_trait::async_trait]
        impl crate::plugins::clipboard::ClipboardBackend for Clipboard {
            async fn read(
                &self,
            ) -> crate::utils::errors::Result<Option<crate::plugins::clipboard::Copied>>
            {
                Ok(None)
            }
            fn name(&self) -> &str {
                "fake"
            }
            fn set(&self, content: &str) -> Result<()> {
                if !self.works {
                    return Err(crate::Error::ConnectionError("no clipboard".to_string()));
                }
                *self.text.lock().expect("lock") = content.to_string();
                Ok(())
            }
            fn set_file(&self, _: &std::path::Path) -> crate::utils::errors::Result<()> {
                Ok(())
            }

            fn spawn_watcher(
                &self,
                _tx: tokio::sync::mpsc::UnboundedSender<crate::plugins::clipboard::Copied>,
            ) -> Result<()> {
                Ok(())
            }
        }
        for (works, summary) in [
            (true, "Text from My phone, on the clipboard"),
            (false, "Text from My phone"),
        ] {
            let dir = tempfile::TempDir::new().expect("tempdir");
            let events = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
            let text = std::sync::Mutex::default();
            let desktop = Arc::new(Clipboard { works, text });
            let clipboard = Arc::new(ClipboardPlugin::new(events));
            clipboard.set_backend(desktop.clone());
            let plugin = SharePlugin::new()
                .with_download_dir(dir.path().to_path_buf())
                .with_clipboard(clipboard);
            plugin
                .receiver
                .popups
                .enable(registry_with("phone-1", "My phone").await);

            plugin
                .handle_packet("phone-1", wire_packet(WIRE_SHARE_TEXT))
                .await
                .expect("handled");

            let text = "remember the milk".to_string();
            if works {
                assert_eq!(*desktop.text.lock().expect("lock"), text);
            }
            let shown = || plugin.receiver.popups.shown.lock().expect("lock").clone();
            crate::plugins::desktop_popup::fake::until(|| !shown().is_empty()).await;
            assert_eq!(shown(), [(summary.to_string(), text)]);
        }
    }

    #[tokio::test]
    async fn test_incoming_text_broadcasts_share_text_event() {
        let dir = tempfile::TempDir::new().expect("Value expected to be present");
        let events = Arc::new(crate::plugins::PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = events.subscribe();
        let plugin = SharePlugin::new()
            .with_download_dir(dir.path().to_path_buf())
            .with_events(events);

        plugin
            .handle_packet("phone-1", wire_packet(WIRE_SHARE_TEXT))
            .await
            .expect("handling must not error");

        match rx.try_recv().expect("an event must have been broadcast") {
            crate::plugins::PluginEvent::ShareText {
                device_id,
                text,
                path,
            } => {
                assert_eq!(device_id, "phone-1");
                assert_eq!(text, "remember the milk");
                assert!(path.ends_with(".txt"), "{path}");
            }
            other => panic!("Wrong event type: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_incoming_text_appears_in_received_files() {
        let dir = tempfile::TempDir::new().expect("Value expected to be present");
        let plugin = SharePlugin::new().with_download_dir(dir.path().to_path_buf());

        plugin
            .handle_packet("phone-1", wire_packet(WIRE_SHARE_TEXT))
            .await
            .expect("handling must not error");

        let files = plugin.received_files().await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].device_id, "phone-1");
        assert_eq!(files[0].size, "remember the milk".len() as u64);
    }

    #[tokio::test]
    async fn test_incoming_text_over_cap_is_refused() {
        let dir = tempfile::TempDir::new().expect("Value expected to be present");
        let plugin = SharePlugin::new().with_download_dir(dir.path().to_path_buf());
        let oversized = "x".repeat(MAX_SHARE_TEXT_BYTES + 1);
        let packet = Packet::new(
            "kdeconnect.share.request".to_string(),
            serde_json::json!({ "text": oversized }),
        );

        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("handling must not error");

        assert!(
            std::fs::read_dir(dir.path())
                .map(|mut d| d.next().is_none())
                .unwrap_or(true),
            "an over-cap text share must write nothing"
        );
    }

    #[tokio::test]
    async fn test_two_text_shares_do_not_clobber() {
        let dir = tempfile::TempDir::new().expect("Value expected to be present");
        let plugin = SharePlugin::new().with_download_dir(dir.path().to_path_buf());

        for _ in 0..2 {
            plugin
                .handle_packet("phone-1", wire_packet(WIRE_SHARE_TEXT))
                .await
                .expect("handling must not error");
        }

        let count = std::fs::read_dir(dir.path())
            .expect("download dir exists")
            .filter_map(|e| e.ok())
            .count();
        assert_eq!(count, 2, "each text share gets its own file");
    }

    /// A real `kdeconnect.share.request` carrying a URL. Body shape from
    /// kdeconnect-kde shareplugin.cpp:282 (`shareUrl` on a non-local URL)
    /// and Android SharePlugin.java:340 (the `isUrl` branch of `share`).
    const WIRE_SHARE_URL: &str = r#"{"id":1754179200001,"type":"kdeconnect.share.request","body":{"url":"https://kde.org/"}}"#;

    /// Records what it was asked to open instead of spawning anything.
    struct RecordingOpener {
        opened: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl UrlOpener for RecordingOpener {
        async fn open(&self, url: &str) -> bool {
            self.opened
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(url.to_string());
            true
        }
    }

    #[test]
    fn test_allowed_url_scheme_accepts_web_and_contact_schemes() {
        assert_eq!(
            allowed_url_scheme("https://kde.org/"),
            Some("https".to_string())
        );
        assert_eq!(
            allowed_url_scheme("HTTP://Example.COM/x"),
            Some("http".to_string())
        );
        assert_eq!(
            allowed_url_scheme("mailto:someone@example.com"),
            Some("mailto".to_string())
        );
        assert_eq!(allowed_url_scheme("tel:+15551234"), Some("tel".to_string()));
    }

    #[test]
    fn test_allowed_url_scheme_rejects_dangerous_and_malformed() {
        assert_eq!(allowed_url_scheme("file:///etc/passwd"), None);
        assert_eq!(allowed_url_scheme("javascript:alert(1)"), None);
        assert_eq!(allowed_url_scheme("ssh://box/"), None);
        assert_eq!(allowed_url_scheme("kde.org"), None);
        assert_eq!(allowed_url_scheme(""), None);
        assert_eq!(allowed_url_scheme("https:"), None);
        assert_eq!(allowed_url_scheme("1http://x/"), None);
        assert_eq!(allowed_url_scheme("https://kde.org/\nfile:///etc"), None);
    }

    #[tokio::test]
    async fn test_incoming_url_is_opened_and_broadcast() {
        let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
        let events = Arc::new(crate::plugins::PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = events.subscribe();
        let plugin = SharePlugin::new()
            .with_events(events)
            .with_url_opener(Arc::new(RecordingOpener {
                opened: opened.clone(),
            }));

        plugin
            .handle_packet("phone-1", wire_packet(WIRE_SHARE_URL))
            .await
            .expect("handling must not error");

        assert_eq!(
            opened.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
            &["https://kde.org/".to_string()]
        );
        match rx.try_recv().expect("an event must have been broadcast") {
            crate::plugins::PluginEvent::ShareUrl {
                device_id,
                url,
                opened,
            } => {
                assert_eq!(device_id, "phone-1");
                assert_eq!(url, "https://kde.org/");
                assert!(opened);
            }
            other => panic!("Wrong event type: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_incoming_rejected_url_is_not_opened_but_is_surfaced() {
        let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
        let events = Arc::new(crate::plugins::PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = events.subscribe();
        let plugin = SharePlugin::new()
            .with_events(events)
            .with_url_opener(Arc::new(RecordingOpener {
                opened: opened.clone(),
            }));
        let packet = Packet::new(
            "kdeconnect.share.request".to_string(),
            serde_json::json!({ "url": "file:///etc/passwd" }),
        );

        plugin
            .handle_packet("phone-1", packet)
            .await
            .expect("handling must not error");

        assert!(
            opened.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "a rejected scheme must never reach the opener"
        );
        match rx.try_recv().expect("the rejection is still surfaced") {
            crate::plugins::PluginEvent::ShareUrl { url, opened, .. } => {
                assert_eq!(url, "file:///etc/passwd");
                assert!(!opened, "opened must report the truth");
            }
            other => panic!("Wrong event type: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_url_share_writes_no_file() {
        let dir = tempfile::TempDir::new().expect("Value expected to be present");
        let plugin = SharePlugin::new()
            .with_download_dir(dir.path().to_path_buf())
            .with_url_opener(Arc::new(RecordingOpener {
                opened: Arc::new(std::sync::Mutex::new(Vec::new())),
            }));

        plugin
            .handle_packet("phone-1", wire_packet(WIRE_SHARE_URL))
            .await
            .expect("handling must not error");

        assert!(
            std::fs::read_dir(dir.path())
                .map(|mut d| d.next().is_none())
                .unwrap_or(true),
            "kde opens a shared URL and stages nothing (shareplugin.cpp:232-235)"
        );
    }

    #[test]
    fn test_parse_batch_totals_reads_both_keys() {
        let body = serde_json::json!({ "numberOfFiles": 3, "totalPayloadSize": 123456u64 });
        assert_eq!(
            parse_batch_totals(&body),
            Some(BatchTotals {
                number_of_files: 3,
                total_payload_size: 123_456,
                rejected: false
            })
        );
    }

    #[test]
    fn test_parse_batch_totals_tolerates_one_key_missing() {
        assert_eq!(
            parse_batch_totals(&serde_json::json!({ "numberOfFiles": 2 })),
            Some(BatchTotals {
                number_of_files: 2,
                total_payload_size: 0,
                rejected: false
            })
        );
        assert_eq!(
            parse_batch_totals(&serde_json::json!({ "totalPayloadSize": 99u64 })),
            Some(BatchTotals {
                number_of_files: 0,
                total_payload_size: 99,
                rejected: false
            })
        );
    }

    #[test]
    fn test_parse_batch_totals_absent_is_none() {
        assert_eq!(
            parse_batch_totals(&serde_json::json!({ "filename": "a.jpg" })),
            None
        );
    }

    /// A `numberOfFiles` the peer sent that does not fit in u32 used to
    /// become 0 without a word. The parse reports the rejection so the
    /// caller can say so; the value itself still reads as 0.
    #[test]
    fn test_parse_batch_totals_reports_a_value_that_did_not_fit() {
        let totals =
            parse_batch_totals(&serde_json::json!({ "numberOfFiles": u32::MAX as u64 + 1 }))
                .expect("a present total must parse");
        assert!(totals.rejected, "an out-of-range total must be flagged");
        assert_eq!(totals.number_of_files, 0, "the default stays 0");
    }

    /// A present total that is not an unsigned integer (negative, a float,
    /// a string) is flagged too, not read as absent.
    #[test]
    fn test_parse_batch_totals_flags_a_value_of_the_wrong_type() {
        for body in [
            serde_json::json!({ "numberOfFiles": -1 }),
            serde_json::json!({ "numberOfFiles": "3", "totalPayloadSize": 10 }),
            serde_json::json!({ "numberOfFiles": 2, "totalPayloadSize": 1.5 }),
        ] {
            let totals = parse_batch_totals(&body).expect("a present total must parse");
            assert!(totals.rejected, "{body} must be flagged");
        }
    }

    /// A total that fits is not flagged.
    #[test]
    fn test_parse_batch_totals_does_not_flag_a_value_that_fits() {
        let totals = parse_batch_totals(&serde_json::json!({ "numberOfFiles": 3u64 }))
            .expect("a present total must parse");
        assert!(!totals.rejected, "a fitting total must not be flagged");
    }

    /// The rejection has to reach the log: the daemon's operator is the
    /// only one who can tell the phone to stop sending nonsense.
    #[tokio::test]
    async fn test_batch_totals_out_of_range_is_reported() {
        let plugin = SharePlugin::new();
        let packet = Packet::new(
            "kdeconnect.share.request.update".to_string(),
            serde_json::json!({
                "numberOfFiles": u32::MAX as u64 + 1,
                "totalPayloadSize": 123456u64,
            }),
        );
        let lines = capture_logs_async(move || async move {
            plugin
                .handle_packet("phone-1", packet)
                .await
                .expect("handling must not error");
        })
        .await;
        assert!(
            has_event(&lines, "share_batch_totals_invalid"),
            "an out-of-range total must be reported: {lines:?}"
        );
    }

    #[tokio::test]
    async fn test_update_capability_is_incoming_only() {
        let plugin = SharePlugin::new();
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.share.request.update".to_string()));
        assert!(!plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.share.request.update".to_string()));
    }

    /// Hostile-peer scenario: the peer completes a real link, announces a
    /// file (payloadSize + a `{port}`-only payloadTransferInfo), then never
    /// listens on the payload port. The receive must fail well inside the
    /// designed connect timeout (loopback refuses instantly), the error must
    /// be contained (no panic, no partial file, no recorded file), and the
    /// main link must carry traffic afterwards. The plugin is driven with
    /// the packet exactly as the router would deliver it.
    #[tokio::test]
    async fn test_payload_announced_but_port_never_opens() {
        use crate::protocol::connection::tls;
        use crate::protocol::crypto::CertificateManager;
        use crate::protocol::packet::PacketSerializer;
        use crate::protocol::types::Identity;
        use crate::protocol::ConnectionManager;
        use tokio::io::AsyncWriteExt;

        const DAEMON_ID: &str = "share-daemon-aaaaaaaaaaaaaaaaaaaa";
        const PEER_ID: &str = "share-peer-aaaaaaaaaaaaaaaaaaaaaaa";

        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let cert_manager = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
        cert_manager.init().expect("Value expected to be present");
        let cm = Arc::new(ConnectionManager::new(cert_manager.clone()).expect("cm"));
        cm.set_device_identity(DAEMON_ID, "Us");

        let peer_temp = tempfile::TempDir::new().expect("Value expected to be present");
        let peer_certs = Arc::new(CertificateManager::new(peer_temp.path().to_path_buf()));
        peer_certs.init().expect("Value expected to be present");
        peer_certs
            .ensure_own_certificate(PEER_ID, "Peer")
            .expect("Value expected to be present");

        // The scripted peer dials over real loopback through accept_incoming.
        let listener = Arc::new(
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("Value expected to be present"),
        );
        let addr = listener.local_addr().expect("Value expected to be present");
        let accept_cm = cm.clone();
        let accept_listener = listener.clone();
        let accept = tokio::spawn(async move {
            let (stream, _) = accept_listener
                .accept()
                .await
                .expect("Value expected to be present");
            accept_cm.accept_incoming(stream).await
        });
        let peer_identity = Identity::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            vec![],
            vec![],
        );
        let identity_bytes = PacketSerializer::serialize(
            &peer_identity
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .expect("Value expected to be present");
        let mut tcp = tokio::net::TcpStream::connect(addr)
            .await
            .expect("Value expected to be present");
        tcp.write_all(&identity_bytes)
            .await
            .expect("Value expected to be present");
        tcp.flush().await.expect("Value expected to be present");
        let (mut peer, _) = tls::tls_accept(peer_certs, None, tcp)
            .await
            .expect("Value expected to be present");
        let (device_id, _identity, generation) = accept
            .await
            .expect("Value expected to be present")
            .expect("dial must succeed");

        // A port bound but never listened on: a connect to it is refused,
        // and no other process can take the port while the socket is held.
        // (Binding a listener and dropping it freed the port for anyone.)
        let dead_socket = tokio::net::TcpSocket::new_v4().expect("socket");
        dead_socket
            .bind("127.0.0.1:0".parse().expect("addr"))
            .expect("bind the dead port");
        let dead_port = dead_socket.local_addr().expect("dead port").port();

        let download_dir = temp.path().join("downloads");
        std::fs::create_dir_all(&download_dir).expect("Value expected to be present");
        let plugin = SharePlugin::new()
            .with_download_dir(download_dir.clone())
            .with_cert_manager(cert_manager)
            .with_connection_manager(cm.clone());

        // The hostile announcement: payloadSize + `{port}`-only transfer
        // info (the ip falls back to the live link's peer address — the
        // production resolve_transfer_info path).
        let announcement = Packet::new(
            "kdeconnect.share.request".to_string(),
            serde_json::json!({"filename": "evil.bin"}),
        )
        .with_payload_size(4096)
        .with_payload_transfer_info(serde_json::json!({"port": dead_port}));
        let wire =
            PacketSerializer::serialize(&announcement).expect("Value expected to be present");
        peer.write_all(&wire)
            .await
            .expect("Value expected to be present");
        peer.flush().await.expect("Value expected to be present");
        let received = cm
            .recv_packet_current(&device_id, generation)
            .await
            .expect("the announcement must arrive on the link");
        assert_eq!(received.packet_type, "kdeconnect.share.request");

        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            plugin
                .handle_packet(&device_id, received)
                .await
                .expect("handling the announcement must not error");

            // Over once its cleanup is done as well.
            crate::plugins::desktop_popup::fake::until(|| {
                plugin.transfers().all()[0].state == TransferState::Failed
            })
            .await;
        })
        .await;
        // The receive did run and fail: otherwise the permits were free
        // all along and the checks below would prove nothing.
        assert!(
            crate::utils::log_capture::has_event(&lines, "file_receive_failed"),
            "the receive must have run and failed: {lines:?}"
        );
        let entries = std::fs::read_dir(&download_dir)
            .expect("Value expected to be present")
            .count();
        assert_eq!(entries, 0, "no partial payload file may survive");
        assert!(
            plugin.received_files().await.is_empty(),
            "a failed transfer must not be recorded as received"
        );

        // The main link is unaffected: traffic still flows.
        let ping =
            PacketSerializer::serialize(&Packet::ping()).expect("Value expected to be present");
        peer.write_all(&ping)
            .await
            .expect("Value expected to be present");
        peer.flush().await.expect("Value expected to be present");
        let packet = cm
            .recv_packet_current(&device_id, generation)
            .await
            .expect("the main link must survive the failed transfer");
        assert_eq!(packet.packet_type, "kdeconnect.ping");
        assert!(cm.is_connected(&device_id).await);
    }
}
