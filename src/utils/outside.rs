//! Programs outside the service's sandbox
//!
//! Single Responsibility: start a program the way the user's session would,
//! where the packaged unit's limits would get in its way.

use std::ffi::{OsStr, OsString};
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
