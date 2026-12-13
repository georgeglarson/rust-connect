//! Files on their way
//!
//! Single Responsibility: know which files are being received and sent, how
//! far they are, and end a transfer when the user wants it ended.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::plugins::{PluginEvent, PluginEventBroadcaster};
use crate::protocol::payload_transfer::Watch;

/// How many transfers that are over stay in the list.
const KEPT: usize = 50;
/// How often the progress of one is told of.
const TOLD_EVERY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// From the device to this computer.
    Receiving,
    /// From this computer to the device.
    Sending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Running,
    Done,
    /// At least one file did not arrive.
    Failed,
    /// Ended here by the user.
    Cancelled,
}

/// One or more files that go together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Transfer {
    pub id: u64,
    pub device_id: String,
    pub direction: Direction,
    pub state: TransferState,
    /// What the sender calls the batch, to find it again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    /// The file on its way, or the last one.
    pub filename: String,
    pub files: u32,
    pub files_done: u32,
    pub files_failed: u32,
    pub bytes_done: u64,
    /// Absent when the sender does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Why the last file that failed did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Transfer {
    pub fn new(device_id: &str, direction: Direction) -> Self {
        Self {
            id: 0,
            device_id: device_id.to_string(),
            direction,
            state: TransferState::Running,
            batch: None,
            filename: String::new(),
            files: 1,
            files_done: 0,
            files_failed: 0,
            bytes_done: 0,
            bytes: None,
            error: None,
        }
    }

    /// Of 100, if the size is known.
    pub fn percent(&self) -> Option<u8> {
        let bytes = self.bytes.filter(|bytes| *bytes > 0)?;
        let percent = u128::from(self.bytes_done) * 100 / u128::from(bytes);
        Some(percent.min(100) as u8)
    }
}

struct Entry {
    transfer: watch::Sender<Transfer>,
    cancel: CancellationToken,
}

/// Every transfer, the oldest first.
#[derive(Default)]
pub struct Transfers {
    last_id: AtomicU64,
    list: Mutex<VecDeque<Entry>>,
    events: Option<Arc<PluginEventBroadcaster>>,
}

impl Transfers {
    pub fn new(events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            events: Some(events),
            ..Self::default()
        }
    }

    fn entries(&self) -> MutexGuard<'_, VecDeque<Entry>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn all(&self) -> Vec<Transfer> {
        let entries = self.entries();
        entries
            .iter()
            .map(|e| e.transfer.borrow().clone())
            .collect()
    }

    /// End a running transfer. `false` when there is no such one.
    pub fn cancel(&self, id: u64) -> bool {
        let entries = self.entries();
        let running = entries.iter().find(|entry| {
            let transfer = entry.transfer.borrow();
            transfer.id == id && transfer.state == TransferState::Running
        });
        if let Some(entry) = running {
            entry.cancel.cancel();
        }
        running.is_some()
    }

    /// Forget the oldest of those that are over.
    fn forget(&self) {
        let mut entries = self.entries();
        let over = |e: &Entry| e.transfer.borrow().state != TransferState::Running;
        if entries.iter().filter(|e| over(e)).count() > KEPT {
            if let Some(oldest) = entries.iter().position(over) {
                entries.remove(oldest);
            }
        }
    }

    pub(crate) fn start(self: &Arc<Self>, transfer: Transfer) -> Ongoing {
        let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let transfer = watch::Sender::new(Transfer { id, ..transfer });
        let cancel = CancellationToken::new();
        self.entries().push_back(Entry {
            transfer: transfer.clone(),
            cancel: cancel.clone(),
        });
        let ongoing = Ongoing {
            transfers: self.clone(),
            transfer,
            cancel,
            started: Instant::now(),
            told: Mutex::new(Instant::now()),
        };
        ongoing.tell();
        ongoing
    }
}

/// A transfer that is running. Dropped before it is over, it has failed.
pub(crate) struct Ongoing {
    transfers: Arc<Transfers>,
    transfer: watch::Sender<Transfer>,
    pub(crate) cancel: CancellationToken,
    pub(crate) started: Instant,
    told: Mutex<Instant>,
}

impl Ongoing {
    pub(crate) fn now(&self) -> Transfer {
        self.transfer.borrow().clone()
    }

    /// Each change, for whoever shows it.
    pub(crate) fn changes(&self) -> watch::Receiver<Transfer> {
        self.transfer.subscribe()
    }

    /// Change what is known of it while it runs, and say so.
    pub(crate) fn update(&self, change: impl FnOnce(&mut Transfer)) {
        let changed = self.transfer.send_if_modified(|t| {
            let runs = t.state == TransferState::Running;
            if runs {
                change(t);
            }
            runs
        });
        if changed {
            self.tell();
        }
    }

    fn moved(&self, bytes: u64) {
        let runs = self.transfer.send_if_modified(|t| {
            let runs = t.state == TransferState::Running;
            t.bytes_done += if runs { bytes } else { 0 };
            runs
        });
        let due = runs && {
            let told = self.told.lock().unwrap_or_else(|e| e.into_inner());
            told.elapsed() >= TOLD_EVERY
        };
        if due {
            self.tell();
        }
    }

    /// For the connection that carries its files.
    pub(crate) fn watch(self: &Arc<Self>) -> Watch {
        let this = self.clone();
        Watch {
            moved: Some(Arc::new(move |bytes| this.moved(bytes))),
            cancel: self.cancel.clone(),
        }
    }

