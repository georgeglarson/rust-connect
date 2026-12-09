//! Structured logging setup for Rust Connect

use std::path::PathBuf;

use tracing::warn;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::Rotation;
use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Json,
    Pretty,
}

/// Where text-format log lines go, decided once at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSink {
    /// The systemd journal, structured: every `event = "…"` field is a
    /// journal field (`journalctl --user -u rust-connect EVENT=…`), one
    /// record per event, no escape codes, no second timestamp. Before
    /// 2026-09-06 the unit got the pretty terminal format instead: two
    /// lines per event with ANSI colour bytes in the journal, and the
    /// event vocabulary only reachable by grep (audit C1).
    Journald,
    /// Plain text on stdout, no escape codes: a pipe, a file, or systemd
    /// without a reachable journal socket.
    StdoutPlain,
    /// Pretty text with ANSI colour: an interactive terminal.
    StdoutAnsi,
}

/// Pure sink choice so the policy is testable without touching the
/// global subscriber.
pub fn choose_sink(under_systemd: bool, stdout_is_tty: bool, journald_available: bool) -> LogSink {
    if under_systemd && journald_available {
        LogSink::Journald
    } else if stdout_is_tty {
        LogSink::StdoutAnsi
    } else {
        LogSink::StdoutPlain
    }
}

fn stdout_is_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

/// Build the log filter from the `RUST_LOG` value, falling back to the
/// configured level.
///
/// Returns the filter to use and the text of a rejection, if the value
/// could not be parsed. An unset or empty `RUST_LOG` is not a mistake —
/// the configured level is simply used, silently.
fn env_filter_or_default(raw: Option<&str>, default_level: &str) -> (EnvFilter, Option<String>) {
    // An empty value parses as "errors only" in `EnvFilter`, which is not
    // what anyone setting `RUST_LOG=` means: treat it as unset.
    let Some(value) = raw.filter(|v| !v.trim().is_empty()) else {
        return (EnvFilter::new(default_level), None);
    };
    match EnvFilter::try_new(value) {
        Ok(filter) => (filter, None),
        Err(e) => (EnvFilter::new(default_level), Some(e.to_string())),
    }
}

/// Read `RUST_LOG` and build the filter from it. A value that is not
/// valid Unicode is a rejection too, not "unset".
fn filter_from_env(default_level: &str) -> (EnvFilter, Option<(String, String)>) {
    match std::env::var("RUST_LOG") {
        Ok(value) => {
            let (filter, rejection) = env_filter_or_default(Some(&value), default_level);
            (filter, rejection.map(|error| (value, error)))
        }
        Err(std::env::VarError::NotPresent) => (EnvFilter::new(default_level), None),
        Err(std::env::VarError::NotUnicode(raw)) => (
            EnvFilter::new(default_level),
            Some((
                format!("{raw:?}"),
                "RUST_LOG is not valid Unicode".to_string(),
            )),
        ),
    }
}

/// Report a `RUST_LOG` the daemon could not parse. Called once the
/// subscriber is installed. The line also goes to stderr, because the
/// configured level may filter out a warning (`error` does).
fn report_rejected_rust_log(value: &str, error: &str) {
    eprintln!("RUST_LOG={value} was rejected ({error}); using the configured log level");
    warn!(
        rust_log = %value,
        error = %error,
        event = "rust_log_rejected",
        "RUST_LOG was rejected; using the configured log level"
    );
}

impl LogFormat {
    pub fn parse_log_level(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "json" => Self::Json,
            _ => Self::Pretty,
        }
    }
}

pub fn init_logging(format: LogFormat, default_level: &str, max_log_files: usize) {
    let (env_filter, rejection) = filter_from_env(default_level);

    let is_systemd = std::env::var("INVOCATION_ID").is_ok();

    if is_systemd {
        match format {
            LogFormat::Json => {
                tracing_subscriber::registry()
                    .with(env_filter.clone())
                    .with(
                        fmt::layer()
                            .json()
                            .with_current_span(true)
                            .with_span_list(true)
                            .with_target(true)
                            .with_thread_ids(true)
                            .with_thread_names(true)
                            .with_file(true)
                            .with_line_number(true),
                    )
                    .init();
            }
            LogFormat::Pretty => {
                // Field prefix off so `event = "x"` is the journal field
                // `EVENT`, not `F_EVENT`; the layer already sets MESSAGE,
                // PRIORITY, TARGET, CODE_FILE, CODE_LINE itself.
                let journald = tracing_journald::layer()
                    .ok()
                    .map(|layer| layer.with_field_prefix(None));
                match choose_sink(true, false, journald.is_some()) {
                    LogSink::Journald => {
                        if let Some(journald) = journald {
                            tracing_subscriber::registry()
                                .with(env_filter.clone())
                                .with(journald)
                                .init();
                        }
                    }
                    LogSink::StdoutPlain | LogSink::StdoutAnsi => {
                        // No journal socket: one line per event, no
                        // colour, and no timestamp of our own (the
                        // journal stamps the line).
                        tracing_subscriber::registry()
                            .with(env_filter.clone())
                            .with(
                                fmt::layer()
                                    .compact()
                                    .with_ansi(false)
                                    .without_time()
                                    .with_target(true)
                                    .with_thread_ids(false)
                                    .with_thread_names(false)
                                    .with_file(true)
                                    .with_line_number(true),
                            )
                            .init();
                    }
                }
            }
        }

        // The subscriber is installed by now, so the rejection is
        // actually seen by whoever set RUST_LOG.
        if let Some((value, error)) = rejection {
            report_rejected_rust_log(&value, &error);
        }
    } else {
        // `init_logging_with_file` installs the subscriber and reports
        // the rejection itself — reporting it here as well would print
        // the same line twice.
        init_logging_with_file(format, default_level, None, max_log_files);
        // Always also write to stdout when not under systemd
        let _ = tracing_subscriber::registry()
            .with(env_filter.clone())
            .with(
                fmt::layer()
                    .pretty()
                    .with_ansi(stdout_is_tty())
                    .with_target(true)
                    .with_thread_ids(false)
                    .with_thread_names(false),
            )
            .try_init();
    }
}

