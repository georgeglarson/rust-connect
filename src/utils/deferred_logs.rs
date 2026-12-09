//! Deferred log capture
//!
//! Single Responsibility: hold the log events raised before the tracing
//! subscriber exists, and replay them once it does.
//!
//! The daemon loads its configuration BEFORE the logging subscriber is
//! installed, so every `warn!` raised inside the config-loading call tree
//! goes nowhere. `DeferredLogs::capture` runs a closure under a temporary
//! subscriber that keeps the WARN/ERROR events it raises; the caller
//! replays them once the real subscriber is in place.

use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// The log events raised before a subscriber was installed.
#[derive(Debug, Default)]
pub struct DeferredLogs {
    lines: Vec<(Level, String)>,
    /// The `event` field of each line, kept apart so the replay can carry
    /// it as a field of its own (a journald `ORIGINAL_EVENT=` match)
    /// rather than only inside the rendered text.
    events: Vec<Option<String>>,
}

impl DeferredLogs {
    /// Run `f` and return its result together with the WARN/ERROR events it
    /// raised. The events are rendered as one flat line each, so they can
    /// be replayed verbatim.
    pub fn capture<T>(f: impl FnOnce() -> T) -> (T, DeferredLogs) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(CaptureLayer {
            lines: Arc::clone(&lines),
        });
        let result = tracing::subscriber::with_default(subscriber, f);
        let captured: Vec<CapturedLine> = lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut deferred = DeferredLogs::default();
        for (level, line, event) in captured {
            deferred.lines.push((level, line));
            deferred.events.push(event);
        }
        (result, deferred)
    }

    /// Re-raise the captured events through the current subscriber.
    pub fn replay(self) {
        for ((level, line), original_event) in self.lines.into_iter().zip(self.events) {
            let original_event = original_event.unwrap_or_default();
            match level {
                Level::ERROR => tracing::error!(
                    event = "startup_log_replayed",
                    original_event = %original_event,
                    original = %line,
                    "Replaying a log line raised before logging started"
                ),
                _ => tracing::warn!(
                    event = "startup_log_replayed",
                    original_event = %original_event,
                    original = %line,
                    "Replaying a log line raised before logging started"
                ),
            }
        }
    }

    /// Print the captured events to stderr — for the case where no
    /// subscriber will ever exist.
    pub fn write_to_stderr(&self) {
        for (level, line) in &self.lines {
            eprintln!("{level}: {line}");
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// The captured lines, as `(level, rendered line)` pairs.
    pub fn lines(&self) -> &[(Level, String)] {
        &self.lines
    }
}

/// The subscriber layer behind `DeferredLogs::capture`: it keeps the
/// WARN/ERROR events and nothing else.
/// One captured event: its level, its rendered line, and its `event` field.
type CapturedLine = (Level, String, Option<String>);

struct CaptureLayer {
    lines: Arc<Mutex<Vec<CapturedLine>>>,
}

impl<S> Layer<S> for CaptureLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        // `Level` orders ERROR < WARN < INFO < DEBUG < TRACE, so "WARN or
        // ERROR" is "at or below WARN".
        if level > Level::WARN {
            return;
        }
        let mut visitor = LineVisitor::default();
        event.record(&mut visitor);
        let line = format!("{}: {}", event.metadata().target(), visitor.render());
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).push((
            level,
            line,
            visitor.event.clone(),
        ));
    }
}

/// Renders one event as `message k=v k=v`: the message first, then the
/// other fields in the order the event recorded them.
#[derive(Default)]
struct LineVisitor {
    message: String,
    fields: Vec<(String, String)>,
    event: Option<String>,
}

impl LineVisitor {
    fn push(&mut self, name: &str, value: &str) {
        if name == "message" {
            self.message = value.to_string();
        } else {
            if name == "event" {
                self.event = Some(value.to_string());
            }
            self.fields.push((name.to_string(), value.to_string()));
        }
    }

    fn render(&self) -> String {
        let mut out = self.message.clone();
        for (key, value) in &self.fields {
            out.push(' ');
            out.push_str(key);
            out.push('=');
            out.push_str(value);
        }
        out
    }
}

impl Visit for LineVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field.name(), &format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field.name(), value);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::log_capture::capture_logs_async;

    /// A WARN raised before the subscriber exists must survive.
    #[test]
    fn capture_keeps_a_warn_line() {
        let ((), deferred) = DeferredLogs::capture(|| {
            tracing::warn!(event = "x", "hello");
        });

        assert_eq!(deferred.len(), 1, "one WARN line captured");
        assert_eq!(deferred.lines()[0].0, Level::WARN);
        let line = &deferred.lines()[0].1;
        assert!(line.contains("hello"), "line carries the message: {line}");
        assert!(line.contains("event=x"), "line carries the field: {line}");
    }

    /// INFO is not worth replaying — only WARN and ERROR are kept.
    #[test]
    fn capture_drops_an_info_line() {
        let ((), deferred) = DeferredLogs::capture(|| {
            tracing::info!(event = "x", "chatty");
        });

        assert!(
            deferred.is_empty(),
            "INFO is not kept: {:?}",
            deferred.lines()
        );
    }

    /// An ERROR is kept, at ERROR level, so the replay raises it as one.
    #[test]
    fn capture_keeps_an_error_line() {
        let ((), deferred) = DeferredLogs::capture(|| {
            tracing::error!(event = "x", "broken");
        });

        assert_eq!(deferred.len(), 1, "one ERROR line captured");
        assert_eq!(deferred.lines()[0].0, Level::ERROR);
        assert!(deferred.lines()[0].1.contains("broken"));
    }

    /// The replay must put the original line back into the log.
    #[tokio::test]
    async fn replay_reprints_the_captured_line() {
        let (_, deferred) = DeferredLogs::capture(|| {
            tracing::warn!(event = "config_not_found", "hello");
        });

        let out = capture_logs_async(|| async { deferred.replay() })
            .await
            .join("\n");

        assert!(out.contains("hello"), "replayed line: {out}");
        assert!(out.contains("startup_log_replayed"), "replayed line: {out}");
        // The original event name travels as a field of its own, so a
        // structured query can still find it.
        assert!(
            out.contains("original_event=config_not_found"),
            "replayed line: {out}"
        );
    }
}
