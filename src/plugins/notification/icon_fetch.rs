//! Getting a notification's icon from the device
//!
//! Single Responsibility: fetch an icon while the device goes on talking,
//! each one once, and let go of those that are not needed.
//!
//! Android holds a port open for each icon until it is fetched, or for 10 s.
//! It has about 25 of them (LanLinkProvider.kt `openServerSocketOnFreePort`,
//! from 1739 on), and a notification that finds none free is not sent at all. A
//! phone that connects sends its whole list at once, so the icons are
//! fetched side by side, and one that is here already is turned down and
//! not just left waiting. That helps the next ones; a long list is still
//! faster, and is asked for twice (see `left_behind`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, FutureExt, Shared};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::icons::{IconCache, PART};
use super::{NotificationPlugin, MAX_NOTIFICATION_ICON_BYTES};
use crate::protocol::payload_transfer::{PayloadTransferInfo, Watch};
use crate::protocol::types::{Packet, PayloadSize};
use crate::protocol::ConnectionManager;

pub(super) type Coming = Shared<BoxFuture<'static, Option<PathBuf>>>;

/// The icon of a notification.
#[derive(Clone)]
pub(super) enum Icon {
    /// Or there is none.
    Here(Option<PathBuf>),
    /// Called off when the device goes. Not when it connects again: Android
    /// sends an icon only once (NotificationsPlugin.kt `notificationsIcons`).
    Coming(Coming, CancellationToken),
}

impl Icon {
    /// The file, once it is here.
    pub(super) async fn path(self) -> Option<PathBuf> {
        match self {
            Self::Here(path) => path,
            Self::Coming(coming, _) => coming.await,
        }
    }
}

/// More than a phone has ports. One that offers more is not listened to.
const MOST_AT_ONCE: usize = 64;

struct Transfer {
    coming: Coming,
    cancel: CancellationToken,
}

/// The icons on their way, by device and hash.
#[derive(Clone)]
pub(super) struct Transfers {
    running: Arc<Mutex<HashMap<(String, String), Transfer>>>,
    room: Arc<Semaphore>,
}

impl Default for Transfers {
    fn default() -> Self {
        Self {
            running: Arc::default(),
            room: Arc::new(Semaphore::new(MOST_AT_ONCE)),
        }
    }
}

impl Transfers {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Transfer>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// None of the device's icons is kept that is not here by now.
    pub(super) fn call_off(&self, device_id: &str) {
        self.lock().retain(|(of, _), transfer| {
            let stays = of != device_id;
            if !stays {
                transfer.cancel.cancel();
            }
            stays
        });
    }
}

