//! Command execution for the runcommand plugin
//!
//! Single Responsibility: run an allowlisted command, say what it does while
//! it does it, and record the outcome.
//!
//! A command runs for as long as it needs, as upstream: it was defined on
//! this desktop, and the phone has a stop button. What is bounded is what
//! we keep and send of its output, and how many outcomes are kept.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, Notify};
use tracing::{debug, info, warn};

use super::ExecutedCommand;

/// How much of each of a command's two outputs is kept and sent.
pub(super) const MAX_OUTPUT_SIZE: usize = 64 * 1024;
/// Output without a line break is passed on in pieces of this size.
const MAX_LINE: usize = 4 * 1024;
/// Bound on the in-memory execution history: only the most recent
/// `MAX_EXECUTED_RECORDS` outcomes are kept (oldest dropped first).
pub(super) const MAX_EXECUTED_RECORDS: usize = 100;
/// How long to wait for the rest of the output once the command is done. A
/// program it left in the background can hold the output open for good.
const LAST_OUTPUT: Duration = Duration::from_millis(500);

/// What a running command reports, with the id of its run.
#[derive(Debug, PartialEq)]
pub(super) enum Progress {
    Started { command: String },
    Output { lines: Vec<String>, is_error: bool },
    Finished { success: bool, exit_code: i32 },
}

pub(super) type Report = mpsc::UnboundedSender<(u32, Progress)>;

struct Running {
    device_id: String,
    stop: Arc<Notify>,
}

/// Runs allowlisted commands and keeps the outcomes.
#[derive(Clone, Default)]
pub(super) struct CommandExecutor {
    executed: Arc<StdRwLock<Vec<ExecutedCommand>>>,
    running: Arc<Mutex<HashMap<u32, Running>>>,
    next_id: Arc<AtomicU32>,
}

impl CommandExecutor {
    pub(super) fn executed_commands(&self) -> Vec<ExecutedCommand> {
        self.executed
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[cfg(test)]
    pub(super) async fn wait_for_commands(&self, expected_count: usize, timeout_ms: u64) {
        let start = std::time::Instant::now();
        while self.executed_commands().len() < expected_count {
            if start.elapsed() > Duration::from_millis(timeout_ms) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Ask every command this device started to end (SIGTERM, as upstream's
    /// `QProcess::terminate`).
    pub(super) fn stop_all(&self, device_id: &str) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        for command in running.values().filter(|r| r.device_id == device_id) {
            command.stop.notify_one();
        }
    }

    /// Execute an allowlisted command via `/bin/sh -c`, exactly like upstream
    /// (kdeconnect-kde runcommandplugin.cpp:34-37, 102), reporting to
    /// `report` on the way. Returns when the command has ended.
    pub(super) async fn execute(
        &self,
        device_id: &str,
        key: &str,
        command: &str,
        report: Report,
    ) -> ExecutedCommand {
        // Android reads the id as a signed 32-bit number.
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) & (i32::MAX as u32);
        let stop = Arc::new(Notify::new());
        let running = Running {
            device_id: device_id.to_string(),
            stop: stop.clone(),
        };
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, running);
        // Nobody listening is fine: the phone may be gone by the end.
        let say = move |progress| drop(report.send((id, progress)));

        say(Progress::Started {
            command: command.to_string(),
        });
        let result = self.run(device_id, key, command, &stop, &say).await;
        say(Progress::Finished {
            success: result.success,
            exit_code: result.exit_code.unwrap_or(-1),
        });

        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        // Keep every outcome, a command that never started included: the
        // history holds the most recent `MAX_EXECUTED_RECORDS` executions,
        // the oldest dropped first.
        let mut executed = self.executed.write().unwrap_or_else(|e| e.into_inner());
        if executed.len() >= MAX_EXECUTED_RECORDS {
            executed.remove(0);
        }
        executed.push(result.clone());
        result
    }

    /// Run one command and report how it went.
    async fn run(
        &self,
        device_id: &str,
        key: &str,
        command: &str,
        stop: &Notify,
        say: &(impl Fn(Progress) + Clone + Send + Sync + 'static),
    ) -> ExecutedCommand {
        let mut result = ExecutedCommand {
            device_id: device_id.to_string(),
            key: key.to_string(),
            command: command.to_string(),
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
        };
        // In a process group of its own, so that stopping it reaches what it
        // started too: the shell alone would leave `( … ) &` running.
        let spawn = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .spawn();
        let mut child = match spawn {
            Ok(child) => child,
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    key = %key,
                    error = %e,
                    event = "runcommand_failed",
                    "Command spawn failed"
                );
                result.stderr = e.to_string();
                say(Progress::Output {
                    lines: vec![e.to_string()],
                    is_error: true,
                });
                return result;
            }
        };

        let (stdout, stderr) = (Captured::default(), Captured::default());
        let mut readers = tokio::task::JoinSet::new();
        if let Some(pipe) = child.stdout.take() {
            readers.spawn(pass_on(pipe, stdout.clone(), false, say.clone()));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.spawn(pass_on(pipe, stderr.clone(), true, say.clone()));
        }

        let status = loop {
            tokio::select! {
                status = child.wait() => break status,
                () = stop.notified() => {
                    // Not reaped yet, so the id is still this child's, and
                    // it is the id of its group as well.
                    if let Some(pid) = child.id() {
                        // SAFETY: sends a signal; no memory is involved.
                        #[allow(unsafe_code)]
                        unsafe {
                            libc::killpg(pid as libc::pid_t, libc::SIGTERM);
                        }
                    }
                }
            }
        };
        let all_read = async { while readers.join_next().await.is_some() {} };
        if tokio::time::timeout(LAST_OUTPUT, all_read).await.is_err() {
            // Read on, so that a program still writing is not ended by a
            // closed pipe.
            readers.detach_all();
        }

        let text = |from: &Captured| {
            let bytes = from.lock().unwrap_or_else(|e| e.into_inner());
            String::from_utf8_lossy(&bytes).into_owned()
        };
        result.stdout = text(&stdout);
        result.stderr = text(&stderr);
        match status {
            Ok(status) => {
                result.success = status.success();
                result.exit_code = status.code();
                info!(
                    device_id = %device_id,
                    key = %key,
                    exit_code = ?result.exit_code,
                    success = result.success,
                    event = "runcommand_completed",
                    "Command execution completed"
                );
            }
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    key = %key,
                    error = %e,
                    event = "runcommand_failed",
                    "Command execution failed"
                );
                result.stderr = e.to_string();
            }
        }
        result
    }
}

