//! Files and pictures that go from clipboard to clipboard
//!
//! Single Responsibility: send what was copied as the payload of a
//! `kdeconnect.clipboard.file` packet, and keep what arrives as one for as
//! long as it may be pasted.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::sync::CancellationToken;

use super::content::Content;
use crate::protocol::payload_transfer::{PayloadTransfer, PayloadTransferInfo, Watch};
use crate::protocol::types::{Packet, PayloadSize};
use crate::protocol::ConnectionManager;
use crate::utils::errors::{Error, Result};
use crate::utils::outside;

pub(super) const PACKET_TYPE: &str = "kdeconnect.clipboard.file";

/// The last ones received stay: one may still be on its way into a program
/// when the next replaces it on the clipboard.
const KEPT: usize = 3;

/// What was copied, ready to be sent.
struct ToSend {
    filename: String,
    size: u64,
    content: Pin<Box<dyn AsyncRead + Send>>,
}

/// Send the file or picture to a device that takes them. Returns when the
/// device has all of it.
pub(super) async fn send(
    connections: &ConnectionManager,
    device_id: &str,
    content: &Content,
    limit: u64,
    cancel: CancellationToken,
) -> Result<()> {
    let file = to_send(content).await?;
    // Upstream takes an empty one for a packet that lost its file.
    if file.size == 0 {
        return Err(Error::InvalidRequest(format!("{} is empty", file.filename)));
    }
    if file.size > limit {
        return Err(Error::InvalidRequest(format!(
            "{} is larger than the {} MB set for this device's clipboard",
            file.filename,
            limit / MB
        )));
    }
    let packet = Packet::new(
        PACKET_TYPE.to_string(),
        serde_json::json!({ "filename": file.filename }),
    );
    let watch = Watch {
        cancel,
        ..Watch::default()
    };
    connections
        .send_packet_with_payload(
            super::PLUGIN_NAME,
            device_id,
            packet,
            file.size,
            file.content,
            watch,
        )
        .await
}

pub(super) const MB: u64 = 1024 * 1024;

async fn to_send(content: &Content) -> Result<ToSend> {
    let filename = content
        .filename()
        .ok_or_else(|| Error::InvalidRequest("There is no file on the clipboard".to_string()))?;
    let (size, content): (u64, Pin<Box<dyn AsyncRead + Send>>) = match content {
        Content::File(path) => open(path).await?,
        Content::Picture(picture) => (
            picture.bytes.len() as u64,
            Box::pin(std::io::Cursor::new(picture.bytes.clone())),
        ),
        Content::Text(text) => (
            text.len() as u64,
            Box::pin(std::io::Cursor::new(text.clone().into_bytes())),
        ),
    };
    Ok(ToSend {
        filename,
        size,
        content,
    })
}

async fn open(path: &Path) -> Result<(u64, Pin<Box<dyn AsyncRead + Send>>)> {
    let not_a_file = || Error::FileNotFound(format!("{} is not a file", path.display()));
    match tokio::fs::metadata(path).await {
        // Opening a pipe would wait for its other end.
        Ok(meta) if meta.is_file() => {
            return Ok((meta.len(), Box::pin(tokio::fs::File::open(path).await?)));
        }
        Ok(_) => return Err(not_a_file()),
        Err(e) if !outside::is_wanted() => return Err(e.into()),
        Err(_) => {}
    }
    // The packaged service has a /tmp of its own.
    let asked = outside::command(
        "stat",
        &["-L", "-c", "%s %f", "--"]
            .map(Into::into)
            .into_iter()
            .chain([path.into()])
            .collect::<Vec<_>>(),
    );
    let asked = tokio::process::Command::from(asked)
        .stdin(Stdio::null())
        .output()
        .await?;
    let size = size_of_file(&String::from_utf8_lossy(&asked.stdout)).ok_or_else(not_a_file)?;
    let cat = outside::command("cat", &["--".into(), path.into()]);
    let mut cat = tokio::process::Command::from(cat)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let output = cat.stdout.take().ok_or_else(not_a_file)?;
    Ok((size, Box::pin(Output { output, _cat: cat })))
}

