//! Packaging lint.
//!
//! rust-connect is a `systemd --user` unit. A `systemctl --global enable`
//! in the deb's postinst enables it for EVERY user manager on the host,
//! and that includes display-manager greeter users: on Fedora the
//! `gdm-greeter` user (tmpfs home) started its own daemon at every boot,
//! minted a fresh identity each time, dialed the paired phones, and held
//! port 1716 so the real user's daemon crash-looped until login
//! (2026-09-02 audit, laptop: 41 restarts in one boot). Enabling stays a
//! per-user act: `systemctl --user enable --now rust-connect.service`.

use std::path::Path;

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {}", path.display(), e))
}

/// 2026-09-06 audit C3: the unit set `Environment=RUST_LOG=info`, and
/// `EnvFilter::try_from_default_env` prefers `RUST_LOG` when present, so the
/// documented `log_level` config knob was dead under the unit and live
/// under `cargo run`. The unit must not pin the filter; `RUST_LOG` is the
/// operator's override, via a drop-in.
#[test]
fn test_unit_does_not_pin_rust_log() {
    let unit = read("packaging/rust-connect.service");
    let offending: Vec<&str> = unit
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter(|l| l.trim_start().starts_with("Environment=") && l.contains("RUST_LOG"))
        .collect();
    assert!(
        offending.is_empty(),
        "the unit must not set RUST_LOG (it shadows config `log_level`): {:?}",
        offending
    );
}

#[test]
fn test_deb_postinst_never_enables_the_unit_for_every_user() {
    let postinst = read("packaging/deb/DEBIAN/postinst");
    let offending: Vec<&str> = postinst
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter(|l| l.contains("--global") && l.contains("enable"))
        .collect();
    assert!(
        offending.is_empty(),
        "postinst must not `systemctl --global enable` the user unit (greeter users would run it): {:?}",
        offending
    );
}

/// The shown-notification memory lives in the runtime directory, and the
/// unit's sandbox must let the daemon write there — otherwise the memory
/// is lost at every start and the phone's whole notification list pops
/// again. The directory must exist before the sandbox forms (it is
/// created owner-only) and be writable inside it.
///
/// The command that creates it must run OUTSIDE the sandbox: the
/// runtime directory is not writable inside it, so a plain
/// `ExecStartPre=` fails and the unit dies with status=226/NAMESPACE.
fn unit_creates_the_memory_directory(unit: &str) -> bool {
    unit.lines().any(|l| {
        l.trim_start().starts_with("ExecStartPre=+")
            && l.contains("install -d -m 0700 %t/rust-connect")
    })
}

#[test]
fn test_the_unit_lets_the_daemon_write_the_notification_memory() {
    let unit = read("packaging/rust-connect.service");
    assert!(
        unit.lines().any(|l| {
            l.trim_start().starts_with("ReadWritePaths=") && l.contains("%t/rust-connect")
        }),
        "ReadWritePaths must include %t/rust-connect"
    );
    assert!(
        unit_creates_the_memory_directory(&unit),
        "the unit must create the memory directory, owner-only, outside the sandbox, before the sandbox forms"
    );
}

/// The lint must catch a unit that runs the command inside the sandbox:
/// the runtime directory is not writable there, so the unit would die
/// with status=226/NAMESPACE and the memory would be lost at every
/// start.
#[test]
fn test_the_lint_catches_a_unit_that_creates_the_directory_inside_the_sandbox() {
    let unit = read("packaging/rust-connect.service");
    let inside_the_sandbox = unit.replace("ExecStartPre=+", "ExecStartPre=");
    assert!(
        !unit_creates_the_memory_directory(&inside_the_sandbox),
        "the lint must catch a unit that creates the memory directory inside the sandbox"
    );
}