type Captured = Arc<Mutex<Vec<u8>>>;

/// Read one of a command's outputs to its end, keeping and passing on only
/// the first MAX_OUTPUT_SIZE bytes. Reading on past that keeps the command
/// from blocking on a full pipe.
async fn pass_on(
    mut pipe: impl AsyncRead + Unpin,
    captured: Captured,
    is_error: bool,
    say: impl Fn(Progress),
) {
    let say_lines = |lines: Vec<String>| {
        if !lines.is_empty() {
            say(Progress::Output { lines, is_error });
        }
    };
    let mut unfinished = Vec::new();
    let mut room = MAX_OUTPUT_SIZE;
    let mut chunk = [0u8; 8192];
    loop {
        let n = match pipe.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                debug!(
                    error = %e,
                    event = "runcommand_output_read_error",
                    "Child output pipe read failed; keeping what was captured"
                );
                break;
            }
        };
        if room == 0 {
            continue;
        }
        let kept = &chunk[..n.min(room)];
        captured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(kept);
        unfinished.extend_from_slice(kept);
        let mut lines = take_lines(&mut unfinished);
        room -= kept.len();
        if room == 0 {
            lines.extend(last_line(&mut unfinished));
            lines.push("[more output is not shown]".to_string());
        }
        say_lines(lines);
    }
    say_lines(last_line(&mut unfinished).into_iter().collect());
}

/// Take the finished lines off the front of `bytes`.
fn take_lines(bytes: &mut Vec<u8>) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    loop {
        let rest = &bytes[start..];
        let (end, skip) = match rest.iter().take(MAX_LINE).position(|&b| b == b'\n') {
            Some(at) => (at, 1),
            None if rest.len() >= MAX_LINE => (MAX_LINE, 0),
            None => break,
        };
        lines.push(to_line(&rest[..end]));
        start += end + skip;
    }
    bytes.drain(..start);
    lines
}

