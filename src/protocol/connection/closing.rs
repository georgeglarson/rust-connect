//! Links on their way out
//!
//! Single Responsibility: know whether a link is being closed, and when the
//! last one was.

use std::sync::{Mutex, PoisonError};

use tokio::time::Instant;

#[derive(Default)]
pub(crate) struct Closing(Mutex<(usize, Option<Instant>)>);

/// One link; closed once this is dropped.
pub(crate) struct One<'a>(&'a Closing);

impl Closing {
    pub fn begin(&self) -> One<'_> {
        self.with(|(closing, _)| *closing += 1);
        One(self)
    }

    pub fn are_any(&self) -> bool {
        self.with(|(closing, _)| *closing > 0)
    }

    /// When the last one was closed.
    pub fn last(&self) -> Option<Instant> {
        self.with(|(_, last)| *last)
    }

    fn with<T>(&self, what: impl FnOnce(&mut (usize, Option<Instant>)) -> T) -> T {
        what(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for One<'_> {
    fn drop(&mut self) {
        self.0.with(|(closing, last)| {
            *closing -= 1;
            *last = Some(Instant::now());
        });
    }
}
