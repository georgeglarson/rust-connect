//! Command execution for the runcommand plugin
//!
//! Single Responsibility: run an allowlisted command, say what it does while
//! it does it, and record the outcome.
//!
//! A command runs for as long as it needs, as upstream: it was defined on
//! this desktop, and the phone has a stop button. What is bounded is what
//! we keep and send of its output, how many outcomes are kept, and how many
//! commands run at once.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, Notify};
use tracing::{debug, info, warn};

use super::ExecutedCommand;
use crate::utils::outside;

/// How much of each of a command's two outputs is kept and sent.
pub(super) const MAX_OUTPUT_SIZE: usize = 64 * 1024;
/// Output without a line break is passed on in pieces of this size.
const MAX_LINE: usize = 4 * 1024;
/// Bound on the in-memory execution history: only the most recent
/// `MAX_EXECUTED_RECORDS` outcomes are kept (oldest dropped first).
pub(super) const MAX_EXECUTED_RECORDS: usize = 100;
/// How many commands may be running at once, from all devices together.
pub(super) const MAX_RUNNING: usize = 32;
/// How long to wait for the rest of the output once the command is done. A
/// program it left in the background can hold the output open for good.
const LAST_OUTPUT: Duration = Duration::from_millis(500);

/// How often to look whether a stopped command's group is gone.
const LEFT_IN_GROUP: Duration = Duration::from_millis(50);

/// What the shell is given where systemd starts it: it says its id first,
/// which is that of its group too.
const SAYS_ITS_ID: &str = r#"echo $$; exec /bin/sh -c "$1""#;

/// What a running command reports, with the id of its run.
#[derive(Debug, PartialEq)]
pub(super) enum Progress {
    Started { command: String },
    Output { lines: Vec<String>, is_error: bool },
    Finished { success: bool, exit_code: i32 },
}

pub(super) type Report = mpsc::UnboundedSender<(u32, Progress)>;

/// The way to the phone for one run, closed once the run is over: a
/// program left in the background has nothing more to tell it.
#[derive(Clone)]
struct Say {
    id: u32,
    report: Arc<Mutex<Option<Report>>>,
}

impl Say {
    fn say(&self, progress: Progress) {
        let report = self.report.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(report) = &*report {
            // Nobody listening is fine: the phone may be gone by the end.
            let _ = report.send((self.id, progress));
        }
    }

    /// Say one last thing. In one step with closing, so that output still
    /// being read cannot come after it.
    fn finish(&self, progress: Progress) {
        let mut report = self.report.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(report) = report.take() {
            let _ = report.send((self.id, progress));
        }
    }
}

/// The device a command is run for, as the command sees it.
#[derive(Debug, Default)]
pub(super) struct StartedBy {
    pub id: String,
    pub name: Option<String>,
    pub device_type: Option<String>,
}

impl StartedBy {
    fn environment(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        [
            ("RUST_CONNECT_DEVICE_ID", Some(&self.id)),
            ("RUST_CONNECT_DEVICE_NAME", self.name.as_ref()),
            ("RUST_CONNECT_DEVICE_TYPE", self.device_type.as_ref()),
        ]
        .into_iter()
        // A variable cannot hold a NUL; the command would not start.
        .filter_map(|(name, value)| Some((name, value?.replace('\0', ""))))
    }
}

struct Running {
    device_id: String,
    stop: Arc<Stop>,
}

/// The stop requests for one run.
#[derive(Default)]
struct Stop {
    asked: AtomicU32,
    wake: Notify,
}

