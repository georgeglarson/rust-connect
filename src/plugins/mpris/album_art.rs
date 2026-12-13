//! The pictures of what plays on the devices
//!
//! Single Responsibility: ask a device once for the picture its player names
//! (mprisremoteplugin.cpp:102-109), and keep the last ones as files that the
//! desktop can show.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use tracing::debug;

use crate::protocol::payload_transfer::{PayloadTransfer, PayloadTransferInfo};
use crate::protocol::types::{Packet, PayloadSize};
use crate::protocol::ConnectionManager;
use crate::utils::errors::{Error, Result};
use crate::utils::kept_files::{file_name, make_private_folder};

/// As much as KDE Connect takes (albumart_cache.cpp:20).
const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Pictures kept of one device; the one asked for first goes first.
const MAX_KEPT: usize = 40;

enum Art {
    /// Asked for, and not here: not asked again.
    Asked,
    Here(PathBuf),
}

/// What a device has, with what it calls each.
type Arts = Vec<(String, Art)>;

/// Cheap to clone; all clones are the same pictures.
#[derive(Clone, Default)]
pub(super) struct AlbumArt {
    /// None: no pictures.
    folder: Option<PathBuf>,
    /// By device.
    kept: Arc<Mutex<HashMap<String, Arts>>>,
}

impl AlbumArt {
    /// Empties `folder`: what the last run left is for nobody.
    pub(super) fn in_folder(folder: PathBuf) -> Self {
        let _ = std::fs::remove_dir_all(&folder);
        Self {
            folder: Some(folder),
            kept: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<(String, Art)>>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What asks the device for the picture `url`, if it is not here.
    pub(super) fn ask(&self, device_id: &str, player: &str, url: &str) -> Option<Packet> {
        self.folder.as_ref()?;
        let mut kept = self.lock();
        let kept = kept.entry(device_id.to_string()).or_default();
        if url.is_empty() || kept.iter().any(|(known, _)| known == url) {
            return None;
        }
        if kept.len() >= MAX_KEPT {
            if let (_, Art::Here(file)) = kept.remove(0) {
                let _ = std::fs::remove_file(file);
            }
        }
        kept.push((url.to_string(), Art::Asked));
        Some(Packet::new(
            "kdeconnect.mpris.request".to_string(),
            serde_json::json!({ "player": player, "albumArtUrl": url }),
        ))
    }

    pub(super) fn file(&self, device_id: &str, url: &str) -> Option<PathBuf> {
        let kept = self.lock();
        let (_, art) = kept
            .get(device_id)?
            .iter()
            .find(|(known, _)| known == url)?;
        match art {
            Art::Here(file) => Some(file.clone()),
            Art::Asked => None,
        }
    }

    /// The device sends a picture: fetch it if it was asked for, and then
    /// tell `fetched`.
    pub(super) fn arrives(
        &self,
        connections: Arc<ConnectionManager>,
        device_id: &str,
        packet: Packet,
        fetched: impl FnOnce() + Send + 'static,
    ) {
        let url = packet.body.get("albumArtUrl").and_then(Value::as_str);
        let Some(url) = url.map(|url| super::capped_str(url).to_string()) else {
            return;
        };
        let asked = |(known, art): &(String, Art)| *known == url && matches!(art, Art::Asked);
        if !self
            .lock()
            .get(device_id)
            .is_some_and(|k| k.iter().any(asked))
        {
            return;
        }
        let (art, device_id) = (self.clone(), device_id.to_string());
        tokio::spawn(async move {
            match art.fetch(&connections, &device_id, &url, packet).await {
                Ok(()) => fetched(),
                Err(error) => debug!(
                    device_id = %device_id,
                    error = %error,
                    event = "mpris_album_art_failed",
                    "Could not fetch the picture of what plays"
                ),
            }
        });
    }

    async fn fetch(
        &self,
        connections: &ConnectionManager,
        device_id: &str,
        url: &str,
        packet: Packet,
    ) -> Result<()> {
        let refused = |why: &str| Error::InvalidRequest(why.to_string());
        let (Some(size), Some(info), Some(folder)) = (
            packet.payload_size,
            packet.payload_transfer_info,
            &self.folder,
        ) else {
            return Err(refused("no picture came with it"));
        };
        if !matches!(size, PayloadSize::Known(1..=MAX_BYTES)) {
            return Err(refused("not the size of a picture"));
        }
        let folder = folder.join(file_name(device_id));
        make_private_folder(&folder)?;
        let info: PayloadTransferInfo = serde_json::from_value(info)?;
        let peer = connections.get_peer_addr(&device_id.to_string()).await;
        let transfer =
            PayloadTransfer::new(connections.cert_manager.clone(), device_id.to_string())
                .with_link_peer(peer);
        let info = transfer.with_address(info);
        let name = uuid::Uuid::new_v4().simple().to_string();
        let (_, arrived) = transfer
            .receive_file_unique(&info, size, &folder.join(&name))
            .await?;
        let kept = match picture_kind(&arrived) {
            Some(kind) => {
                let file = folder.join(format!("{name}.{kind}"));
                std::fs::rename(&arrived, &file)?;
                self.keep(device_id, url, &file)
            }
            None => false,
        };
        if !kept {
            let _ = std::fs::remove_file(&arrived);
            return Err(refused("no picture, or nobody wants it any more"));
        }
        Ok(())
    }

    /// Whether it is still wanted; if not, the file is gone.
    fn keep(&self, device_id: &str, url: &str, file: &Path) -> bool {
        let mut kept = self.lock();
        let wanted = kept.get_mut(device_id).into_iter().flatten();
        for (known, art) in wanted {
            if known == url && matches!(art, Art::Asked) {
                *art = Art::Here(file.to_path_buf());
                return true;
            }
        }
        let _ = std::fs::remove_file(file);
        false
    }

    pub(super) fn forget(&self, device_id: &str) {
        self.lock().remove(device_id);
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir_all(folder.join(file_name(device_id)));
        }
    }
}

/// What ends the name of a picture a browser and the desktop can show.
fn picture_kind(file: &Path) -> Option<&'static str> {
    use std::io::Read;
    let mut start = Vec::new();
    let file = std::fs::File::open(file).ok()?;
    file.take(64).read_to_end(&mut start).ok()?;
    match image::guess_format(&start).ok()? {
        image::ImageFormat::Png => Some("png"),
        image::ImageFormat::Jpeg => Some("jpg"),
        image::ImageFormat::WebP => Some("webp"),
        image::ImageFormat::Gif => Some("gif"),
        _ => None,
    }
}