    pub(crate) fn file_done(&self) {
        self.update(|t| t.files_done += 1);
    }

    pub(crate) fn file_failed(&self, error: String) {
        self.update(|t| {
            t.files_failed += 1;
            t.error = Some(error);
        });
    }

    /// It is over. Files that never came have failed.
    pub(crate) fn finish(&self) {
        let cancelled = self.cancel.is_cancelled();
        let changed = self.transfer.send_if_modified(|t| {
            if t.state != TransferState::Running {
                return false;
            }
            let missing = t.files.saturating_sub(t.files_done + t.files_failed);
            t.state = if cancelled {
                TransferState::Cancelled
            } else if missing > 0 || t.files_failed > 0 {
                t.files_failed += missing;
                TransferState::Failed
            } else {
                TransferState::Done
            };
            true
        });
        if !changed {
            return;
        }
        self.transfers.forget();
        self.tell();
        let t = self.now();
        let device_id = &t.device_id;
        match t.state {
            TransferState::Failed => warn!(
                device_id = %device_id,
                direction = ?t.direction,
                files_done = t.files_done,
                files_failed = t.files_failed,
                error = t.error.as_deref().unwrap_or("the files stopped coming"),
                event = "transfer_failed",
                "Not every file was transferred"
            ),
            state => info!(
                device_id = %device_id,
                direction = ?t.direction,
                ?state,
                files = t.files_done,
                bytes = t.bytes_done,
                event = "transfer_over",
                "A transfer is over"
            ),
        }
    }

    fn tell(&self) {
        *self.told.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        if let Some(events) = &self.transfers.events {
            let transfer = self.now();
            events.broadcast(PluginEvent::TransferUpdate {
                device_id: transfer.device_id.clone(),
                transfer,
            });
        }
    }
}

impl Drop for Ongoing {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn transfers() -> (
        Arc<Transfers>,
        tokio::sync::broadcast::Receiver<PluginEvent>,
    ) {
        let events = Arc::new(PluginEventBroadcaster::new(64, "plugin"));
        let heard = events.subscribe();
        (Arc::new(Transfers::new(events)), heard)
    }

    fn start(transfers: &Arc<Transfers>, files: u32) -> Arc<Ongoing> {
        let new = Transfer::new("phone", Direction::Receiving);
        Arc::new(transfers.start(Transfer { files, ..new }))
    }

    #[tokio::test(start_paused = true)]
    async fn progress_is_told_of_now_and_then() {
        let (transfers, mut heard) = transfers();
        let one = start(&transfers, 1);
        let mut told = || {
            let mut last = None;
            while let Ok(PluginEvent::TransferUpdate { transfer, .. }) = heard.try_recv() {
                last = Some(transfer.bytes_done);
            }
            last
        };
        assert_eq!(told(), Some(0));
        let moved = one.watch().moved.unwrap();
        moved(10);
        moved(10);
        assert_eq!(told(), None);
        assert_eq!(transfers.all()[0].bytes_done, 20);
        tokio::time::advance(TOLD_EVERY).await;
        moved(10);
        moved(10);
        assert_eq!(told(), Some(30));
        one.file_done();
        assert_eq!(told(), Some(40));
    }

    #[test]
    fn it_is_done_failed_or_cancelled_once() {
        let (transfers, _heard) = transfers();
        let state = |i: usize| transfers.all()[i].state;
        let done = start(&transfers, 2);
        done.file_done();
        done.file_done();
        done.finish();
        assert_eq!(state(0), TransferState::Done);
        assert!(!transfers.cancel(1), "over");
        done.file_failed("late".to_string());
        assert_eq!(transfers.all()[0].files_failed, 0);
        done.cancel.cancel();
        drop(done);
        assert_eq!(state(0), TransferState::Done);

        let short = start(&transfers, 3);
        short.file_done();
        drop(short);
        assert_eq!(state(1), TransferState::Failed);
        assert_eq!(transfers.all()[1].files_failed, 2);

        let cancelled = start(&transfers, 1);
        assert!(!transfers.cancel(9));
        assert!(transfers.cancel(3));
        assert!(cancelled.watch().cancel.is_cancelled());
        cancelled.file_failed("cancelled".to_string());
        cancelled.finish();
        assert_eq!(state(2), TransferState::Cancelled);
    }

    #[test]
    fn the_oldest_that_are_over_are_forgotten() {
        let (transfers, _heard) = transfers();
        let running = start(&transfers, 1);
        // All at once, and then one after the other.
        let many: Vec<_> = (0..KEPT + 3).map(|_| start(&transfers, 1)).collect();
        drop(many);
        for _ in 0..2 {
            drop(start(&transfers, 1));
        }
        let all = transfers.all();
        assert_eq!(all.len(), KEPT + 1);
        assert_eq!(all[0].id, running.now().id);
        assert_eq!(all[1].id, 7);
    }

    #[test]
    fn the_percentage_needs_a_size() {
        let mut t = Transfer::new("phone", Direction::Sending);
        assert_eq!(t.percent(), None);
        (t.bytes, t.bytes_done) = (Some(u64::MAX), u64::MAX / 2 + 1);
        assert_eq!(t.percent(), Some(50));
        (t.bytes, t.bytes_done) = (Some(10), 30);
        assert_eq!(t.percent(), Some(100));
    }
}
