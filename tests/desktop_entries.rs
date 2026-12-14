//! The launcher, its icon and the file managers' entries, as installed.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn install(data: &Path, program: &[&str]) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/desktop/install.sh");
    let installed = Command::new(script).arg(data).args(program).status();
    assert!(installed.expect("runs").success());
}

const ENTRIES: [(&str, &str); 3] = [
    (
        "applications/io.github.georgeglarson.RustConnect.desktop",
        "%U",
    ),
    ("Thunar/sendto/rust-connect.desktop", "%F"),
    ("kio/servicemenus/rust-connect.desktop", "%F"),
];

#[test]
fn the_entries_start_the_installed_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (program, starts) in [
        (&[][..], "rust-connect"),
        (
            &["/home/a/bin/rust-connect"][..],
            "/home/a/bin/rust-connect",
        ),
    ] {
        install(dir.path(), program);
        for (entry, takes) in ENTRIES {
            let text = std::fs::read_to_string(dir.path().join(entry)).expect("installed");
            let exec: Vec<&str> = text.lines().filter(|l| l.starts_with("Exec=")).collect();
            assert_eq!(exec, [format!("Exec={starts} open {takes}")], "{entry}");
            assert!(text.contains("\nIcon=rust-connect\n"), "{entry}");
        }
    }
    let icon = "icons/hicolor/scalable/apps/rust-connect.svg";
    assert!(dir.path().join(icon).exists());
    let about = "metainfo/io.github.georgeglarson.RustConnect.metainfo.xml";
    let about = std::fs::read_to_string(dir.path().join(about)).expect("installed");
    assert!(about
        .contains("<launchable type=\"desktop-id\">io.github.georgeglarson.RustConnect.desktop<"));
    let menu = dir.path().join(ENTRIES[2].0);
    let mode = std::fs::metadata(menu).expect("there").permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "Plasma ignores it otherwise");
}

/// Where gettext is there to do it.
#[test]
fn what_is_installed_is_in_the_languages_there_are() {
    if Command::new("msggrep").arg("--version").output().is_err() {
        eprintln!("skipped: no gettext");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    install(dir.path(), &[]);
    let read = |file: &str| std::fs::read_to_string(dir.path().join(file)).expect("installed");
    let launcher = read(ENTRIES[0].0);
    let mut lines = launcher.lines();
    let comment = lines.find_map(|line| line.strip_prefix("Comment[de]="));
    let comment = comment.expect("in German");
    assert!(read(ENTRIES[2].0).contains("\nName[de]="));
    let about = read("metainfo/io.github.georgeglarson.RustConnect.metainfo.xml");
    assert!(about.contains("<summary xml:lang=\"de\">"), "{about}");
    let widget = "plasma/plasmoids/io.github.georgeglarson.RustConnect";
    let described = read(&format!("{widget}/metadata.json"));
    let described: serde_json::Value = serde_json::from_str(&described).expect("JSON");
    assert_eq!(described["KPlugin"]["Description[de]"], comment);
    let messages = "de/LC_MESSAGES/plasma_applet_io.github.georgeglarson.RustConnect.mo";
    let messages = format!("{widget}/contents/locale/{messages}");
    assert!(dir.path().join(messages).exists());
    let menu = dir.path().join("locale/de/LC_MESSAGES/rust-connect.mo");
    let menu = Command::new("msgunfmt").arg(menu).output().expect("runs");
    let menu = String::from_utf8_lossy(&menu.stdout);
    assert!(menu.contains("msgid \"Send to {device}\""), "{menu}");
}

/// What the program opens is what the desktop is told it opens.
#[test]
fn the_launcher_takes_the_links_this_program_knows() {
    let launcher = include_str!("../packaging/desktop/rust-connect.desktop");
    for scheme in ["tel", "sms", "kdeconnect"] {
        assert!(launcher.contains(&format!("x-scheme-handler/{scheme};")));
    }
}

/// With stand-ins for the file manager and for this program.
#[test]
fn the_file_managers_offer_the_devices_that_are_there() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipped: no python3");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    install(dir.path(), &[]);
    for manager in ["Nautilus", "Nemo", "Caja"] {
        let extension = format!("{}-python/extensions", manager.to_lowercase());
        let tried = Command::new("python3")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/file_manager_menu.py"))
            .arg(manager)
            .arg(dir.path().join(extension))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .expect("runs");
        let told = String::from_utf8_lossy(&tried.stderr);
        assert!(tried.status.success(), "{manager}: {told}");
    }
}

/// Where Plasma looks for widgets, and every file of it.
#[test]
fn the_panel_widget_is_where_plasma_finds_it() {
    const ID: &str = "io.github.georgeglarson.RustConnect";
    let dir = tempfile::tempdir().expect("tempdir");
    let old = dir.path().join("plasma/plasmoids").join(ID);
    let gone = old.join("contents/ui/Renamed.qml");
    std::fs::create_dir_all(gone.parent().expect("has one")).expect("made");
    std::fs::write(&gone, "of an older version").expect("written");
    install(dir.path(), &[]);
    let ours = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("packaging/plasma")
        .join(ID);
    for part in ["", "contents/ui", "contents/code"] {
        let names = |of: &Path| {
            let files = std::fs::read_dir(of.join(part)).expect("there");
            let mut names: Vec<_> = files.map(|f| f.expect("read").file_name()).collect();
            names.sort();
            names
        };
        assert_eq!(names(&old), names(&ours), "{part}");
    }
    let about = std::fs::read_to_string(old.join("metadata.json")).expect("installed");
    let about: serde_json::Value = serde_json::from_str(&about).expect("is JSON");
    assert_eq!(about["KPlugin"]["Id"], ID);
    // `org.kde.plasma.workspace.dbus` is as the widget needs it since then.
    assert_eq!(about["X-Plasma-API-Minimum-Version"], "6.2");
    let mode = std::fs::metadata(old.join("metadata.json")).expect("there");
    assert_eq!(mode.permissions().mode() & 0o777, 0o644);
}