// Two requests in a row can wake the run once: the order makes sure it then
// counts both.
impl Stop {
    fn ask(&self) {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn asked(&self) -> u32 {
        self.asked.load(Ordering::SeqCst)
    }
}

/// Send `signal` to a process group. False when nothing is left of it.
fn signal_group(group: libc::pid_t, signal: libc::c_int) -> bool {
    // SAFETY: sends a signal; no memory is involved.
    #[allow(unsafe_code)]
    unsafe {
        libc::killpg(group, signal) == 0
    }
}

/// The process group of a run that is not over. Dropped before its end, as
/// when the daemon goes away, it takes everything in it along: nobody could
/// stop that any more.
struct Group(Option<libc::pid_t>);

impl Group {
    /// False when nothing is left of it.
    fn signal(&self, signal: libc::c_int) -> bool {
        self.0.is_some_and(|group| signal_group(group, signal))
    }

    /// The run is over. What it left in the background may stay.
    fn let_go(mut self) {
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

/// One run that has been let in. A stop request reaches it from here on,
/// before the command itself has started. Its place is free again when
/// this is dropped.
pub(super) struct Run {
    id: u32,
    stop: Arc<Stop>,
    running: Arc<Mutex<HashMap<u32, Running>>>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// Runs allowlisted commands and keeps the outcomes.
#[derive(Clone, Default)]
pub(super) struct CommandExecutor {
    executed: Arc<StdRwLock<Vec<ExecutedCommand>>>,
    running: Arc<Mutex<HashMap<u32, Running>>>,
    next_id: Arc<AtomicU32>,
    /// The `systemd-run` that starts them outside the service's sandbox, in
    /// which `sudo`, Flatpak and writing to `/tmp` do not work.
    systemd_run: Option<PathBuf>,
}

impl CommandExecutor {
    pub(super) fn new() -> Self {
        Self {
            systemd_run: outside::is_wanted().then(|| "systemd-run".into()),
            ..Self::default()
        }
    }

    fn shell(&self, device: &StartedBy, command: &str) -> tokio::process::Command {
        let Some(systemd_run) = &self.systemd_run else {
            let mut shell = tokio::process::Command::new("/bin/sh");
            shell.arg("-c").arg(command).envs(device.environment());
            return shell;
        };
        let what = "rust-connect runs a command";
        let args = ["-c", SAYS_ITS_ID, "sh", command].map(Into::into);
        outside::with_the_service(systemd_run, what, device.environment(), "/bin/sh", &args).into()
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

    /// Ask every command this device started to end (SIGTERM, as upstream's
    /// `QProcess::terminate`). One that was asked before and is still here
    /// is ended for it (SIGKILL).
    pub(super) fn stop_all(&self, device_id: &str) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        for command in running.values().filter(|r| r.device_id == device_id) {
            command.stop.ask();
        }
    }

    /// The devices that have a command running.
    pub(super) fn devices(&self) -> BTreeSet<String> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.values().map(|r| r.device_id.clone()).collect()
    }

    /// End every command this device started, at once (SIGKILL).
    pub(super) fn end_all(&self, device_id: &str) {
        self.stop_all(device_id);
        self.stop_all(device_id);
    }

    /// Let in one more run for this device. `None` when too many are
    /// running already.
    pub(super) fn admit(&self, device_id: &str) -> Option<Run> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.len() >= MAX_RUNNING {
            return None;
        }
        // Android reads the id as a signed 32-bit number.
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) & (i32::MAX as u32);
        let stop = Arc::new(Stop::default());
        running.insert(
            id,
            Running {
                device_id: device_id.to_string(),
                stop: stop.clone(),
            },
        );
        Some(Run {
            id,
            stop,
            running: self.running.clone(),
        })
    }

