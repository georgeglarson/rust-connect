//! The programs behind a virtual monitor
//!
//! Single Responsibility: run KRDP, which makes a monitor and lets one
//! device see it, and find what shows such a monitor here.

use std::ffi::OsString;
use std::future::Future;
use std::io::Result;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::certificate::{self, Certificate};
use crate::plugins::share::{UrlOpener, XdgOpenUrlOpener};
use crate::utils::outside;
use crate::utils::screens::{self, Screen};

pub(super) const USER: &str = "user";

const SERVER: &str = "krdpserver";

/// KDE's own, which need not be the default for such links.
const VIEWER: &str = "krdc";

/// How often it looks whether the server is ready.
const LOOK: Duration = Duration::from_millis(100);

/// A server that was told to end and does not is ended the hard way.
const STUCK: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ended {
    /// It was asked to.
    Stopped,
    Failed {
        crashed: bool,
        why: String,
    },
}

/// Tells the device. Whether that worked.
pub(super) type Ready<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// What the plugin needs of this computer.
#[async_trait::async_trait]
pub(crate) trait Desktop: Send + Sync {
    fn has_server(&self) -> bool;

    /// Whether a program here opens links of this kind.
    async fn opens(&self, scheme: &str) -> bool;

    async fn open(&self, url: &str) -> bool;

    fn screens(&self) -> Result<Vec<Screen>>;

    /// Whether a program waits for connections there.
    fn is_taken(&self, port: u16) -> bool;

    /// Have a monitor until `stop`. `ready` is done once it can be seen.
    async fn serve(
        &self,
        screen: &str,
        port: u16,
        password: &str,
        ready: Ready<'_>,
        stop: &CancellationToken,
    ) -> Ended;
}

pub(crate) struct ThisDesktop {
    /// Where the certificate of its monitors is kept.
    pub(crate) folder: PathBuf,
}

#[async_trait::async_trait]
impl Desktop for ThisDesktop {
    fn has_server(&self) -> bool {
        outside::finds(SERVER)
    }

    async fn opens(&self, scheme: &str) -> bool {
        outside::finds(VIEWER) || is_opened_by_default(scheme).await
    }

    async fn open(&self, url: &str) -> bool {
        let scheme = url.split(':').next().unwrap_or_default();
        if !outside::finds(VIEWER) || is_opened_by_default(scheme).await {
            return XdgOpenUrlOpener.open(url).await;
        }
        let mut viewer = Command::from(outside::command(VIEWER, &[url.into()]));
        viewer.stdin(Stdio::null()).stdout(Stdio::null());
        match viewer.stderr(Stdio::null()).spawn() {
            Ok(mut child) => {
                tokio::spawn(async move { child.wait().await });
                true
            }
            Err(e) => {
                warn!(error = %e, event = "viewer_not_started", "Could not start KRDC");
                false
            }
        }
    }

    fn screens(&self) -> Result<Vec<Screen>> {
        screens::of_this_computer()
    }

    fn is_taken(&self, port: u16) -> bool {
        is_taken(port)
    }

    async fn serve(
        &self,
        screen: &str,
        port: u16,
        password: &str,
        ready: Ready<'_>,
        stop: &CancellationToken,
    ) -> Ended {
        let desktop = std::env::var_os("XDG_CURRENT_DESKTOP");
        let is_plasma = desktop.is_some_and(|d| d.eq_ignore_ascii_case("KDE"));
        let certificate = match certificate::of(self.folder.clone()).await {
            Ok(certificate) => certificate,
            Err(e) => {
                return Ended::Failed {
                    crashed: false,
                    why: format!("There is no certificate for KRDP: {e}"),
                }
            }
        };
        let args = arguments(screen, port, password, is_plasma, &certificate);
        let unit = outside::is_wanted().then(|| format!("rust-connect-monitor-{port}"));
        let command = match &unit {
            Some(unit) => outside::unit(unit, "rust-connect makes a monitor", "env", &args),
            None => outside::command("env", &args),
        };
        let is_ready = || is_taken(port);
        run(command.into(), unit.as_deref(), is_ready, ready, stop).await
    }
}

