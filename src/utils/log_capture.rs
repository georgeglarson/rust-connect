//! Test-only capture of the crate's `tracing` output.
//!
//! Single Responsibility: install a scoped subscriber that records the
//! formatted log lines a closure emits, so a test can assert that a
//! specific `event = "…"` line was (or was not) written.
//!
//! The subscriber is installed with `tracing::subscriber::with_default`,
//! which only affects the calling thread and only for the duration of the
//! closure — the process-wide subscriber is untouched.

use std::io::Write;
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

/// A `MakeWriter` that appends every byte written to it into one shared
/// buffer, so all the events of a scope end up in the same place.
#[derive(Clone)]
struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for BufferWriter {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The subscriber that records every event it is handed.
fn recorder(buffer: Arc<Mutex<Vec<u8>>>) -> impl tracing::Subscriber + Send + Sync + 'static {
    tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .without_time()
            .with_target(false)
            .with_thread_ids(false)
            .with_thread_names(false)
            .with_file(false)
            .with_line_number(false)
            .with_writer(BufferWriter(buffer)),
    )
}

/// Keep every log line of the crate switched on, in every test.
///
/// `tracing` asks once per callsite whether any subscriber wants it, and
/// caches the answer. While only one `Dispatch` exists it takes a short cut
/// and asks the default of the thread that reached the callsite first. A
/// test that captures nothing has none: its "no" then held for the test
/// that was capturing, which missed the line. With two alive there is no
/// short cut, and all of them are asked.
pub(super) fn keep_lines_on() {
    static ALIVE: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
    ALIVE.get_or_init(|| [(), ()].map(|()| tracing::Dispatch::new(tracing_subscriber::registry())));
}

/// The recorded bytes, split into lines.
fn lines(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<String> {
    let bytes = buffer.lock().unwrap_or_else(|e| e.into_inner()).clone();
    String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Run `f` with a subscriber that records every log line it emits, and
/// return those lines.
///
/// The lines are the `tracing_subscriber` "full" format with the timestamp,
/// target and thread ids stripped, so an assertion reads like the log a
/// human sees: `WARN Contact timestamps did not parse; …`.
pub fn capture_logs<F: FnOnce()>(f: F) -> Vec<String> {
    keep_lines_on();
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = recorder(buffer.clone());
    tracing::subscriber::with_default(subscriber, f);
    lines(&buffer)
}

/// The async twin of `capture_logs`.
///
/// The subscriber is installed on this thread for as long as the future
/// runs. It records every event raised on this thread in that time,
/// including events from other tasks the same runtime thread polls, and
/// misses events raised on other threads. A current-thread runtime
/// (`#[tokio::test]`) keeps the code under test on this thread; an
/// absence assertion (`!has_event`) is only as good as that.
pub async fn capture_logs_async<F, Fut>(f: F) -> Vec<String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    keep_lines_on();
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let dispatch = tracing::Dispatch::new(recorder(buffer.clone()));
    let _guard = tracing::dispatcher::set_default(&dispatch);
    f().await;
    lines(&buffer)
}

/// Whether any captured line carries the given `event = "…"` marker.
///
/// The event name is what the log's field vocabulary is keyed on (journald
/// filters on it), so it is the stable part of the line to assert on.
pub fn has_event(lines: &[String], event: &str) -> bool {
    lines
        .iter()
        .any(|line| line.contains(&format!(" event=\"{event}\"")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use tracing::{debug, warn};

    #[test]
    fn capture_records_the_event_name_and_message() {
        let lines = capture_logs(|| {
            warn!(
                device_id = "dev-1",
                event = "unit_test_event",
                "A test warning"
            );
        });
        assert!(
            has_event(&lines, "unit_test_event"),
            "captured lines must carry the event name: {lines:?}"
        );
        assert!(
            lines[0].contains("A test warning"),
            "captured lines must carry the message: {lines:?}"
        );
    }

    #[test]
    fn capture_sees_nothing_when_nothing_is_logged() {
        let lines = capture_logs(|| {});
        assert!(lines.is_empty(), "expected no log lines: {lines:?}");
    }

    /// DEBUG lines matter too: some of the audit findings are debug-level
    /// on purpose, and a capture that silently dropped them would make the
    /// test for those findings vacuous.
    #[test]
    fn capture_records_debug_lines() {
        let lines = capture_logs(|| {
            debug!(event = "unit_test_debug_event", "A test debug line");
        });
        assert!(
            has_event(&lines, "unit_test_debug_event"),
            "captured lines must carry the debug event name: {lines:?}"
        );
    }

    #[tokio::test]
    async fn async_capture_records_the_event_name() {
        let lines = capture_logs_async(|| async {
            warn!(event = "unit_test_async_event", "A test warning");
        })
        .await;
        assert!(
            has_event(&lines, "unit_test_async_event"),
            "captured lines must carry the event name: {lines:?}"
        );
    }
}