fn last_line(bytes: &mut Vec<u8>) -> Option<String> {
    let rest = std::mem::take(bytes);
    (!rest.is_empty()).then(|| to_line(&rest))
}

fn to_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes)).into_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Run a command to its end and return the outcome with what it said.
    async fn run(command: &str) -> (ExecutedCommand, Vec<Progress>) {
        let (report, mut said) = mpsc::unbounded_channel();
        let executor = CommandExecutor::default();
        let result = executor.execute("dev", "k", command, report).await;
        let mut all = Vec::new();
        while let Ok((_, progress)) = said.try_recv() {
            all.push(progress);
        }
        (result, all)
    }

    fn output(lines: &[&str], is_error: bool) -> Progress {
        let lines = lines.iter().map(|l| l.to_string()).collect();
        Progress::Output { lines, is_error }
    }

    /// A command that never starts is still kept in the history, like
    /// every other outcome, and the phone is told.
    #[tokio::test]
    async fn test_a_command_that_fails_to_start_is_kept_in_the_history() {
        let executor = CommandExecutor::default();
        let (report, mut said) = mpsc::unbounded_channel();
        // A NUL byte in an argument makes the spawn itself fail.
        let result = executor.execute("dev", "k", "echo a\0b", report).await;
        assert!(!result.success);
        let history = executor.executed_commands();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].key, "k");
        assert!(!history[0].success);
        assert!(matches!(
            said.recv().await,
            Some((_, Progress::Started { .. }))
        ));
        let why = said.recv().await.unwrap().1;
        assert!(matches!(why, Progress::Output { is_error: true, .. }));
        let end = said.recv().await.unwrap().1;
        assert!(matches!(end, Progress::Finished { success: false, .. }));
    }

    #[tokio::test]
    async fn test_a_command_is_reported_from_start_to_finish() {
        let (_, said) = run("echo one; sleep 0.2; printf 'two\\r\\nthree'; exit 3").await;
        let command = "echo one; sleep 0.2; printf 'two\\r\\nthree'; exit 3".to_string();
        assert_eq!(
            said,
            [
                Progress::Started { command },
                output(&["one"], false),
                output(&["two"], false),
                output(&["three"], false),
                Progress::Finished {
                    success: false,
                    exit_code: 3
                },
            ]
        );
        let (_, said) = run("echo oops >&2").await;
        assert_eq!(said[1], output(&["oops"], true));
    }

    #[tokio::test]
    async fn test_output_past_the_limit_is_cut_and_marked() {
        let (_, said) = run("echo; head -c 100000 /dev/zero | tr '\\0' a").await;
        let mut lines = Vec::new();
        for progress in said {
            if let Progress::Output { lines: some, .. } = progress {
                lines.extend(some);
            }
        }
        let mark = lines.pop().unwrap();
        assert_eq!(mark, "[more output is not shown]");
        let shown: usize = lines.iter().map(String::len).sum();
        assert_eq!(shown, MAX_OUTPUT_SIZE - 1, "all but the line break");
    }

    /// The program keeps running and can keep writing; the command itself
    /// is over.
    #[tokio::test]
    async fn test_a_program_left_in_the_background_does_not_hold_up_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        let command = format!(
            "(sleep 1.5; echo late; touch '{}') & echo now",
            mark.display()
        );
        let start = std::time::Instant::now();
        let (result, said) = run(&command).await;
        assert!(result.success);
        assert!(start.elapsed() < Duration::from_millis(1400));
        assert_eq!(said[1], output(&["now"], false));
        for _ in 0..500 {
            if mark.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the background program did not survive writing");
    }

    #[test]
    fn test_lines_are_cut_at_breaks_and_at_the_limit() {
        let mut bytes = [b"a\n\nb".to_vec(), vec![b'c'; MAX_LINE]].concat();
        let lines = take_lines(&mut bytes);
        assert_eq!(lines[..2], ["a", ""]);
        assert_eq!(lines[2].len(), MAX_LINE);
        assert_eq!(bytes, b"c");
        assert_eq!(last_line(&mut bytes).as_deref(), Some("c"));
        assert_eq!(last_line(&mut bytes), None);
    }
}
