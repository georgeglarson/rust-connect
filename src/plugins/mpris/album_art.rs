//! The pictures of what plays on the devices
//!
//! Single Responsibility: ask a device once for the picture its player names
//! (mprisremoteplugin.cpp:102-109), and keep the last ones as files that the
//! desktop can show.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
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

/// Pictures of one device on their way at once.
const MAX_AT_ONCE: usize = 4;

/// So often one is asked for, if it does not get here.
const MAX_ASKED: u8 = 3;

/// A device says nothing if what it is asked for is over already. After
/// so long it is asked again, once it names the picture again.
const UNANSWERED: Duration = Duration::from_secs(10);

enum State {
    Asked(Instant),
    Coming,
    /// It was lost on the way.
    Lost,
    /// What came is no picture.
    Refused,
    Here(PathBuf),
}

struct Art {
    /// What the device calls it.
    url: String,
    asked: u8,
    state: State,
}

/// What a device has.
#[derive(Default)]
struct Arts {
    list: Vec<Art>,
    /// Ends what is on its way when they go.
    gone: CancellationToken,
}

impl Arts {
    fn find(&mut self, url: &str) -> Option<&mut Art> {
        self.list.iter_mut().find(|art| art.url == url)
    }
}

impl Drop for Arts {
    fn drop(&mut self) {
        self.gone.cancel();
    }
}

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

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arts>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What asks the device for the picture `url`, if it is not here.
    pub(super) fn ask(&self, device_id: &str, player: &str, url: &str) -> Option<Packet> {
        self.folder.as_ref()?;
        if url.is_empty() {
            return None;
        }
        let mut kept = self.lock();
        let kept = kept.entry(device_id.to_string()).or_default();
        let state = State::Asked(Instant::now());
        if let Some(known) = kept.find(url) {
            let missing = match known.state {
                State::Asked(at) => at.elapsed() >= UNANSWERED,
                State::Lost => true,
                State::Coming | State::Refused | State::Here(_) => false,
            };
            if !missing || known.asked >= MAX_ASKED {
                return None;
            }
            known.asked += 1;
            known.state = state;
        } else {
            if kept.list.len() >= MAX_KEPT {
                let coming = |art: &Art| matches!(art.state, State::Coming);
                let first = kept.list.iter().position(|art| !coming(art))?;
                if let State::Here(file) = kept.list.remove(first).state {
                    let _ = std::fs::remove_file(file);
                }
            }
            kept.list.push(Art {
                url: url.to_string(),
                asked: 1,
                state,
            });
        }
        Some(Packet::new(
            "kdeconnect.mpris.request".to_string(),
            serde_json::json!({ "player": player, "albumArtUrl": url }),
        ))
    }

    pub(super) fn file(&self, device_id: &str, url: &str) -> Option<PathBuf> {
        match &self.lock().get_mut(device_id)?.find(url)?.state {
            State::Here(file) => Some(file.clone()),
            _ => None,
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
        let Some(gone) = self.comes(device_id, &url) else {
            return;
        };
        let (art, device_id) = (self.clone(), device_id.to_string());
        tokio::spawn(async move {
            let error = tokio::select! {
                () = gone.cancelled() => return,
                done = art.fetch(&connections, &device_id, &url, packet) => match done {
                    Ok(()) => return fetched(),
                    Err(error) => error,
                },
            };
            debug!(
                device_id = %device_id,
                error = %error,
                event = "mpris_album_art_failed",
                "Could not fetch the picture of what plays"
            );
            let state = match error {
                Error::InvalidRequest(_) => State::Refused,
                _ => State::Lost,
            };
            art.came(&device_id, &url, state);
        });
    }

    /// Whether to fetch it, and until when: it was asked for, and is not on
    /// its way yet.
    fn comes(&self, device_id: &str, url: &str) -> Option<CancellationToken> {
        let mut kept = self.lock();
        let kept = kept.get_mut(device_id)?;
        let coming = |art: &&Art| matches!(art.state, State::Coming);
        if kept.list.iter().filter(coming).count() >= MAX_AT_ONCE {
            return None;
        }
        let art = kept.find(url)?;
        if !matches!(art.state, State::Asked(_)) {
            return None;
        }
        art.state = State::Coming;
        Some(kept.gone.clone())
    }

    /// Whether it is still waited for.
    fn came(&self, device_id: &str, url: &str, state: State) -> bool {
        let mut kept = self.lock();
        let art = kept.get_mut(device_id).and_then(|kept| kept.find(url));
        let Some(art) = art.filter(|art| matches!(art.state, State::Coming)) else {
            return false;
        };
        art.state = state;
        true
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
                let kept = self.came(device_id, url, State::Here(file.clone()));
                if !kept {
                    let _ = std::fs::remove_file(file);
                }
                kept
            }
            None => {
                let _ = std::fs::remove_file(&arrived);
                false
            }
        };
        if !kept {
            return Err(refused("no picture, or nobody wants it any more"));
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn art() -> (AlbumArt, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (AlbumArt::in_folder(dir.path().join("art")), dir)
    }

    #[tokio::test(start_paused = true)]
    async fn one_that_does_not_get_here_is_asked_for_again_but_not_for_ever() {
        let (art, _dir) = art();
        let asks = |url| art.ask("phone", "Music", url).is_some();
        assert!(asks("unanswered") && !asks("unanswered"));
        for again in [true, true, false] {
            tokio::time::advance(UNANSWERED).await;
            assert_eq!(asks("unanswered"), again);
        }
        assert!(asks("sent"));
        for (state, again) in [(State::Lost, true), (State::Refused, false)] {
            assert!(art.comes("phone", "sent").is_some());
            assert!(art.came("phone", "sent", state));
            assert_eq!(asks("sent"), again);
        }
    }

    #[test]
    fn each_is_fetched_once_and_not_all_at_the_same_time() {
        let (art, _dir) = art();
        let ask = |n: usize| art.ask("phone", "Music", &n.to_string());
        let comes = |n: usize| art.comes("phone", &n.to_string());
        for n in 0..=MAX_AT_ONCE {
            ask(n).unwrap();
        }
        let gone = comes(0).unwrap();
        assert!(comes(0).is_none(), "it is on its way");
        assert_eq!((1..=MAX_AT_ONCE).filter_map(comes).count(), MAX_AT_ONCE - 1);
        // Those on their way are not given up for later ones.
        for n in 0..2 * MAX_KEPT {
            ask(100 + n);
        }
        assert!(comes(2 * MAX_KEPT + 99).is_none());
        assert!(art.came("phone", "0", State::Here("/nowhere".into())));
        assert!(comes(2 * MAX_KEPT + 99).is_some());

        assert!(!gone.is_cancelled());
        art.forget("phone");
        assert!(gone.is_cancelled());
        assert!(!art.came("phone", "1", State::Lost));
    }
}
