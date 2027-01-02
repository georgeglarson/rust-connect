//! The files of messages
//!
//! Single Responsibility: fetch a picture, recording or other file of a
//! message from the phone, and keep the last ones looked at.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::protocol::payload_transfer::{PayloadTransferInfo, Watch};
use crate::protocol::types::{Packet, PayloadSize};
use crate::protocol::ConnectionManager;
use crate::utils::errors::{Error, Result};
use crate::utils::kept_files::{file_name, make_private_folder};

pub(super) const REQUEST_PACKET: &str = "kdeconnect.sms.request_attachment";
pub(super) const FILE_PACKET: &str = "kdeconnect.sms.attachment_file";

/// A phone that no longer has the file says nothing, or sends an empty one.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// What the files of one device may take; the ones fetched first go first.
const MAX_KEPT_BYTES: u64 = if cfg!(test) { 1000 } else { 500 * 1024 * 1024 };

/// A file of a message, as the message names it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Wanted {
    part_id: i64,
    name: String,
    mime_type: String,
}

impl Wanted {
    pub(super) fn from_message(part: &Value) -> Option<Self> {
        let text = |key: &str| Some(part.get(key)?.as_str()?.to_string());
        Some(Self {
            part_id: part_id(part)?,
            name: text("unique_identifier")?,
            mime_type: text("mime_type").unwrap_or_default(),
        })
    }

    pub(super) fn is_part(&self, part_id: i64) -> bool {
        self.part_id == part_id
    }

    /// What it is called here: two parts can have the same name.
    fn file_name(&self) -> String {
        file_name(&format!("{}-{}", self.part_id, self.name))
    }
}

/// Android sends a number; some versions of the database hold text.
pub(crate) fn part_id(part: &Value) -> Option<i64> {
    let id = part.get("part_id")?;
    id.as_i64().or_else(|| id.as_str()?.parse().ok())
}

/// A file of a message that is on this computer.
#[derive(Debug)]
pub struct Attachment {
    pub path: PathBuf,
    pub name: String,
    pub mime_type: String,
}

/// Who waits for which file: one at a time of each device, because the
/// answer names the file but not its message.
type Waiting = HashMap<String, (String, oneshot::Sender<Packet>)>;

#[derive(Default)]
pub(super) struct Attachments {
    folder: Option<PathBuf>,
    connections: Option<Arc<ConnectionManager>>,
    waiting: Mutex<Waiting>,
    /// Held by whoever fetches, by device.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Attachments {
    /// The same folder as the conversations: the files go with them.
    pub(super) fn with_folder(mut self, folder: PathBuf) -> Self {
        self.folder = Some(folder);
        self
    }

    pub(super) fn with_connection_manager(mut self, connections: Arc<ConnectionManager>) -> Self {
        self.connections = Some(connections);
        self
    }

    #[cfg(test)]
    pub(super) fn connections(&self) -> Option<Arc<ConnectionManager>> {
        self.connections.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) async fn get(&self, device_id: &str, wanted: Wanted) -> Result<Attachment> {
        let (Some(root), Some(connections)) = (&self.folder, &self.connections) else {
            return Err(unavailable("There is no folder for the files of messages."));
        };
        let folder = root.join(file_name(device_id)).join("files");
        let path = folder.join(wanted.file_name());
        if !path.is_file() {
            let turn = {
                let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
                turns.entry(device_id.to_string()).or_default().clone()
            };
            let _turn = turn.lock().await;
            // Somebody else may have wanted the same one.
            if !path.is_file() {
                make_private_folder(&folder)?;
                self.fetch(connections, device_id, &wanted, &path).await?;
                forget_oldest(&folder, &path);
            }
        }
        Ok(Attachment {
            path,
            name: wanted.name,
            mime_type: wanted.mime_type,
        })
    }