    /// Execute an allowlisted command via `/bin/sh -c`, exactly like upstream
    /// (kdeconnect-kde runcommandplugin.cpp:34-37, 102), reporting to
    /// `report` on the way. Returns when the command has ended.
    pub(super) async fn execute(
        &self,
        run: &Run,
        device: &StartedBy,
        key: &str,
        command: &str,
        report: Report,
    ) -> ExecutedCommand {
        let say = Say {
            id: run.id,
            report: Arc::new(Mutex::new(Some(report))),
        };
        say.say(Progress::Started {
            command: command.to_string(),
        });
        let result = self.run(device, key, command, &run.stop, &say).await;
        say.finish(Progress::Finished {
            success: result.success,
            exit_code: result.exit_code.unwrap_or(-1),
        });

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
        device: &StartedBy,
        key: &str,
        command: &str,
        stop: &Stop,
        say: &Say,
    ) -> ExecutedCommand {
        let device_id = &device.id;
        let mut result = ExecutedCommand {
            device_id: device_id.to_string(),
            key: key.to_string(),
            command: command.to_string(),
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
        };
        if stop.asked() > 0 {
            info!(
                device_id = %device_id,
                key = %key,
                event = "runcommand_stopped_before_start",
                "Command was stopped before it started"
            );
            return result;
        }
        // In a process group of its own, so that stopping it reaches what it
        // started too: the shell alone would leave `( … ) &` running.
        let spawn = self
            .shell(device, command)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            // Reaps the shell when [`Group`] has ended it.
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
                result.stderr = e.to_string();
                say.say(Progress::Output {
                    lines: vec![e.to_string()],
                    is_error: true,
                });
                return result;
            }
        };

        // Its own id is the id of its group as well.
        let mut group = child.id().and_then(|id| libc::pid_t::try_from(id).ok());
        let (stdout, stderr) = (Captured::default(), Captured::default());
        let mut readers = tokio::task::JoinSet::new();
        if let Some(mut pipe) = child.stdout.take() {
            if self.systemd_run.is_some() {
                group = said_id(&mut pipe).await;
            }
            readers.spawn(pass_on(pipe, stdout.clone(), false, say.clone()));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.spawn(pass_on(pipe, stderr.clone(), true, say.clone()));
        }

