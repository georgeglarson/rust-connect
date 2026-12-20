//! Work that nobody waits for
//!
//! Single Responsibility: do one thing after the other, in the order they
//! were added.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use futures::FutureExt;
use tokio::sync::{mpsc, Semaphore};
use tracing::{error, warn};

/// A device that goes on and on must not fill the memory.
const MOST: usize = 1000;

type Work = Pin<Box<dyn Future<Output = ()> + Send>>;

pub(crate) struct InOrder {
    queue: OnceLock<mpsc::UnboundedSender<Work>>,
    room: Arc<Semaphore>,
}

impl Default for InOrder {
    fn default() -> Self {
        Self {
            queue: OnceLock::new(),
            room: Arc::new(Semaphore::new(MOST)),
        }
    }
}

impl InOrder {
    /// It is done once all that was added before is. Left out when too much
    /// is waiting.
    pub(crate) fn add(&self, work: impl Future<Output = ()> + Send + 'static) {
        let Ok(place) = self.room.clone().try_acquire_owned() else {
            warn!(
                event = "work_dropped",
                "Too much is waiting; this is left out"
            );
            return;
        };
        self.add_always(async move {
            work.await;
            drop(place);
        });
    }

    /// The same for what must not be left out, such as the end of something
    /// that was added before.
    pub(crate) fn add_always(&self, work: impl Future<Output = ()> + Send + 'static) {
        let queue = self.queue.get_or_init(|| {
            let (queue, mut waiting) = mpsc::unbounded_channel::<Work>();
            tokio::spawn(async move {
                while let Some(work) = waiting.recv().await {
                    if let Err(panic) = AssertUnwindSafe(work).catch_unwind().await {
                        let panic = crate::utils::panic::payload_message(panic);
                        error!(panic, event = "work_panicked", "Something did not get done");
                    }
                }
            });
            queue
        });
        if queue.send(Box::pin(work)).is_err() {
            warn!(event = "work_dropped", "Nobody is left to do this");
        }
    }

    /// Once all of it is done.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let (done, is_done) = tokio::sync::oneshot::channel();
        self.add_always(async move {
            let _ = done.send(());
        });
        assert!(is_done.await.is_ok(), "it was left out");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::{Arc, Mutex};

    use super::*;

    #[tokio::test]
    async fn it_goes_in_order_also_after_a_panic() {
        let work = InOrder::default();
        let done = Arc::new(Mutex::new(Vec::new()));
        let first = Arc::new(tokio::sync::Notify::new());
        let (go, notes) = (first.clone(), done.clone());
        work.add(async move {
            go.notified().await;
            notes.lock().unwrap().push(1);
        });
        work.add(async { panic!("on purpose") });
        let notes = done.clone();
        work.add(async move { notes.lock().unwrap().push(2) });
        tokio::task::yield_now().await;
        assert!(done.lock().unwrap().is_empty());
        first.notify_one();
        work.settled().await;
        assert_eq!(*done.lock().unwrap(), [1, 2]);
    }

    #[tokio::test]
    async fn there_is_an_end_to_what_waits() {
        let work = InOrder::default();
        let done = Arc::new(Mutex::new(0));
        let first = Arc::new(tokio::sync::Notify::new());
        let go = first.clone();
        work.add(async move { go.notified().await });
        for _ in 0..MOST * 2 {
            let done = done.clone();
            work.add(async move { *done.lock().unwrap() += 1 });
        }
        let end = done.clone();
        work.add_always(async move { *end.lock().unwrap() += 10_000 });
        first.notify_one();
        work.settled().await;
        // Without the first one, and with what must not be left out.
        assert_eq!(*done.lock().unwrap(), MOST - 1 + 10_000);
        let again = done.clone();
        work.add(async move { *again.lock().unwrap() = 0 });
        work.settled().await;
        assert_eq!(*done.lock().unwrap(), 0, "there is room again");
    }
}