    async fn fetch(
        &self,
        connections: &ConnectionManager,
        device_id: &str,
        wanted: &Wanted,
        path: &Path,
    ) -> Result<()> {
        let (tell, told) = oneshot::channel();
        let waiting = (wanted.name.clone(), tell);
        self.lock().insert(device_id.to_string(), waiting);
        let request = Packet::new(
            REQUEST_PACKET.to_string(),
            serde_json::json!({
                "part_id": wanted.part_id,
                "unique_identifier": wanted.name,
            }),
        );
        connections
            .send_packet(&device_id.to_string(), &request)
            .await?;
        let offer = tokio::time::timeout(ANSWER_TIMEOUT, told)
            .await
            .map_err(|_| unavailable("The device did not send the file."))?
            .map_err(|_| unavailable("The device left before it sent the file."))?;

        let (Some(size), Some(info)) = (offer.payload_size, offer.payload_transfer_info) else {
            return Err(unavailable("The device no longer has the file."));
        };
        if size == PayloadSize::Known(0) {
            return Err(unavailable("The device no longer has the file."));
        }
        let too_large = || unavailable("The file is too large to keep here.");
        if size.known().is_some_and(|size| size > MAX_KEPT_BYTES) {
            return Err(too_large());
        }
        let info: PayloadTransferInfo = PayloadTransferInfo::announced(info)?;
        let cancel = CancellationToken::new();
        let watch = stopping_past(MAX_KEPT_BYTES, &cancel);
        let transfer = connections.transfer(device_id).await.with_watch(watch);
        // Under another name until it is complete. One that is there was
        // left by somebody who stopped waiting.
        let mut partial = path.as_os_str().to_owned();
        partial.push(".part");
        let partial = PathBuf::from(partial);
        let _ = tokio::fs::remove_file(&partial).await;
        let received = transfer.receive_file_unique(&info, size, &partial).await;
        if cancel.is_cancelled() {
            // It may have been through already.
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(too_large());
        }
        let (received, _) = received?;
        if received == 0 {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(unavailable("The device no longer has the file."));
        }
        tokio::fs::rename(&partial, path).await?;
        Ok(())
    }

    /// The phone has sent a file. One that nobody waits for is not fetched.
    pub(super) fn arrives(&self, device_id: &str, packet: Packet) {
        let name = packet.body.get("filename").and_then(Value::as_str);
        let mut waiting = self.lock();
        let is_wanted = |(wanted, _): &(String, _)| Some(wanted.as_str()) == name;
        if !waiting.get(device_id).is_some_and(is_wanted) {
            return;
        }
        if let Some((_, tell)) = waiting.remove(device_id) {
            // They may have stopped waiting.
            let _ = tell.send(packet);
        }
    }

    /// The files of a conversation that is forgotten, if they are here.
    /// Where they are kept.
    pub(super) fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    pub(super) fn forget(&self, device_id: &str, files: impl Iterator<Item = Wanted>) {
        forget_in(self.folder(), device_id, files);
    }

    pub(super) fn call_off(&self, device_id: &str) {
        self.lock().remove(device_id);
    }
}

pub(super) fn forget_in(root: Option<&Path>, device_id: &str, files: impl Iterator<Item = Wanted>) {
    let Some(root) = root else { return };
    let folder = root.join(file_name(device_id)).join("files");
    for file in files {
        let _ = std::fs::remove_file(folder.join(file.file_name()));
    }
}

/// Ends a transfer that does not say how much it is, once it is too much.
fn stopping_past(limit: u64, cancel: &CancellationToken) -> Watch {
    let (total, stop) = (AtomicU64::new(0), cancel.clone());
    Watch {
        moved: Some(Arc::new(move |bytes| {
            if total.fetch_add(bytes, Ordering::Relaxed) + bytes > limit {
                stop.cancel();
            }
        })),
        cancel: cancel.clone(),
    }
}

fn unavailable(why: &str) -> Error {
    Error::ServiceUnavailable(why.to_string())
}

/// Keep the files of a device below their limit; `newest` stays.
fn forget_oldest(folder: &Path, newest: &Path) {
    forget_oldest_over(folder, newest, MAX_KEPT_BYTES);
}

fn forget_oldest_over(folder: &Path, newest: &Path, limit: u64) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let meta = entry.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), entry.path()))
        })
        .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        if path != newest && std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_files_fetched_first_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, age: u64| {
            let path = dir.path().join(name);
            std::fs::write(&path, [0; 10]).unwrap();
            let then = std::time::SystemTime::now() - Duration::from_secs(age);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(then).unwrap();
            path
        };
        // The newest by its place in line, whatever its date says.
        let newest = file("newest", 90);
        let (old, recent) = (file("old", 60), file("recent", 30));
        forget_oldest_over(dir.path(), &newest, 30);
        assert!(old.exists());
        forget_oldest_over(dir.path(), &newest, 20);
        assert!(newest.exists() && !old.exists() && recent.exists());
    }
}
