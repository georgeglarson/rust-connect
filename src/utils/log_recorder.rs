//! A log kept in memory while it is wanted
//!
//! Single Responsibility: hold the daemon's detailed log lines between a
//! start and a stop, whatever level the usual log has.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use jiff::Timestamp;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::{fmt, reload, Layer, Registry};

/// The latest ones stay: what went wrong is usually at the end.
const MOST_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct LogRecorder(Arc<Recorder>);

#[derive(Default)]
struct Recorder {
    kept: Mutex<Kept>,
    /// What is recorded. Missing until the log is set up.
    wanted: OnceLock<reload::Handle<Targets, Registry>>,
}

#[derive(Clone, Default)]
pub struct Kept {
    pub since: Option<Timestamp>,
    pub recording: bool,
    /// There were more lines before these.
    pub cut: bool,
    lines: VecDeque<String>,
    bytes: usize,
}

impl Kept {
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    fn keep(&mut self, line: String, most: usize) {
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.bytes > most {
            let Some(oldest) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= oldest.len();
            self.cut = true;
        }
    }
}

/// Detailed for this program; the libraries below it say a lot that tells
/// nothing.
fn detailed() -> Targets {
    Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("rust_connect", LevelFilter::DEBUG)
}

impl LogRecorder {
    /// The part of the log that records. It goes right on the registry.
    pub(super) fn layer(&self) -> Box<dyn Layer<Registry> + Send + Sync> {
        let (filter, wanted) = reload::Layer::new(Targets::new());
        let _ = self.0.wanted.set(wanted);
        let lines = self.clone();
        fmt::layer()
            .with_ansi(false)
            .with_writer(move || Line(lines.clone()))
            .with_filter(filter)
            .boxed()
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.0.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now(&self) -> Kept {
        self.kept().clone()
    }

    /// Start anew, or stop and keep what there is. Returns false if there
    /// is no log to record.
    pub fn record(&self, on: bool) -> bool {
        let Some(wanted) = self.0.wanted.get() else {
            return false;
        };
        {
            let mut kept = self.kept();
            if kept.recording == on {
                return true;
            }
            if on {
                *kept = Kept {
                    since: Some(Timestamp::now()),
                    ..Kept::default()
                };
            }
            kept.recording = on;
        }
        // Not with the lines locked: a line may be on its way to them.
        let wants = if on { detailed() } else { Targets::new() };
        wanted.reload(wants).is_ok()
    }
}

/// `fmt` writes each line in one piece.
struct Line(LogRecorder);

impl Write for Line {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let mut kept = self.0.kept();
        if kept.recording {
            kept.keep(String::from_utf8_lossy(line).into_owned(), MOST_BYTES);
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A recorder with a log of its own, for as long as the guard is there.
#[cfg(test)]
pub(crate) fn for_tests() -> (LogRecorder, tracing::subscriber::DefaultGuard) {
    use tracing_subscriber::layer::SubscriberExt;
    super::log_capture::keep_lines_on();
    let recorder = LogRecorder::default();
    let log = tracing_subscriber::registry().with(recorder.layer());
    let guard = tracing::subscriber::set_default(log);
    (recorder, guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::{debug, info, trace};

    fn lines(recorder: &LogRecorder) -> Vec<String> {
        let ends = |line: &str| line.trim().rsplit(": ").next().map(String::from);
        recorder.now().lines().filter_map(ends).collect()
    }

    #[test]
    fn what_is_said_between_a_start_and_a_stop_is_kept() {
        let (recorder, _guard) = for_tests();
        let say = |what: &str| debug!("{what}");
        say("before");
        assert!(recorder.record(true));
        say("one");
        trace!("too much");
        info!(target: "zbus::connection", "of no use");
        // Asked for twice, it goes on.
        assert!(recorder.record(true));
        say("two");
        assert!(recorder.record(false));
        say("after");
        assert_eq!(lines(&recorder), ["one", "two"]);
        assert!(recorder.record(true));
        assert!(lines(&recorder).is_empty());
        say("three");
        assert_eq!(lines(&recorder), ["three"]);
    }

    #[test]
    fn the_oldest_lines_make_room() {
        let mut kept = Kept::default();
        for line in ["aaaa", "bbbb", "cc"] {
            kept.keep(line.to_string(), 8);
        }
        assert_eq!(kept.lines().collect::<Vec<_>>(), ["bbbb", "cc"]);
        assert!(kept.cut);
    }

    #[test]
    fn without_a_log_there_is_nothing_to_record() {
        assert!(!LogRecorder::default().record(true));
    }
}
