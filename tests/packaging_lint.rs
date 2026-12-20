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

/// The unit's value for every setting that is not a comment.
fn settings(unit: &str) -> Vec<&str> {
    unit.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

/// Audio players ask for realtime priority as they start. The sandbox must
/// refuse that with an error: a kill silenced the find-my-device alarm
/// (2026-12-11). A later line that denies the same calls would bring the
/// kill back.
#[test]
fn test_the_unit_refuses_realtime_requests_without_killing() {
    let unit = read("packaging/rust-connect.service");
    let naming: Vec<&str> = settings(&unit)
        .into_iter()
        .filter(|l| l.starts_with("SystemCallFilter=") && l.contains("@resources"))
        .collect();
    assert_eq!(naming, ["SystemCallFilter=~@resources:EPERM"]);
}

/// These take capabilities away, which a user's systemd may not do before
/// version 254 or under Ubuntu's AppArmor: the service of 0.6.0 did not start
/// on Debian 12, Ubuntu 22.04 and 24.04 (218/CAPABILITIES).
#[test]
fn test_the_unit_has_nothing_that_needs_capabilities() {
    let unit = read("packaging/rust-connect.service");
    for setting in settings(&unit) {
        let (name, value) = setting.split_once('=').unwrap_or((setting, ""));
        let needs = [
            "ProtectKernelModules",
            "ProtectKernelLogs",
            "ProtectClock",
            "CapabilityBoundingSet",
            "AmbientCapabilities",
            "PrivateDevices",
        ];
        assert!(
            !needs.contains(&name.trim()) || value.trim() == "no",
            "{setting} keeps it from starting"
        );
    }
}

/// Mounting happens outside the sandbox (src/plugins/sftp/mounter.rs), so
/// the unit must not carry exceptions for it: inside a user unit they never
/// worked, and they only weaken it.
#[test]
fn test_the_unit_has_no_exceptions_for_mounting() {
    let unit = read("packaging/rust-connect.service");
    let settings = settings(&unit);
    for wanted in [
        "Environment=RUST_CONNECT_MOUNT_OUTSIDE_SANDBOX=1",
        "NoNewPrivileges=yes",
        "RestrictSUIDSGID=yes",
        "SystemCallFilter=@system-service",
        "SystemCallFilter=~@privileged",
    ] {
        assert!(settings.contains(&wanted), "missing {wanted}");
    }
    assert!(!settings.iter().any(|l| l.contains("/dev/fuse")));
}

/// build-deb.sh makes the packaged copy from the main unit. The copy in the
/// repository must be what it would make.
#[test]
fn test_the_deb_unit_matches_the_main_unit() {
    let expected = read("packaging/rust-connect.service").replace(
        "ExecStart=%h/.local/bin/rust-connect",
        "ExecStart=/usr/bin/rust-connect",
    );
    let deb = read("packaging/deb/usr/lib/systemd/user/rust-connect.service");
    assert!(deb == expected, "copy packaging/rust-connect.service over");
}

/// A port outside of what the firewalls are told to open is one nobody can
/// connect to.
#[test]
fn test_firewall_entries_open_every_port_this_program_uses() {
    use rust_connect::protocol::types::{MAX_PORT, MIN_PORT};
    let used = [MIN_PORT, MAX_PORT];
    assert!(used.iter().all(|port| (1714..=1764).contains(port)));
    let firewalld = read("packaging/firewall/rust-connect.xml");
    let ufw = read("packaging/firewall/ufw");
    for protocol in ["tcp", "udp"] {
        assert!(firewalld.contains(&format!(r#"port="1714-1764" protocol="{protocol}""#)));
        assert!(ufw.contains(&format!("1714:1764/{protocol}")));
    }
    // A file in /etc that dpkg is not told of is overwritten by each update.
    let build = read("packaging/build-deb.sh");
    let conffiles = read("packaging/deb/DEBIAN/conffiles");
    for file in conffiles.lines() {
        assert!(build.contains(&format!("${{DEB_DIR}}{file}")), "{file}");
    }
    assert!(conffiles.contains("/etc/ufw/applications.d/rust-connect"));
}

/// With the default `KillMode=control-group`, a stop sends SIGTERM to the
/// daemon and its helpers (`wl-paste --watch`, `pactl subscribe`) at the
/// same moment. The helpers die first, and the daemon's watchers report
/// that as an unexpected exit ("Clipboard watcher stopped unexpectedly",
/// "pactl subscribe exited") on every restart. `mixed` sends SIGTERM to
/// the daemon alone and SIGKILLs whatever is left once it has exited.
#[test]
fn test_unit_stops_the_daemon_before_its_helpers() {
    let unit = read("packaging/rust-connect.service");
    let kill_modes: Vec<(&str, &str)> = settings_by_section(&unit)
        .into_iter()
        .filter_map(|(section, l)| l.strip_prefix("KillMode=").map(|v| (section, v)))
        .collect();
    assert_eq!(
        kill_modes,
        vec![("[Service]", "mixed")],
        "the unit must set KillMode=mixed exactly once, under [Service] (systemd ignores it anywhere else), so a stop reaches the daemon before its helpers"
    );
}

/// Every setting that is not a comment, with the section it sits in.
fn settings_by_section(unit: &str) -> Vec<(&str, &str)> {
    let mut section = "";
    let mut out = Vec::new();
    for line in settings(unit) {
        if line.starts_with('[') {
            section = line;
        } else {
            out.push((section, line));
        }
    }
    out
}

/// A file the user sends may be in /tmp (KDE's share window, a player's
/// picture, a copied file). A private /tmp hides those from the daemon,
/// and the send fails (found on Plasma, 2026-12-20). /tmp stays read-only
/// in the sandbox. The daemon's own temporary files go to a folder of its
/// own instead, owner-only, on disk (an upload can be large), emptied and
/// made before the sandbox forms: what an interrupted upload left there
/// does not pile up.
#[test]
fn test_the_daemon_sees_the_users_tmp_and_keeps_its_own_files_apart() {
    let unit = read("packaging/rust-connect.service");
    let settings = settings_by_section(&unit);
    let service: Vec<&str> = settings
        .iter()
        .filter(|(section, _)| *section == "[Service]")
        .map(|(_, line)| *line)
        .collect();
    assert!(
        !service.iter().any(|l| l.starts_with("PrivateTmp=")),
        "no private /tmp: {service:?}"
    );
    assert!(service.contains(&"ProtectSystem=strict"));
    assert!(service.contains(&"Environment=TMPDIR=%C/rust-connect/tmp"));
    let emptied = "ExecStartPre=+/usr/bin/rm -rf %C/rust-connect/tmp";
    let made = "ExecStartPre=+/usr/bin/install -d -m 0700 %C/rust-connect %C/rust-connect/tmp";
    let at = |line: &str| service.iter().position(|l| *l == line);
    assert!(
        at(emptied).is_some() && at(emptied) < at(made),
        "{service:?}"
    );
    let writable = service
        .iter()
        .find_map(|l| l.strip_prefix("ReadWritePaths="))
        .expect("ReadWritePaths");
    assert!(writable.split_whitespace().any(|p| p == "%C/rust-connect"));
}