impl NotificationPlugin {
    /// The icon a notification came with. Must be called for each, so that
    /// none is left waiting on the device.
    pub(super) fn icon(&self, device_id: &str, hash: &str, packet: &Packet) -> Icon {
        if !IconCache::valid_device_component(device_id) || !IconCache::valid_icon_hash(hash) {
            debug!(device_id = %device_id, payload_hash = %hash, "Ignoring invalid notification icon key");
            return Icon::Here(None);
        }
        let offer = self.offer(device_id, packet);
        let path = self.icons.icon_path_unchecked(device_id, hash);
        let key = (device_id.to_string(), hash.to_ascii_lowercase());
        // Held to the end, so that two do not fetch the same one.
        let mut transfers = self.icon_transfers.lock();
        if let Some(transfer) = transfers.get(&key) {
            let coming = transfer.coming.clone();
            self.turn_down(device_id, offer);
            let cancel = transfer.cancel.clone();
            return Icon::Coming(coming, cancel);
        }
        if IconCache::is_regular_icon(&path) {
            self.icons.record(device_id, hash);
            self.turn_down(device_id, offer);
            return Icon::Here(Some(path));
        }
        // Icon transfers don't support the payloadSize=-1 endless-stream
        // sentinel (android's share plugin, which this mirrors, never uses
        // it either) — a stream declines exactly like a missing
        // payloadSize (parity-checklist.md gap 7; out of scope for icons).
        let size = packet.payload_size.and_then(PayloadSize::known);
        let size = size.filter(|size| (1..=MAX_NOTIFICATION_ICON_BYTES).contains(size));
        let Some(size) = size else {
            debug!(device_id = %device_id, "Notification icon without a size within the bound");
            self.turn_down(device_id, offer);
            return Icon::Here(None);
        };
        let Some(offer) = offer else {
            return Icon::Here(None);
        };
        let cancel = CancellationToken::new();
        let (icons, all) = (self.icons.clone(), self.icon_transfers.clone());
        let (own, off) = (key.clone(), cancel.clone());
        let task = tokio::spawn(async move {
            let _place = offer.place;
            let received = receive(&offer.connections, &own.0, &offer.info, size, &path, &off);
            let received = received.await;
            // Held, so that it is wholly before or after a disconnection,
            // which clears the icons.
            let mut all = all.lock();
            if off.is_cancelled() {
                if let Some(part) = received {
                    let _ = std::fs::remove_file(part);
                }
                return None;
            }
            all.remove(&own);
            let part = received?;
            if let Err(error) = std::fs::rename(&part, &path) {
                debug!(device_id = %own.0, error = %error, "Failed to keep a notification icon");
                let _ = std::fs::remove_file(part);
                return None;
            }
            icons.record(&own.0, &own.1);
            Some(path)
        });
        let coming = async move { task.await.ok().flatten() }.boxed().shared();
        let transfer = Transfer {
            coming: coming.clone(),
            cancel: cancel.clone(),
        };
        transfers.insert(key, transfer);
        Icon::Coming(coming, cancel)
    }

    /// What it takes to fetch the icon, if the device offers one.
    fn offer(&self, device_id: &str, packet: &Packet) -> Option<Offer> {
        let announced = packet.payload_transfer_info.clone()?;
        match PayloadTransferInfo::announced(announced) {
            Ok(info) => Some(Offer {
                connections: self.connection_manager.clone()?,
                info,
                place: self.icon_transfers.room.clone().try_acquire_owned().ok()?,
            }),
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "notification_payload_info_invalid",
                    "Notification payload transfer info did not parse; showing it without the icon"
                );
                None
            }
        }
    }

    fn turn_down(&self, device_id: &str, offer: Option<Offer>) {
        let Some(offer) = offer else {
            return;
        };
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            let transfer = offer.connections.transfer(&device_id).await;
            // It may be gone already, which is as good.
            let _ = transfer.refuse(&offer.info).await;
            drop(offer.place);
        });
    }
}

struct Offer {
    connections: Arc<ConnectionManager>,
    info: PayloadTransferInfo,
    place: OwnedSemaphorePermit,
}

fn with_part(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(PART);
    name.into()
}

/// Get the icon into a file next to `path`, which has nothing but whole
/// icons. Nothing is left of one that is cancelled or fails.
async fn receive(
    connections: &ConnectionManager,
    device_id: &str,
    info: &PayloadTransferInfo,
    size: u64,
    path: &Path,
    cancel: &CancellationToken,
) -> Option<PathBuf> {
    tokio::fs::create_dir_all(path.parent()?).await.ok()?;
    let watch = Watch {
        cancel: cancel.clone(),
        ..Watch::default()
    };
    // The link address is read here, just before the dial, so a phone
    // that reconnected from a new address is held to that one.
    let transfer = connections.transfer(device_id).await.with_watch(watch);
    let (size, part) = (PayloadSize::Known(size), with_part(path));
    match transfer.receive_file_unique(info, size, &part).await {
        Ok((_, part)) => Some(part),
        Err(error) => {
            debug!(device_id = %device_id, error = %error, "Failed to receive notification icon payload");
            None
        }
    }
}
