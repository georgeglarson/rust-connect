//! `SessionAddressBook` against the real Evolution Data Server: a contact
//! written to its address book is read back.
//!
//! On a session bus of its own, with a home of its own, so that neither
//! this test nor the server it starts touches the address book of whoever
//! runs it. Both are set for the WHOLE PROCESS before any connection exists
//! (edition 2021, so `set_var` is safe), which is why this file is its own
//! test process and must stay the only test here.
//!
//! Skips cleanly (passes) when dbus-daemon or the server is not installed.

use std::io::BufRead;
use std::process::{Child, Command, Stdio};

use rust_connect::plugins::contacts::{AddressBook, SessionAddressBook};

const SERVER: &str = "org.gnome.evolution.dataserver";

/// What the bus started ends with it.
struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_bus() -> Option<(Bus, String)> {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take().expect("piped");
    let bus = Bus(child);
    let mut address = String::new();
    std::io::BufReader::new(stdout)
        .read_line(&mut address)
        .expect("its address");
    Some((bus, address.trim().to_string()))
}

#[tokio::test]
async fn a_contact_in_the_desktops_address_book_is_read() {
    let home = tempfile::tempdir().expect("tempdir");
    for (name, folder) in [
        ("HOME", "home"),
        ("XDG_DATA_HOME", "home/data"),
        ("XDG_CONFIG_HOME", "home/config"),
        ("XDG_CACHE_HOME", "home/cache"),
        ("XDG_RUNTIME_DIR", "run"),
    ] {
        let folder = home.path().join(folder);
        std::fs::create_dir_all(&folder).expect("folder");
        std::env::set_var(name, folder);
    }
    for display in ["DISPLAY", "WAYLAND_DISPLAY"] {
        std::env::remove_var(display);
    }
    // Nothing of the desktop it would look for.
    std::env::set_var("GIO_USE_VFS", "local");
    std::env::set_var("GSETTINGS_BACKEND", "memory");
    let Some((_bus, address)) = start_bus() else {
        eprintln!("skipped: no dbus-daemon");
        return;
    };
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address);

    let files = home.path().join("home/data/kpeoplevcard");
    std::fs::create_dir_all(&files).expect("folder");
    let card = "BEGIN:VCARD\nVERSION:3.0\nFN:From A File\nEND:VCARD\n";
    std::fs::write(files.join("a.vcf"), card).expect("written");

    let bus = zbus::Connection::session().await.expect("bus");
    let dbus = zbus::fdo::DBusProxy::new(&bus).await.expect("dbus");
    let names = dbus.list_activatable_names().await.expect("names");
    let start = format!("{SERVER}.AddressBook");
    let Some(factory) = names.iter().find(|name| name.starts_with(&start)) else {
        eprintln!("skipped: Evolution Data Server is not installed");
        return;
    };
    let path = "/org/gnome/evolution/dataserver/AddressBookFactory";
    let interface = format!("{SERVER}.AddressBookFactory");
    let factory = zbus::Proxy::new(&bus, factory.to_string(), path, interface)
        .await
        .expect("factory");
    // The one that is there from the start.
    let (path, name): (String, String) = factory
        .call("OpenAddressBook", &("system-address-book",))
        .await
        .expect("a book");
    let book = zbus::Proxy::new(&bus, name, path, start)
        .await
        .expect("the book");
    book.call_method("Open", &()).await.expect("opened");
    let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:From The Book\r\nEND:VCARD";
    book.call_method("CreateContacts", &(vec![card], 0_u32))
        .await
        .expect("written");

    let vcards = SessionAddressBook::default().vcards().await;
    let has = |name: &str| vcards.iter().any(|card| card.contains(name));
    assert_eq!(vcards.len(), 2, "{vcards:?}");
    assert!(
        has("FN:From A File") && has("FN:From The Book"),
        "{vcards:?}"
    );
}