async fn is_opened_by_default(scheme: &str) -> bool {
    let mut asks = Command::new("xdg-mime");
    asks.args(["query", "default"]);
    asks.arg(format!("x-scheme-handler/{scheme}"));
    let answer = asks.stdin(Stdio::null()).output().await;
    answer.is_ok_and(|answer| !answer.stdout.trim_ascii().is_empty())
}

/// What `env` is given. As virtualmonitorplugin.cpp:234-255, with a
/// certificate, without which KRDP ends unless the user has set it up in
/// Plasma. It takes the password nowhere else, so other users of this
/// computer can see it while it runs.
fn arguments(
    screen: &str,
    port: u16,
    password: &str,
    is_plasma: bool,
    certificate: &Certificate,
) -> Vec<OsString> {
    let port = port.to_string();
    // Otherwise it tells only the journal why it ends.
    let mut arguments = vec!["QT_FORCE_STDERR_LOGGING=1", SERVER];
    arguments.extend(["--virtual-monitor", screen, "--username", USER]);
    arguments.extend(["--password", password, "--port", &port]);
    if is_plasma {
        arguments.push("--plasma");
    }
    let mut arguments: Vec<_> = arguments.into_iter().map(OsString::from).collect();
    for (name, file) in [
        ("--certificate", &certificate.file),
        ("--certificate-key", &certificate.key),
    ] {
        arguments.extend([name.into(), file.into()]);
    }
    arguments
}

/// `unit` is that of the program, where systemd runs it.
async fn run(
    mut command: Command,
    unit: Option<&str>,
    is_ready: impl Fn() -> bool,
    ready: Ready<'_>,
    stop: &CancellationToken,
) -> Ended {
    command.stdin(Stdio::null()).stdout(Stdio::null());
    command.stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return Ended::Failed {
                crashed: false,
                why: format!("KRDP did not start: {e}"),
            }
        }
    };
    let said = tokio::spawn(last_words(child.stderr.take()));
    let watch = async {
        // The desktop may ask the user first.
        while !is_ready() {
            tokio::time::sleep(LOOK).await;
        }
        if ready.await {
            std::future::pending::<()>().await;
        }
    };
    let status = tokio::select! {
        status = child.wait() => status,
        () = stop.cancelled() => {
            end(&mut child, unit).await;
            return Ended::Stopped;
        }
        () = watch => {
            end(&mut child, unit).await;
            return Ended::Failed {
                crashed: false,
                why: text!("The device could not be told.").to_string(),
            };
        }
    };
    let said = said.await.unwrap_or_default();
    info!(?status, said, event = "krdp_ended", "KRDP ended");
    // What a shell and systemd make of a signal is a number above 128.
    let code = status.ok().and_then(|status| status.code());
    Ended::Failed {
        crashed: code.is_none_or(|code| code > 128),
        why: match said.lines().rfind(|line| !line.trim().is_empty()) {
            Some(line) => format!("KRDP ended: {}", line.trim()),
            None => text!("KRDP ended and did not say why.").to_string(),
        },
    }
}

async fn end(child: &mut Child, unit: Option<&str>) {
    if let Some(unit) = unit {
        let mut systemctl = Command::new("systemctl");
        let asked = systemctl.args(["--user", "stop", unit]).output().await;
        if let Err(e) = asked {
            warn!(error = %e, unit, event = "monitor_not_stopped", "Could not stop KRDP");
        }
    } else if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        if let Some(pid) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
    }
    if tokio::time::timeout(STUCK, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

/// The end of what it says.
async fn last_words(from: Option<tokio::process::ChildStderr>) -> String {
    const KEPT: usize = 2048;
    let Some(mut from) = from else {
        return String::new();
    };
    let mut said = Vec::new();
    let mut part = [0; 1024];
    while let Ok(length @ 1..) = from.read(&mut part).await {
        said.extend_from_slice(&part[..length]);
        let over = said.len().saturating_sub(KEPT);
        said.drain(..over);
    }
    String::from_utf8_lossy(&said).into_owned()
}

/// Looked up, as to try it would take the port from the server.
fn is_taken(port: u16) -> bool {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(table).ok())
        .any(|table| listens(&table, port))
}