/// From `stat`'s size and raw mode, which no language changes.
fn size_of_file(stat: &str) -> Option<u64> {
    let (size, mode) = stat.trim().split_once(' ')?;
    let mode = u32::from_str_radix(mode, 16).ok()?;
    (mode & 0o170000 == 0o100000).then(|| size.parse().ok())?
}

/// What a program writes; it ends with this.
struct Output {
    output: tokio::process::ChildStdout,
    _cat: tokio::process::Child,
}

impl AsyncRead for Output {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.output).poll_read(cx, buf)
    }
}

/// A file a device has put on its clipboard.
pub(super) struct Offer {
    pub(super) filename: String,
    pub(super) info: PayloadTransferInfo,
    pub(super) size: Option<PayloadSize>,
}

impl Offer {
    /// Whether it is known to be no larger than `limit`.
    pub(super) fn fits(&self, limit: u64) -> bool {
        let size = self.size.and_then(PayloadSize::known);
        size.is_some_and(|size| size <= limit)
    }
}

async fn transfer(connections: &ConnectionManager, device_id: &str) -> PayloadTransfer {
    let peer = connections.get_peer_addr(&device_id.to_string()).await;
    PayloadTransfer::new(connections.cert_manager.clone(), device_id.to_string())
        .with_link_peer(peer)
}

pub(super) async fn refuse(connections: &ConnectionManager, device_id: &str, offer: Offer) {
    let transfer = transfer(connections, device_id).await;
    // It may be gone already, which is as good.
    let _ = transfer.refuse(&transfer.with_address(offer.info)).await;
}

/// Get the file, into a folder of its own below `folder`, so that it keeps
/// its name. Nothing of it is left when it is cancelled or fails.
pub(super) async fn receive(
    connections: &ConnectionManager,
    device_id: &str,
    offer: Offer,
    folder: &Path,
    cancel: CancellationToken,
) -> Result<PathBuf> {
    make_private(folder).await?;
    let own = unique_folder(folder).await?;
    let watch = Watch {
        cancel,
        ..Watch::default()
    };
    let transfer = transfer(connections, device_id).await.with_watch(watch);
    let info = transfer.with_address(offer.info);
    let size = offer.size.unwrap_or(PayloadSize::Known(0));
    let received = transfer
        .receive_file_unique(&info, size, &own.join(&offer.filename))
        .await;
    match received {
        Ok((_, path)) => Ok(path),
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&own).await;
            Err(e)
        }
    }
}

/// Remove a file that arrived, with the folder it has for itself.
pub(super) async fn forget(file: &Path) {
    if let Some(own) = file.parent() {
        let _ = tokio::fs::remove_dir_all(own).await;
    }
}

async fn make_private(folder: &Path) -> Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    Ok(builder.create(folder).await?)
}

/// Named so that later ones sort after earlier ones.
async fn unique_folder(folder: &Path) -> Result<PathBuf> {
    let now = jiff::Timestamp::now().as_nanosecond();
    let own = folder.join(format!("{now:020}"));
    tokio::fs::create_dir(&own).await?;
    Ok(own)
}

/// Remove the files received before `file`, all but the last few. Later ones
/// may still be on their way.
pub(super) async fn forget_before(file: &Path) {
    let Some(own) = file.parent() else { return };
    let Some(folder) = own.parent() else { return };
    let Ok(mut entries) = tokio::fs::read_dir(folder).await else {
        return;
    };
    let mut folders = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        folders.push(entry.path());
    }
    folders.retain(|folder| *folder <= *own);
    folders.sort();
    let old = folders.len().saturating_sub(KEPT);
    for folder in folders.drain(..old) {
        let _ = tokio::fs::remove_dir_all(folder).await;
    }
}

#[cfg(test)]
mod tests {
    use super::size_of_file;

    #[test]
    fn stat_tells_a_files_size() {
        assert_eq!(size_of_file("12 81a4\n"), Some(12));
        assert_eq!(size_of_file("4096 41ed\n"), None, "a folder");
        assert_eq!(size_of_file("0 c1ed\n"), None, "a socket");
        assert_eq!(size_of_file(""), None);
    }
}
