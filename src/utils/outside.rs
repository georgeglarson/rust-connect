//! Programs outside the service's sandbox
//!
//! Single Responsibility: start a program the way the user's session would,
//! where the packaged unit's limits would get in its way.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Set to `1` by the packaged unit: what is named here runs outside the
/// daemon's sandbox.
pub(crate) const OUTSIDE_ENV: &str = "RUST_CONNECT_MOUNT_OUTSIDE_SANDBOX";

pub(crate) fn is_wanted() -> bool {
    std::env::var_os(OUTSIDE_ENV).is_some_and(|v| v == "1")
}

/// `program args...`. In the packaged service the user's systemd runs it: a
/// program started by the daemon would see the daemon's read-only home and
/// end with it.
pub(crate) fn command(program: impl AsRef<OsStr>, args: &[OsString]) -> Command {
    if !is_wanted() {
        let mut command = Command::new(program);
        command.args(args);
        return command;
    }
    let mut command = Command::new("systemd-run");
    command.args(self::args(
        "rust-connect opens a file",
        program.as_ref(),
        args,
    ));
    command
}

/// It ends with the service. When that is restarted, systemd would start it
/// again as well, with nobody there who asked for it: once is all it gets.
const WITH_THE_SERVICE: [&str; 3] = [
    "--property=BindsTo=rust-connect.service",
    "--property=StartLimitIntervalSec=infinity",
    "--property=StartLimitBurst=1",
];

/// Like [`command`] in the packaged service, as a unit with a name, to stop
/// it by. It ends with the service.
pub(crate) fn unit(name: &str, description: &str, program: &str, args: &[OsString]) -> Command {
    let mut command = Command::new("systemd-run");
    command.arg(format!("--unit={name}"));
    command.args(WITH_THE_SERVICE);
    command.args(self::args(description, program.as_ref(), args));
    command
}

/// `program args...` with these variables, run by the user's systemd through
/// this `systemd-run`. It ends with the service.
pub(crate) fn with_the_service(
    systemd_run: &Path,
    description: &str,
    variables: impl Iterator<Item = (&'static str, String)>,
    program: &str,
    args: &[OsString],
) -> Command {
    let mut command = Command::new(systemd_run);
    command.args(WITH_THE_SERVICE);
    command.args(variables.map(|(name, value)| format!("--setenv={name}={value}")));
    command.args(self::args(description, program.as_ref(), args));
    command
}

/// Whether there is such a program.
pub(crate) fn finds(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let runs = |file: PathBuf| {
        std::fs::metadata(file).is_ok_and(|f| f.is_file() && f.permissions().mode() & 0o111 != 0)
    };
    std::env::split_paths(&path).any(|folder| runs(folder.join(program)))
}

/// Where this program is.
pub(crate) fn this_program() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(installed)
}

/// The program's path. Linux adds a word to it once an update has replaced
/// the program.
fn installed(program: PathBuf) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let path = program.as_os_str().as_bytes();
    match path.strip_suffix(b" (deleted)") {
        Some(path) => PathBuf::from(OsStr::from_bytes(path)),
        None => program,
    }
}

/// Have one of this program's own commands run, where it may write what the
/// packaged service may not.
pub(crate) async fn run_this_program(args: Vec<OsString>) {
    let Ok(program) = this_program() else {
        return;
    };
    let mut command = tokio::process::Command::from(command(program, &args));
    let ended = command.stdin(std::process::Stdio::null()).output().await;
    if !ended.as_ref().is_ok_and(|output| output.status.success()) {
        tracing::debug!(
            command = ?args.first(),
            ?ended,
            event = "own_command_failed",
            "A command of this program run outside the service failed"
        );
    }
}

/// Arguments that make `systemd-run` run `program args...` outside this
/// process's sandbox, with our stdin and output, and return its exit
/// status. `KillMode=process` leaves the sshfs that stays in the background
/// running after the command that started it has exited.
///
/// The description is fixed because the default one is the command line,
/// which holds a path from the phone, and older systemd writes it into a
/// unit file unescaped.
pub(crate) fn args(description: &str, program: &OsStr, args: &[OsString]) -> Vec<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut out: Vec<OsString> = [
        "--user",
        "--wait",
        "--pipe",
        "--collect",
        "--quiet",
        &format!("--description={description}"),
        "--property=KillMode=process",
        "--",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    // systemd replaces ${NAME} in a command line; a doubled dollar is a
    // plain one.
    let command = std::iter::once(program).chain(args.iter().map(|a| a.as_os_str()));
    out.extend(command.map(|arg| {
        let mut escaped = Vec::with_capacity(arg.len());
        for &b in arg.as_bytes() {
            if b == b'$' {
                escaped.push(b'$');
            }
            escaped.push(b);
        }
        OsString::from_vec(escaped)
    }));
    out
}

#[cfg(test)]
mod tests {
    use super::{finds, installed, unit, with_the_service};

    #[test]
    fn what_ends_with_the_service_does_not_start_again_with_it() {
        let named = unit("a", "b", "true", &[]);
        let unnamed = with_the_service("x".as_ref(), "b", std::iter::empty(), "true", &[]);
        for command in [named, unnamed] {
            let options: Vec<_> = command.get_args().take_while(|a| *a != "--").collect();
            for property in [
                "BindsTo=rust-connect.service",
                "StartLimitIntervalSec=infinity",
                "StartLimitBurst=1",
            ] {
                let option = format!("--property={property}");
                assert!(options.contains(&option.as_ref()), "{property}");
            }
        }
    }

    #[test]
    fn programs_are_found_by_name() {
        assert!(finds("sh"));
        assert!(!finds("no-such-program"));
    }

    #[test]
    fn an_update_does_not_hide_the_program() {
        for (says, is) in [
            ("/usr/bin/rust-connect (deleted)", "/usr/bin/rust-connect"),
            ("/a (deleted)/rust-connect", "/a (deleted)/rust-connect"),
        ] {
            assert_eq!(installed(says.into()).to_str(), Some(is));
        }
    }
}
