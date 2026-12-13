#![allow(clippy::unwrap_used)]

use serde_json::{json, Value};

use super::*;
use crate::plugins::desktop_popup::fake::until;

const PHONE: &str = "contacts-phone-aaaaaaaaaaaaaaaaaaa";

/// What the plugin asks for next, if anything.
async fn receives(plugin: &ContactsPlugin, kind: &str, body: Value) -> Option<Value> {
    let packet = Packet::new(format!("kdeconnect.contacts.response_{kind}"), body);
    let answer = plugin.handle_packet(PHONE, packet).await.unwrap()?;
    let mut uids = answer[0].body["uids"].clone();
    uids.as_array_mut().unwrap().sort_by_key(Value::to_string);
    Some(uids)
}

fn card(name: &str) -> String {
    format!("BEGIN:VCARD\nVERSION:2.1\nFN:{name}\nEND:VCARD")
}

fn names(plugin: &ContactsPlugin) -> Vec<String> {
    let contacts = plugin.get_contacts(PHONE);
    contacts.into_iter().filter_map(|c| c.name).collect()
}

/// The files are written in the background.
async fn next_run(folder: &std::path::Path, wanted: &[&str]) -> ContactsPlugin {
    let run = || ContactsPlugin::new().with_folder(folder.to_path_buf());
    let mut plugin = run();
    until(|| {
        plugin = run();
        names(&plugin) == wanted
    })
    .await;
    plugin
}

#[tokio::test]
async fn contacts_are_files_that_the_next_run_starts_with() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = next_run(dir.path(), &[]).await;
    let report = json!({ "uids": ["1", "a/2"], "1": "10", "a/2": "20" });
    let asked = receives(&plugin, "uids_timestamps", report.clone()).await;
    assert_eq!(asked, Some(json!(["1", "a/2"])));
    let cards = json!({ "uids": ["1", "a/2"], "1": card("Ann"), "a/2": card("Ben") });
    receives(&plugin, "vcards", cards).await;
    plugin.on_disconnected(PHONE).await;
    assert_eq!(names(&plugin), ["Ann", "Ben"]);

    let plugin = next_run(dir.path(), &["Ann", "Ben"]).await;
    let file = plugin.folder_of(PHONE).unwrap().join("1.vcf");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), card("Ann"));
    // Nothing has changed, so there is nothing to fetch.
    assert_eq!(receives(&plugin, "uids_timestamps", report).await, None);

    // 1 has changed, and its card does not come before this run ends.
    let report = json!({ "uids": ["1"], "1": "11" });
    let asked = receives(&plugin, "uids_timestamps", report.clone()).await;
    assert_eq!(asked, Some(json!(["1"])));
    let plugin = next_run(dir.path(), &["Ann"]).await;
    let asked = receives(&plugin, "uids_timestamps", report.clone()).await;
    assert_eq!(asked, Some(json!(["1"])), "asked for again");
    let changed = json!({ "uids": ["1"], "1": card("Anna") });
    receives(&plugin, "vcards", changed).await;
    assert_eq!(receives(&plugin, "uids_timestamps", report).await, None);
    let plugin = next_run(dir.path(), &["Anna"]).await;
    let held = plugin.devices.read().unwrap()[PHONE].total_vcard_bytes;
    assert_eq!(held, card("Anna").len());

    // It was deleted and is back, as it was.
    let none = json!({ "uids": [] });
    assert_eq!(receives(&plugin, "uids_timestamps", none).await, None);
    let report = json!({ "uids": ["1"], "1": "11" });
    let asked = receives(&plugin, "uids_timestamps", report).await;
    assert_eq!(asked, Some(json!(["1"])));

    plugin.forget(PHONE).await;
    assert!(names(&plugin).is_empty());
    until(|| !file.exists()).await;
}

struct Book;

#[async_trait::async_trait]
impl AddressBook for Book {
    async fn vcards(&self) -> Vec<String> {
        vec![card("Cleo")]
    }
}

#[tokio::test]
async fn a_device_can_use_the_contacts_of_this_computer() {
    let settings = Arc::new(super::super::DeviceSettingsStore::default());
    let events = Arc::new(super::super::events::PluginEventBroadcaster::new(
        8, "plugin",
    ));
    let mut told = events.subscribe();
    let plugin = ContactsPlugin::with_events(events).with_device_settings(settings.clone());
    plugin.set_address_book(Arc::new(Book));
    assert_eq!(plugin.on_connected(PHONE).len(), 1);

    let from = ContactsFrom::Computer;
    let set = settings.change(PHONE, |s| s.contacts_from = from).await;
    set.unwrap();
    assert!(plugin.on_connected(PHONE).is_empty(), "no need for its own");
    assert!(names(&plugin).is_empty(), "not read yet");
    told.recv().await.unwrap();
    assert_eq!(names(&plugin), ["Cleo"]);
    let uid = &plugin.get_contacts(PHONE)[0].uid;
    let one = plugin.get_contact(PHONE, uid).and_then(|c| c.name);
    assert_eq!(one.as_deref(), Some("Cleo"));
    assert!(plugin.get_contact(PHONE, "none").is_none());
    let other = "contacts-other-aaaaaaaaaaaaaaaaaaa";
    assert!(plugin.get_contacts(other).is_empty());
}