        let group = Group(group);
        let pass_on_stop = || {
            group.signal(libc::SIGTERM);
            if stop.asked() > 1 {
                group.signal(libc::SIGKILL);
            }
        };
        let status = loop {
            tokio::select! {
                status = child.wait() => break status,
                () = stop.wake.notified() => pass_on_stop(),
            }
        };
        // Told to stop, the shell may go before what it started. The phone
        // can force that only while the run is not reported as finished.
        // The group keeps its id for as long as anything is left in it.
        while stop.asked() > 0 && group.signal(0) {
            tokio::select! {
                () = tokio::time::sleep(LEFT_IN_GROUP) => {}
                () = stop.wake.notified() => pass_on_stop(),
            }
        }
        group.let_go();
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

/// The id in the first line, and nothing read past that. `None`: there was
/// no shell to say it.
async fn said_id(pipe: &mut (impl AsyncRead + Unpin)) -> Option<libc::pid_t> {
    let mut line = String::new();
    loop {
        match pipe.read_u8().await.ok()? {
            // 0 and 1 would stand for other processes than its own.
            b'\n' => return line.parse().ok().filter(|id| *id > 1),
            byte => line.push(byte.into()),
        }
    }
}

/// Read one of a command's outputs to its end, keeping and passing on only
/// the first MAX_OUTPUT_SIZE bytes. Reading on past that keeps the command
/// from blocking on a full pipe.
async fn pass_on(mut pipe: impl AsyncRead + Unpin, captured: Captured, is_error: bool, say: Say) {
    let say_lines = |lines: Vec<String>| {
        if !lines.is_empty() {
            say.say(Progress::Output { lines, is_error });
        }
    };
    let mut unfinished = Vec::new();
    let mut room = MAX_OUTPUT_SIZE;
    let mut cut = false;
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
        if cut {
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
        cut = n > kept.len();
        if cut {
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
        let (end, skip) = match rest.iter().take(MAX_LINE + 1).position(|&b| b == b'\n') {
            Some(at) => (at, 1),
            None if rest.len() > MAX_LINE => (whole_characters(&rest[..MAX_LINE]), 0),
            None => break,
        };
        lines.push(to_line(&rest[..end]));
        start += end + skip;
    }
    bytes.drain(..start);
    lines
}

/// How much of `bytes` to take so that a character cut off at the end is
/// left whole for the next piece.
fn whole_characters(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        _ => bytes.len(),
    }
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

    /// One that starts commands itself, and one that has them started by
    /// systemd, for which a script stands in: it takes the options, puts back
    /// the dollars and waits for a process that is not its own.
    fn executors() -> [CommandExecutor; 2] {
        static SYSTEMD_RUN: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        let dir = SYSTEMD_RUN.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let script = r#"#!/bin/sh
until [ "$1" = -- ]; do
    case $1 in --setenv=*) export "${1#--setenv=}" ;; esac
    shift
done
shift
for arg; do
    shift
    set -- "$@" "$(printf %s "$arg" | sed 's/\$\$/$/g')"
done
exec setsid --fork --wait "$@"
"#;
            crate::utils::test_support::write_program(&dir.path().join("systemd-run"), script);
            dir
        });
        let systemd_run = Some(dir.path().join("systemd-run"));
        let outside = CommandExecutor {
            systemd_run,
            ..Default::default()
        };
        [CommandExecutor::default(), outside]
    }

    /// Run a command to its end, in both ways, and return the outcome with
    /// what it said.
    async fn run(command: &str) -> (ExecutedCommand, Vec<Progress>) {
        let [inside, outside] = executors();
        let inside = run_in(inside, command).await;
        let outside = run_in(outside, command).await;
        assert_eq!(together(&inside.1), together(&outside.1));
        assert_eq!(inside.0.stdout, outside.0.stdout);
        assert_eq!(inside.0.exit_code, outside.0.exit_code);
        inside
    }

    /// What was said, with each output in one piece: how many pieces it comes
    /// in depends on when it is read.
    fn together(said: &[Progress]) -> (Vec<&Progress>, [Vec<&String>; 2]) {
        let (mut rest, mut outputs) = (Vec::new(), [Vec::new(), Vec::new()]);
        for progress in said {
            match progress {
                Progress::Output { lines, is_error } => {
                    outputs[usize::from(*is_error)].extend(lines);
                }
                other => rest.push(other),
            }
        }
        (rest, outputs)
    }

    async fn run_in(executor: CommandExecutor, command: &str) -> (ExecutedCommand, Vec<Progress>) {
        let (report, mut said) = mpsc::unbounded_channel();
        let run = executor.admit("dev").unwrap();
        let device = StartedBy {
            name: Some("Ann's $HOME phone".to_string()),
            ..Default::default()
        };
        let result = executor.execute(&run, &device, "k", command, report).await;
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
        let run = executor.admit("dev").unwrap();
        let result = executor
            .execute(&run, &StartedBy::default(), "k", "echo a\0b", report)
            .await;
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
    async fn a_command_sees_who_started_it_and_its_dollars_are_its_own() {
        let (result, _) = run("a=$RUST_CONNECT_DEVICE_NAME; echo \"$a\" '$a' '$$'").await;
        assert_eq!(result.stdout, "Ann's $HOME phone $a $$\n");
    }

    /// As where there is no systemd to ask.
    #[tokio::test]
    async fn why_systemd_did_not_start_it_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let systemd_run = dir.path().join("systemd-run");
        let script = "#!/bin/sh\necho no bus >&2; exit 1\n";
        crate::utils::test_support::write_program(&systemd_run, script);
        let executor = CommandExecutor {
            systemd_run: Some(systemd_run),
            ..Default::default()
        };
        let (result, said) = run_in(executor, "true").await;
        assert!(!result.success);
        assert_eq!(said[1], output(&["no bus"], true));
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
        for executor in executors() {
            let dir = tempfile::tempdir().unwrap();
            let mark = dir.path().join("mark");
            let command = format!(
                "(sleep 1.5; echo late; touch '{}') & echo now",
                mark.display()
            );
            let start = std::time::Instant::now();
            let (report, mut reports) = mpsc::unbounded_channel();
            let run = executor.admit("dev").unwrap();
            let result = executor
                .execute(&run, &StartedBy::default(), "k", &command, report)
                .await;
            assert!(result.success);
            // The channel ends here, not when the program lets go of the output.
            let mut said = Vec::new();
            while let Some((_, progress)) = reports.recv().await {
                said.push(progress);
            }
            assert!(start.elapsed() < Duration::from_millis(1400));
            assert_eq!(said[1], output(&["now"], false));
            assert!(matches!(said.last(), Some(Progress::Finished { .. })));
            for _ in 0..500 {
                if mark.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(mark.exists(), "the background program did not survive");
        }
    }

    #[tokio::test]
    async fn test_output_of_the_whole_limit_is_not_marked_as_cut() {
        let command = format!("head -c {MAX_OUTPUT_SIZE} /dev/zero | tr '\\0' a");
        let (result, said) = run(&command).await;
        assert_eq!(result.stdout.len(), MAX_OUTPUT_SIZE);
        let marked = said.iter().any(
            |p| matches!(p, Progress::Output { lines, .. } if lines.iter().any(|l| l.contains("not shown"))),
        );
        assert!(!marked);
    }

    /// The shell ends at the first stop, what it started does not. That is
    /// still the same run, and the second stop reaches it. Two stops in a
    /// row count as two.
    #[tokio::test]
    async fn test_a_stop_is_not_done_until_all_the_command_started_is_gone() {
        for (at_once, executor) in [false, true, false, true]
            .into_iter()
            .zip(executors().into_iter().flat_map(|e| [e.clone(), e]))
        {
            let dir = tempfile::tempdir().unwrap();
            let pid = dir.path().join("pid");
            let command = format!(
                "(trap '' TERM; touch {0}.deaf; while :; do sleep 0.05; done) & echo $! > {0}; \
                 while [ ! -e {0}.deaf ]; do sleep 0.01; done; touch {0}.ready; wait",
                pid.display()
            );
            let run = executor.admit("dev").unwrap();
            let (report, _said) = mpsc::unbounded_channel();
            let device = StartedBy::default();
            let execute = executor.execute(&run, &device, "k", &command, report);
            let press = async {
                while !pid.with_extension("ready").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                executor.stop_all("dev");
                if !at_once {
                    tokio::time::sleep(Duration::from_millis(900)).await;
                    assert_eq!(executor.executed_commands().len(), 0, "not done yet");
                }
                executor.stop_all("dev");
            };
            let both = async { tokio::join!(execute, press) };
            let ended = tokio::time::timeout(Duration::from_secs(20), both).await;
            assert!(ended.is_ok(), "still running after two stops");
            let pid = std::fs::read_to_string(&pid).unwrap();
            let left = std::path::Path::new("/proc").join(pid.trim());
            assert!(!left.exists(), "{} is still there", left.display());
        }
    }

    #[tokio::test]
    async fn test_a_second_stop_ends_a_command_that_ignores_the_first() {
        for executor in executors() {
            let dir = tempfile::tempdir().unwrap();
            let mark = dir.path().join("asked");
            let command = format!(
                "trap 'touch {0}' TERM; echo ready; while :; do sleep 0.05; done",
                mark.display()
            );
            let run = executor.admit("dev").unwrap();
            let (report, mut said) = mpsc::unbounded_channel();
            let device = StartedBy::default();
            let execute = executor.execute(&run, &device, "k", &command, report);
            let press = async {
                while !matches!(said.recv().await, Some((_, Progress::Output { .. }))) {}
                executor.stop_all("dev");
                while !mark.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(executor.executed_commands().len(), 0, "still running");
                executor.stop_all("dev");
            };
            // The command never ends by itself: if the second stop does nothing,
            // fail instead of waiting for it.
            let both = async { tokio::join!(execute, press) };
            let ended = tokio::time::timeout(Duration::from_secs(20), both).await;
            let (result, ()) = ended.expect("still running after a second stop");
            assert!(!result.success, "ended by a signal");
        }
    }

    /// The phone can press Run and Stop before the command has started.
    #[tokio::test]
    async fn test_a_stop_before_the_start_is_not_lost() {
        let executor = CommandExecutor::default();
        let run = executor.admit("dev").unwrap();
        executor.stop_all("dev");
        let (report, mut said) = mpsc::unbounded_channel();
        // No program can be given a NUL, so trying to start this would put
        // an error between the start and the end.
        let result = executor
            .execute(&run, &StartedBy::default(), "k", "\0", report)
            .await;
        assert!(!result.success);
        said.recv().await.unwrap();
        let (_, end) = said.recv().await.unwrap();
        assert!(matches!(end, Progress::Finished { success: false, .. }));
    }

    #[test]
    fn test_only_so_many_run_at_once() {
        let executor = CommandExecutor::default();
        let mut runs: Vec<_> = (0..MAX_RUNNING).map(|_| executor.admit("a")).collect();
        assert!(runs.iter().all(Option::is_some));
        assert!(executor.admit("b").is_none());
        runs.pop();
        assert!(executor.admit("b").is_some(), "an ended run makes room");
    }

    /// The daemon going away takes the command with it and what that
    /// started, also when a stop has ended the shell already.
    #[tokio::test]
    async fn test_a_command_ends_with_the_daemon() {
        for (stopped, executor) in [false, true, false, true]
            .into_iter()
            .zip(executors().into_iter().flat_map(|e| [e.clone(), e]))
        {
            let dir = tempfile::tempdir().unwrap();
            let pids = dir.path().join("pids");
            let command = format!(
                "(trap '' TERM; touch {0}.deaf; while :; do sleep 0.05; done) & \
                 while [ ! -e {0}.deaf ]; do sleep 0.01; done; \
                 echo $$ $! > {0}.part; mv {0}.part {0}; wait",
                pids.display()
            );
            let run = executor.admit("dev").unwrap();
            let (report, _said) = mpsc::unbounded_channel();
            let task = {
                let executor = executor.clone();
                tokio::spawn(async move {
                    executor
                        .execute(&run, &StartedBy::default(), "k", &command, report)
                        .await
                })
            };
            while !pids.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let pids = std::fs::read_to_string(&pids).unwrap();
            let mut pids = pids.split_whitespace();
            let (shell, child) = (pids.next().unwrap(), pids.next().unwrap());
            assert!(!is_gone(child));
            if stopped {
                executor.stop_all("dev");
                wait_until_gone(shell).await;
                assert!(!is_gone(child));
            }
            task.abort();
            wait_until_gone(shell).await;
            wait_until_gone(child).await;
        }
    }

    fn is_gone(pid: &str) -> bool {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        status.is_empty() || status.contains("State:\tZ")
    }

    async fn wait_until_gone(pid: &str) {
        for _ in 0..500 {
            if is_gone(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{pid} is still running");
    }

    #[test]
    fn test_a_character_is_not_split_between_pieces() {
        let text = format!("{}é{}", "a".repeat(MAX_LINE - 1), "b".repeat(10));
        let mut bytes = text.clone().into_bytes();
        let mut pieces = take_lines(&mut bytes);
        pieces.extend(last_line(&mut bytes));
        assert_eq!(pieces.concat(), text);
        // What is not UTF-8 at all still moves on.
        let mut junk = vec![0xff; MAX_LINE + 1];
        assert_eq!(take_lines(&mut junk).len(), 1);
        assert_eq!(junk.len(), 1);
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
        let mut bytes = [vec![b'c'; MAX_LINE], b"\nd\n".to_vec()].concat();
        assert_eq!(take_lines(&mut bytes)[1..], ["d"], "no blank line between");
    }
}
