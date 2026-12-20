//! Work that nobody waits for
//!
//! Single Responsibility: do one thing after the other, in the order they
//! were added.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::OnceLock;

use futures::FutureExt;
use tokio::sync::mpsc;
use tracing::{error, warn};

/// A device that goes on and on must not fill the memory.
const MOST: usize = 1000;

type Work = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Default)]
pub(crate) struct InOrder {
    queue: OnceLock<mpsc::Sender<Work>>,
}

impl InOrder {
    /// It is done once all that was added before is.
    pub(crate) fn add(&self, work: impl Future<Output = ()> + Send + 'static) {
        let queue = self.queue.get_or_init(|| {
            let (queue, mut waiting) = mpsc::channel::<Work>(MOST);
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
        if queue.try_send(Box::pin(work)).is_err() {
            warn!(
                event = "work_dropped",
                "Too much is waiting; this is left out"
            );
        }
    }

    /// Once all of it is done.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let (done, is_done) = tokio::sync::oneshot::channel();
        self.add(async move {
            let _ = done.send(());
        });
        let _ = is_done.await;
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
        first.notify_one();
        while *done.lock().unwrap() < MOST - 1 {
            tokio::task::yield_now().await;
        }
        work.settled().await;
        assert!(*done.lock().unwrap() <= MOST);
    }
}
