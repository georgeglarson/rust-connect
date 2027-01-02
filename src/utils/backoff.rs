//! How long to wait before something that ended is started again.
//!
//! Single Responsibility: a wait that doubles with each failure, up to a cap,
//! and starts over after a run that went well.

use std::time::Duration;

const START: Duration = Duration::from_millis(500);
const MAX: Duration = Duration::from_secs(30);
/// What ran at least this long was healthy.
const HEALTHY_RUN: Duration = Duration::from_secs(5);

pub(crate) struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { next: START }
    }
}

impl Backoff {
    /// The wait now. `ran_for` is how long the last run went, `None` when it
    /// could not start.
    pub(crate) fn after(&mut self, ran_for: Option<Duration>) -> Duration {
        let was_healthy = ran_for.is_some_and(|ran| ran >= HEALTHY_RUN);
        let wait = if was_healthy { START } else { self.next };
        self.next = (wait * 2).min(MAX);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_to_a_cap_and_starts_over_after_a_healthy_run() {
        let mut backoff = Backoff::default();
        let mut waits = |ran_for: Option<Duration>, times: usize| {
            let waits = (0..times).map(|_| backoff.after(ran_for).as_millis());
            waits.collect::<Vec<_>>()
        };
        assert_eq!(waits(None, 3), [500, 1000, 2000]);
        // A run cut short, however long its setup took, keeps the grown wait.
        let short = Some(Duration::from_secs(1));
        assert_eq!(waits(short, 5), [4000, 8000, 16_000, 30_000, 30_000]);
        assert_eq!(waits(Some(HEALTHY_RUN), 1), [500]);
        assert_eq!(waits(None, 1), [1000]);
    }
}