pub fn init_logging_with_file(
    format: LogFormat,
    default_level: &str,
    log_dir: Option<PathBuf>,
    max_log_files: usize,
) {
    let (env_filter, rejection) = filter_from_env(default_level);

    let log_dir = log_dir.unwrap_or_else(|| {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from(".data"))
            .join("rust-connect")
    });

    std::fs::create_dir_all(&log_dir).ok();

    let file_appender = tracing_appender::rolling::RollingFileAppender::builder()
        .max_log_files(max_log_files)
        .rotation(Rotation::HOURLY)
        .filename_prefix("daemon")
        .filename_suffix(".log")
        .build(&log_dir)
        .ok();

    match format {
        LogFormat::Json => {
            let stdout_layer = fmt::layer()
                .json()
                .with_current_span(true)
                .with_span_list(true)
                .with_target(true)
                .with_thread_ids(true)
                .with_thread_names(true)
                .with_file(true)
                .with_line_number(true);

            match file_appender {
                Some(appender) => {
                    let (non_blocking, guard) = tracing_appender::non_blocking(appender);
                    leak_guard(guard);

                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(stdout_layer)
                        .with(
                            fmt::layer()
                                .json()
                                .with_current_span(true)
                                .with_span_list(true)
                                .with_target(true)
                                .with_thread_ids(true)
                                .with_thread_names(true)
                                .with_file(true)
                                .with_line_number(true)
                                .with_writer(non_blocking),
                        )
                        .init();
                }
                None => {
                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(stdout_layer)
                        .init();
                }
            }
        }
        LogFormat::Pretty => {
            let stdout_layer = fmt::layer()
                .pretty()
                .with_ansi(stdout_is_tty())
                .with_target(true)
                .with_thread_ids(false)
                .with_thread_names(false)
                .with_file(true)
                .with_line_number(true);

            match file_appender {
                Some(appender) => {
                    let (non_blocking, guard) = tracing_appender::non_blocking(appender);
                    leak_guard(guard);

                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(stdout_layer)
                        .with(
                            fmt::layer()
                                .with_target(true)
                                .with_thread_ids(false)
                                .with_thread_names(false)
                                .with_file(true)
                                .with_line_number(true)
                                .with_ansi(false)
                                .with_writer(non_blocking),
                        )
                        .init();
                }
                None => {
                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(stdout_layer)
                        .init();
                }
            }
        }
    }

    // The subscriber is installed by now, so the rejection is actually
    // seen by whoever set RUST_LOG.
    if let Some((value, error)) = rejection {
        report_rejected_rust_log(&value, &error);
    }
}

fn leak_guard(_guard: WorkerGuard) {
    std::mem::forget(_guard);
}