fn listens(table: &str, port: u16) -> bool {
    let end = format!(":{port:04X}");
    table.lines().skip(1).any(|line| {
        let mut columns = line.split_whitespace().skip(1);
        let is_there = columns.next().is_some_and(|at| at.ends_with(&end));
        is_there && columns.nth(1) == Some("0A")
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn it_is_asked_for_the_screen_of_the_device() {
        let certificate = Certificate {
            file: "/c".into(),
            key: "/k".into(),
        };
        let given = arguments("1920x1080@1.5", 5902, "secret", true, &certificate);
        let expected = "QT_FORCE_STDERR_LOGGING=1 krdpserver --virtual-monitor 1920x1080@1.5 --username user --password secret --port 5902 --plasma --certificate /c --certificate-key /k";
        assert_eq!(given.join(" ".as_ref()), expected);
        let given = arguments("1x1@1", 5902, "secret", false, &certificate);
        assert!(!given.contains(&"--plasma".into()));
    }

    #[test]
    fn a_port_is_taken_while_a_program_listens_there() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(is_taken(port));
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let of_client = client.local_addr().unwrap().port();
        assert!(!is_taken(of_client), "it only talks there");
    }

    #[tokio::test]
    async fn it_is_told_once_it_is_ready_and_ends_when_asked() {
        let folder = tempfile::tempdir().unwrap();
        let (up, down) = (folder.path().join("up"), folder.path().join("down"));
        let script = format!(
            "trap 'touch {}; exit' TERM; touch {}; while :; do sleep 0.05; done",
            down.display(),
            up.display()
        );
        let stop = CancellationToken::new();
        let told = AtomicBool::new(false);
        let ready = Box::pin(async {
            assert!(up.exists(), "too early");
            told.store(true, Ordering::SeqCst);
            stop.cancel();
            true
        });
        let ended = run(shell(&script), None, || up.exists(), ready, &stop).await;
        assert_eq!(ended, Ended::Stopped);
        assert!(told.load(Ordering::SeqCst));
        assert!(down.exists(), "it could end in its own way");
    }

    /// Nobody would ever look at it.
    #[tokio::test]
    async fn it_ends_when_the_device_cannot_be_told() {
        let folder = tempfile::tempdir().unwrap();
        let down = folder.path().join("down");
        let script = format!(
            "trap 'touch {}; exit' TERM; while :; do sleep 0.05; done",
            down.display()
        );
        let stop = CancellationToken::new();
        let untold = Box::pin(async {
            // Until the shell has read its first line.
            tokio::time::sleep(Duration::from_millis(300)).await;
            false
        });
        let ended = run(shell(&script), None, || true, untold, &stop).await;
        let why = text!("The device could not be told.").to_string();
        assert_eq!(
            ended,
            Ended::Failed {
                crashed: false,
                why
            }
        );
        assert!(down.exists());
    }

    #[tokio::test]
    async fn why_it_ended_is_what_it_said_last() {
        let stop = CancellationToken::new();
        for (script, crashed, why) in [
            (
                "echo a >&2; echo ' no screen ' >&2; echo >&2; exit 1",
                false,
                "KRDP ended: no screen",
            ),
            ("kill -SEGV $$", true, "KRDP ended and did not say why."),
            ("exit 139", true, "KRDP ended and did not say why."),
        ] {
            let never = Box::pin(async { panic!("never ready") });
            let ended = run(shell(script), None, || false, never, &stop).await;
            let why = why.to_string();
            assert_eq!(ended, Ended::Failed { crashed, why });
        }
        let never = Box::pin(async { true });
        let none = run(Command::new("/no/such"), None, || false, never, &stop).await;
        assert!(matches!(none, Ended::Failed { crashed: false, .. }));
    }
}
