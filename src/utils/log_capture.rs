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

/// Run `f` with a subscriber that records every log line it emits, and
/// return those lines.
///
/// The lines are the `tracing_subscriber` "full" format with the timestamp,
/// target and thread ids stripped, so an assertion reads like the log a
/// human sees: `WARN contacts: Contact timestamp did not parse; …`.
pub fn capture_logs<F: FnOnce()>(f: F) -> Vec<String> {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .without_time()
            .with_target(false)
            .with_thread_ids(false)
            .with_thread_names(false)
            .with_file(false)
            .with_line_number(false)
            .with_writer(BufferWriter(buffer.clone())),
    );
    tracing::subscriber::with_default(subscriber, f);
    let bytes = buffer.lock().unwrap_or_else(|e| e.into_inner()).clone();
    String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Whether any captured line carries the given `event = "…"` marker.
///
/// The event name is what the log's field vocabulary is keyed on (journald
/// filters on it), so it is the stable part of the line to assert on.
pub fn has_event(lines: &[String], event: &str) -> bool {
    lines
        .iter()
        .any(|line| line.contains(&format!("event=\"{event}\"")))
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
}