pub fn init_logging_from_env(default_level: &str, max_log_files: usize) {
    let format = std::env::var("LOG_FORMAT")
        .map(|s| LogFormat::parse_log_level(&s))
        .unwrap_or(LogFormat::Pretty);

    init_logging(format, default_level, max_log_files);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    /// rest-g2: a RUST_LOG the daemon cannot parse must be reported, not
    /// silently replaced by the configured level — the user asked for
    /// something and got something else without being told.
    #[test]
    fn test_env_filter_reports_a_malformed_rust_log() {
        let (filter, rejection) = env_filter_or_default(Some("rust_connect=debgu"), "info");
        assert!(rejection.is_some(), "a malformed RUST_LOG must be reported");
        assert_eq!(
            filter.max_level_hint(),
            Some(tracing::level_filters::LevelFilter::INFO),
            "the configured level is used instead"
        );
    }

    /// A RUST_LOG that parses is used as it is, with nothing to report.
    #[test]
    fn test_env_filter_accepts_a_valid_rust_log() {
        let (filter, rejection) = env_filter_or_default(Some("debug"), "info");
        assert!(
            rejection.is_none(),
            "a valid RUST_LOG has nothing to report"
        );
        assert_eq!(
            filter.max_level_hint(),
            Some(tracing::level_filters::LevelFilter::DEBUG),
            "the RUST_LOG level is used"
        );
    }

    /// No RUST_LOG at all is not a mistake: the configured level is used,
    /// silently.
    #[test]
    fn test_env_filter_without_rust_log_is_silent() {
        let (filter, rejection) = env_filter_or_default(None, "info");
        assert!(
            rejection.is_none(),
            "an unset RUST_LOG has nothing to report"
        );
        assert_eq!(
            filter.max_level_hint(),
            Some(tracing::level_filters::LevelFilter::INFO)
        );
    }

    /// An empty RUST_LOG means "unset", not EnvFilter's errors-only
    /// default.
    #[test]
    fn test_env_filter_treats_an_empty_rust_log_as_unset() {
        let (filter, rejection) = env_filter_or_default(Some(""), "info");
        assert!(rejection.is_none());
        assert_eq!(
            filter.max_level_hint(),
            Some(tracing::level_filters::LevelFilter::INFO)
        );
    }

    #[test]
    fn test_log_format_from_str() {
        assert_eq!(LogFormat::parse_log_level("json"), LogFormat::Json);
        assert_eq!(LogFormat::parse_log_level("JSON"), LogFormat::Json);
        assert_eq!(LogFormat::parse_log_level("pretty"), LogFormat::Pretty);
        assert_eq!(LogFormat::parse_log_level("PRETTY"), LogFormat::Pretty);
        assert_eq!(LogFormat::parse_log_level("invalid"), LogFormat::Pretty);
    }

    #[test]
    fn test_log_format_default() {
        assert_eq!(LogFormat::parse_log_level(""), LogFormat::Pretty);
    }

    #[test]
    fn test_file_appender_creates_log() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let log_dir = temp.path().to_path_buf();

        let appender = tracing_appender::rolling::RollingFileAppender::builder()
            .max_log_files(2)
            .rotation(Rotation::HOURLY)
            .filename_prefix("daemon")
            .filename_suffix(".log")
            .build(&log_dir)
            .expect("Value expected to be present");

        drop(appender);

        let entries: Vec<_> = std::fs::read_dir(&log_dir)
            .expect("Value expected to be present")
            .map(|e| {
                e.expect("Value expected to be present")
                    .file_name()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        assert!(
            !entries.is_empty(),
            "Expected log file to be created, dir is empty"
        );
        assert!(
            entries[0].starts_with("daemon"),
            "Expected file to start with 'daemon', got: {}",
            entries[0]
        );
    }

    #[test]
    fn test_non_systemd_detection() {
        std::env::remove_var("INVOCATION_ID");
        let is_systemd = std::env::var("INVOCATION_ID").is_ok();
        assert!(!is_systemd);
    }

    #[test]
    fn test_log_dir_creation() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let nested = temp.path().join("deeply/nested/logs");
        std::fs::create_dir_all(&nested).expect("Value expected to be present");
        assert!(nested.exists());
    }

    #[test]
    fn test_rotation_is_hourly() {
        let temp = tempfile::TempDir::new().expect("Value expected to be present");
        let log_dir = temp.path().to_path_buf();

        let appender = tracing_appender::rolling::RollingFileAppender::builder()
            .max_log_files(2)
            .rotation(Rotation::HOURLY)
            .filename_prefix("daemon")
            .filename_suffix(".log")
            .build(&log_dir)
            .expect("Value expected to be present");

        drop(appender);

        let entries: Vec<_> = std::fs::read_dir(&log_dir)
            .expect("Value expected to be present")
            .map(|e| {
                e.expect("Value expected to be present")
                    .file_name()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        assert!(!entries.is_empty());
        assert!(
            entries[0].contains("daemon"),
            "Expected file to contain 'daemon', got: {}",
            entries[0]
        );
    }
}

#[cfg(test)]
mod sink_tests {
    use super::{choose_sink, LogSink};

    /// 2026-09-06 audit C1: under systemd the sink is the journal when its
    /// socket is reachable, plain text when it is not, and colour only
    /// ever goes to an interactive terminal.
    #[test]
    fn test_systemd_with_journal_socket_logs_to_journald() {
        assert_eq!(choose_sink(true, false, true), LogSink::Journald);
    }

    #[test]
    fn test_systemd_without_journal_socket_falls_back_to_plain_text() {
        assert_eq!(choose_sink(true, false, false), LogSink::StdoutPlain);
    }

    #[test]
    fn test_terminal_gets_colour_and_a_pipe_does_not() {
        assert_eq!(choose_sink(false, true, false), LogSink::StdoutAnsi);
        assert_eq!(choose_sink(false, false, false), LogSink::StdoutPlain);
    }
}
