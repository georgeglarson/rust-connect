//! Command execution for the runcommand plugin
//!
//! Single Responsibility: run an allowlisted command in a bounded way and
//! record what it did.
//!
//! The execution is deliberately hard to abuse: a timeout, a process-group
//! kill when the deadline passes, a cap on the captured output, and a cap on
//! how many outcomes are kept.

use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use tokio::time::timeout;
use tracing::{debug, info, warn};

use super::ExecutedCommand;

pub(super) const MAX_OUTPUT_SIZE: usize = 64 * 1024;
pub(super) const EXECUTION_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound on the in-memory execution history: only the most recent
/// `MAX_EXECUTED_RECORDS` outcomes are kept (oldest dropped first).
pub(super) const MAX_EXECUTED_RECORDS: usize = 100;

/// Runs allowlisted commands and keeps the outcomes.
#[derive(Clone)]
pub(super) struct CommandExecutor {
    executed: Arc<StdRwLock<Vec<ExecutedCommand>>>,
    timeout: Duration,
}

impl CommandExecutor {
    pub(super) fn new(timeout: Duration) -> Self {
        Self {
            executed: Arc::new(StdRwLock::new(Vec::new())),
            timeout,
        }
    }

    /// Give every later execution another deadline.
    pub(super) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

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

    /// Execute an allowlisted command via `/bin/sh -c`, exactly like upstream
    /// (kdeconnect-kde runcommandplugin.cpp:34-37, 102), with a timeout and a
    /// 64KB cap on captured output.
    ///
    /// Two hardening properties beyond the naive `.output()` version:
    ///
    /// - **Process-group kill on timeout.** The shell is spawned in its own
    ///   process group (`process_group(0)`, pgid == child pid) and a timeout
    ///   SIGKILLs the whole group. `kill_on_drop` alone only kills the direct
    ///   child, so a command that backgrounds work (`( … ) &`, pipelines,
    ///   subshells) would orphan survivors that keep running after the
    ///   "timed out" verdict (process-group kill finding). `kill_on_drop`
    ///   stays on as a backstop for the direct child.
    /// - **Streamed, capped output capture.** Both pipes are drained to EOF
    ///   (so the child never blocks on a full pipe) but only the first
    ///   MAX_OUTPUT_SIZE bytes are kept. `.output()` buffers everything the
    ///   command writes for its entire lifetime — `yes` would grow memory
    ///   unbounded until the timeout (output cap finding).
    pub(super) async fn execute(
        &self,
        device_id: &str,
        key: &str,
        command: &str,
    ) -> ExecutedCommand {
        let result = self.run(device_id, key, command).await;
        // Keep every outcome, a command that never started included: the
        // history holds the most recent `MAX_EXECUTED_RECORDS` executions,
        // the oldest dropped first.
        if let Ok(mut executed) = self.executed.write() {
            if executed.len() >= MAX_EXECUTED_RECORDS {
                executed.remove(0);
            }
            executed.push(result.clone());
        }
        result
    }

    /// Run one command and report how it went.
    async fn run(&self, device_id: &str, key: &str, command: &str) -> ExecutedCommand {
        let device_id = device_id.to_string();
        let key = key.to_string();
        let command = command.to_string();

        let spawn = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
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
                return ExecutedCommand {
                    device_id,
                    key,
                    command,
                    success: false,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: e.to_string(),
                };
            }
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let collect = async {
            let stdout_fut = read_capped(stdout_pipe);
            let stderr_fut = read_capped(stderr_pipe);
            let (stdout, stderr, status) = tokio::join!(stdout_fut, stderr_fut, child.wait());
            (stdout, stderr, status)
        };

        let result = match timeout(self.timeout, collect).await {
            Ok((stdout, stderr, Ok(status))) => {
                let success = status.success();
                let exit_code = status.code();

                info!(
                    device_id = %device_id,
                    key = %key,
                    exit_code = ?exit_code,
                    success = success,
                    event = "runcommand_completed",
                    "Command execution completed"
                );

                ExecutedCommand {
                    device_id,
                    key,
                    command,
                    success,
                    exit_code,
                    stdout: String::from_utf8_lossy(&stdout).to_string(),
                    stderr: String::from_utf8_lossy(&stderr).to_string(),
                }
            }
            Ok((_, _, Err(e))) => {
                warn!(
                    device_id = %device_id,
                    key = %key,
                    error = %e,
                    event = "runcommand_failed",
                    "Command execution failed"
                );

                ExecutedCommand {
                    device_id,
                    key,
                    command,
                    success: false,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: e.to_string(),
                }
            }
            Err(_) => {
                warn!(
                    device_id = %device_id,
                    key = %key,
                    timeout_secs = self.timeout.as_secs(),
                    event = "runcommand_timeout",
                    "Command execution timed out"
                );

                // Kill the whole process group, not just the shell. The
                // child is the group leader (process_group(0) above), so
                // pgid == pid. Processes that called setsid() themselves
                // escape this — same as upstream, which does no group kill
                // at all.
                if let Some(pid) = child.id() {
                    // SAFETY: killpg on a process group we own (spawned by
                    // us as group leader); no memory safety involved. The
                    // return value is intentionally ignored — the group may
                    // already be gone if the command exited right at the
                    // deadline, and the kill_on_drop backstop covers the
                    // direct child regardless.
                    #[allow(unsafe_code)]
                    unsafe {
                        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                    }
                }
                // Backstop for the direct child + reap so no zombie is left.
                let _ = child.kill().await;
                let _ = child.wait().await;

                ExecutedCommand {
                    device_id,
                    key,
                    command,
                    success: false,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: format!("Command timed out after {} seconds", self.timeout.as_secs()),
                }
            }
        };

        result
    }
}

/// Drain a child-output pipe to EOF, keeping only the first
/// MAX_OUTPUT_SIZE bytes. Draining (rather than `take(MAX)` and stop) keeps
/// the child from blocking on a full pipe once the cap is hit, so a chatty
/// command still finishes inside its timeout instead of wedging.
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;

    let mut buf = Vec::with_capacity(MAX_OUTPUT_SIZE);
    let Some(mut reader) = pipe else {
        return buf;
    };
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Err(e) => {
                debug!(
                    error = %e,
                    event = "runcommand_output_read_error",
                    "Child output pipe read failed; keeping what was captured"
                );
                break;
            }
            Ok(n) => {
                let room = MAX_OUTPUT_SIZE.saturating_sub(buf.len());
                if room > 0 {
                    buf.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command that never starts is still kept in the history, like
    /// every other outcome.
    #[tokio::test]
    async fn test_a_command_that_fails_to_start_is_kept_in_the_history() {
        let executor = CommandExecutor::new(Duration::from_secs(5));
        // A NUL byte in an argument makes the spawn itself fail.
        let result = executor.execute("dev", "k", "echo a\0b").await;
        assert!(!result.success);
        let history = executor.executed_commands();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].key, "k");
        assert!(!history[0].success);
    }
}
