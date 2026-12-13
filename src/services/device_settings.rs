//! Per-device settings changes
//!
//! Single Responsibility: check a change to a device's settings and apply
//! it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::app::AppState;
use crate::device::types::{DeviceEvent, DeviceId};
use crate::plugins::mpris::PLUGIN_NAME as MPRIS;
use crate::plugins::plugin::Plugin;
use crate::plugins::share::folder;
use crate::plugins::shareinputdevices::PLUGIN_NAME as SHARE_INPUT;
use crate::plugins::{CommandEntry, DeviceSettings, DeviceSettingsChange};
use crate::utils::errors::{Error, Result};

/// Apply `change` and answer the settings it left. A folder that cannot be
/// written to, or a sound that cannot be read, is refused here, while
/// someone is there to read why.
pub async fn change_device_settings(
    state: &Arc<AppState>,
    device_id: &DeviceId,
    mut change: DeviceSettingsChange,
) -> Result<DeviceSettings> {
    // Checked and expanded; an empty path, the default, has nothing to check.
    if let Some(sound) = change.ring_sound.as_mut().filter(|s| !s.is_empty()) {
        *sound = readable_file(sound).await?;
    }
    if change.battery_at.is_some_and(|percent| percent > 99) {
        return Err(Error::InvalidRequest(
            "battery_at is a percentage up to 99, or 0 for none".to_string(),
        ));
    }
    if change
        .clipboard_max_mb
        .is_some_and(|mb| !(1..=100_000).contains(&mb))
    {
        return Err(Error::InvalidRequest(
            "clipboard_max_mb is a size from 1 to 100000 MB".to_string(),
        ));
    }
    for (app, change) in &change.notify_apps {
        let except = change.except.as_deref().unwrap_or_default();
        if let Err(e) = regex::Regex::new(except) {
            return Err(Error::InvalidRequest(format!(
                "not a regular expression for {app:?}: {e}"
            )));
        }
    }
    for (key, command) in &change.commands {
        // A command cannot hold a NUL, and the phone shows nothing for an
        // empty name.
        let unusable = |text: &str| text.trim().is_empty() || text.contains('\0');
        let Some(CommandEntry { name, command }) = command else {
            continue;
        };
        if [key, name, command].iter().any(|text| unusable(text)) {
            return Err(Error::InvalidRequest(format!(
                "a command needs a key, a name and what to run: {name:?}"
            )));
        }
    }
    let commands_changed = !change.commands.is_empty();
    // Last: it creates the folder.
    if let Some(folder) = change.receive_folder.as_mut().filter(|f| !f.is_empty()) {
        let name = state.registry.get(device_id).await?.name;
        *folder = usable_folder(folder, &name).await?;
    }
    // In a task of its own, like a switch change: a client that hangs up
    // does not stop it halfway.
    let state = Arc::clone(state);
    let device_id = device_id.clone();
    tokio::spawn(async move {
        // The lock a removal takes too: a device removed meanwhile gets
        // no settings, which would be back if it were seen again.
        let _transition = state.plugin_switches.begin_transition(&device_id).await;
        state.registry.get(&device_id).await?;
        let before = state.device_settings.get(&device_id);
        let settings = state
            .device_settings
            .change(&device_id, |settings| change.apply(settings))
            .await?;
        if commands_changed && state.pairing_handler.is_paired(&device_id).await {
            state.plugins.runcommand.send_command_list(&device_id).await;
        }
        if settings.contacts_from != before.contacts_from {
            let contacts = &state.plugins.contacts;
            contacts.announce_change(&device_id);
            // The phone's, if those are wanted now.
            for packet in contacts.on_connected(&device_id) {
                // One that is away is asked when it is back.
                let _ = state
                    .connection_manager
                    .send_packet(&device_id, &packet)
                    .await;
            }
        }
        if settings.share_players != before.share_players {
            state.plugins.mpris.send_player_list(&device_id).await;
        }
        for (plugin, changed) in [
            (
                "clipboard",
                settings.clipboard_send != before.clipboard_send,
            ),
            (SHARE_INPUT, settings.screen_edge != before.screen_edge),
            (MPRIS, settings.show_players != before.show_players),
        ] {
            if changed {
                // The plugin looks at its devices again, as when it is
                // switched.
                state
                    .broadcaster
                    .broadcast(DeviceEvent::PluginSettingsChanged {
                        enabled: state.plugin_switches.is_enabled(plugin, &device_id),
                        plugin: plugin.to_string(),
                        device_id: device_id.clone(),
                    });
            }
        }
        Ok(settings)
    })
    .await
    .map_err(|e| Error::Internal(format!("the settings change stopped: {e}")))?
}

/// `path` in full: it must be absolute, or start with `~/`.
fn full_path(path: &str) -> Result<PathBuf> {
    let full = match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .ok_or_else(|| Error::InvalidRequest("no home directory for ~".to_string()))?
            .join(rest),
        None => PathBuf::from(path),
    };
    if full.is_absolute() {
        Ok(full)
    } else {
        Err(Error::InvalidRequest(format!(
            "the path must be a full one, or start with ~/: {path:?}"
        )))
    }
}

fn kept(path: PathBuf) -> Result<String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| Error::InvalidRequest("the path is not UTF-8".to_string()))
}

/// `file` as it is kept, once it was opened.
pub(super) async fn readable_file(file: &str) -> Result<String> {
    let path = full_path(file)?;
    let refused = |why: &dyn std::fmt::Display| {
        Error::InvalidRequest(format!("cannot read {}: {why}", path.display()))
    };
    // Asked first: opening a pipe would wait for someone to write to it.
    let metadata = tokio::fs::metadata(&path).await.map_err(|e| refused(&e))?;
    if !metadata.is_file() {
        return Err(refused(&"it is not a file"));
    }
    tokio::fs::File::open(&path)
        .await
        .map_err(|e| refused(&e))?;
    kept(path)
}

/// `folder` as it is kept, once a file could be written there. The device's
/// name is filled in anew for every file, as it may change.
async fn usable_folder(folder: &str, name: &str) -> Result<String> {
    let set = kept(full_path(folder)?)?;
    let writable = async {
        tokio::fs::create_dir_all(folder::set_up(&set)).await?;
        folder::usable(&set, name).await
    };
    writable.await.map_err(|e| {
        let path = folder::of_device(&set, name);
        Error::InvalidRequest(not_writable(&path, folder::set_up(&set), &e))
    })?;
    Ok(set)
}

/// Why the folder at `path` was refused, and for the packaged service, which
/// may write to few places, how to allow it: with all of `set_up`, as the
/// device's name in it may change.
fn not_writable(path: &Path, set_up: &Path, error: &std::io::Error) -> String {
    let refused = format!("cannot write to {path:?}: {error}");
    if error.kind() == std::io::ErrorKind::ReadOnlyFilesystem {
        format!(
            "{refused}. The rust-connect service may only write in the home directory. To allow \
             {set_up:?}, create it, run `systemctl --user edit rust-connect`, add the lines \
             [Service] and ReadWritePaths=\"-{}\", and restart rust-connect",
            systemd_quoted(set_up)
        )
    } else {
        refused
    }
}

/// `path` as it goes between double quotes in a unit file, where `%`
/// starts a specifier.
fn systemd_quoted(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_folder_is_created_and_kept_in_full() {
        let dir = tempfile::tempdir().expect("tempdir");
        let new = dir.path().join("phones/%1");
        let kept = usable_folder(new.to_str().expect("utf-8"), "S21")
            .await
            .expect("usable");
        assert_eq!(Path::new(&kept), new);
        let created = dir.path().join("phones/S21");
        assert_eq!(std::fs::read_dir(&created).expect("created").count(), 0);
    }

    #[tokio::test]
    async fn a_folder_nothing_can_be_written_to_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("file");
        std::fs::write(&file, "x").expect("write");
        for folder in [
            "pictures",
            "../x",
            "~other/x",
            file.to_str().expect("utf-8"),
        ] {
            let refused = usable_folder(folder, "S21").await;
            assert!(
                matches!(refused, Err(Error::InvalidRequest(_))),
                "{folder}: {refused:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_contacts_of_the_phone_are_asked_for_when_they_are_wanted_again() {
        use crate::api::handlers::device_tests::{
            connect_paired_peer, test_state, OUR_ID, PEER_ID,
        };
        use crate::plugins::device_settings::ContactsFrom;
        let (state, _dir) = test_state();
        let (phone, _task, _other) = connect_paired_peer(&state).await;
        let kind = crate::device::DeviceType::Phone;
        let device = crate::device::Device::new(PEER_ID.to_string(), "S21".to_string(), kind, 8);
        state.registry.add(device).await.expect("added");
        for from in [ContactsFrom::Computer, ContactsFrom::Phone] {
            let change = DeviceSettingsChange {
                contacts_from: Some(from),
                ..Default::default()
            };
            change_device_settings(&state, &PEER_ID.to_string(), change)
                .await
                .expect("changed");
        }
        let asked = phone.recv_packet(&OUR_ID.to_string()).await.expect("asked");
        let wanted = "kdeconnect.contacts.request_all_uids_timestamps";
        assert_eq!(asked.packet_type, wanted);
    }

    /// The new list goes out at once, to a paired device only. Here the
    /// device has no link, and the attempt is what shows.
    #[tokio::test]
    async fn a_changed_command_is_sent_to_a_paired_device() {
        use crate::utils::log_capture::{capture_logs_async, has_event};
        const PHONE: &str = "phone-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let dir = tempfile::tempdir().expect("tempdir");
        let settings =
            crate::config::settings::AppSettings::new_with_data_dir(dir.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).expect("state"));
        let phone = crate::device::Device::new(
            PHONE.into(),
            "Phone".into(),
            crate::device::DeviceType::Phone,
            8,
        );
        state.registry.add(phone).await.expect("added");
        let sends = |change: &'static str| {
            let state = state.clone();
            async move {
                let change = serde_json::from_str(change).expect("change");
                let lines = capture_logs_async(|| async {
                    change_device_settings(&state, &PHONE.to_string(), change)
                        .await
                        .expect("changed");
                })
                .await;
                has_event(&lines, "runcommand_list_not_sent")
            }
        };
        let command = r#"{ "commands": { "k": { "name": "Hi", "command": "echo hi" } } }"#;
        assert!(!sends(command).await, "not paired");
        let paired = state.pairing_handler.paired_handle();
        paired
            .write()
            .await
            .insert(PHONE.to_string(), jiff::Timestamp::now());
        assert!(sends(command).await, "a command");
        assert!(sends(r#"{ "commands": { "k": null } }"#).await, "a removal");
        assert!(!sends(r#"{ "call_resume": true }"#).await, "something else");
    }

    /// The plugin looks again at which edges to watch when one changes,
    /// and only then.
    #[tokio::test]
    async fn a_changed_screen_edge_is_announced() {
        const PHONE: &str = "phone-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let dir = tempfile::tempdir().expect("tempdir");
        let settings =
            crate::config::settings::AppSettings::new_with_data_dir(dir.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).expect("state"));
        let phone = crate::device::Device::new(
            PHONE.into(),
            "Phone".into(),
            crate::device::DeviceType::Phone,
            8,
        );
        state.registry.add(phone).await.expect("added");
        let mut events = state.broadcaster.subscribe();
        for (change, announced) in [
            (r#"{ "screen_edge": "right" }"#, true),
            (r#"{ "screen_edge": "right" }"#, false),
            (r#"{ "call_resume": true }"#, false),
        ] {
            let change = serde_json::from_str(change).expect("change");
            change_device_settings(&state, &PHONE.to_string(), change)
                .await
                .expect("changed");
            if announced {
                let event = events.try_recv();
                assert!(
                    matches!(
                        &event,
                        Ok(DeviceEvent::PluginSettingsChanged { device_id, plugin, enabled: false })
                            if device_id == PHONE && plugin == "shareinputdevices"
                    ),
                    "{event:?}"
                );
            }
            assert!(events.try_recv().is_err(), "nothing else");
        }
    }

    #[tokio::test]
    async fn the_device_is_sent_the_list_after_the_change() {
        use crate::api::handlers::device_tests::{connect_peer, test_state, OUR_ID, PEER_ID};
        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_peer(&state).await;
        crate::utils::test_support::pin_link(&state.connection_manager, PEER_ID).await;
        let paired = state.pairing_handler.paired_handle();
        let now = jiff::Timestamp::now();
        paired.write().await.insert(PEER_ID.to_string(), now);
        let kind = crate::device::DeviceType::Phone;
        let phone = crate::device::Device::new(PEER_ID.into(), "Phone".into(), kind, 8);
        state.registry.add_announced(phone).await.expect("added");
        for (change, expected) in [
            (
                r#"{ "commands": { "k": { "name": "Hi", "command": "echo hi" } } }"#,
                r#"{"k":{"name":"Hi","command":"echo hi"}}"#,
            ),
            (r#"{ "commands": { "k": null } }"#, "{}"),
        ] {
            let change = serde_json::from_str(change).expect("change");
            change_device_settings(&state, &PEER_ID.to_string(), change)
                .await
                .expect("changed");
            let packet = peer.recv_packet(&OUR_ID.to_string()).await.expect("sent");
            assert_eq!(packet.body["commandList"], expected);
        }
        server.abort();
    }

    #[tokio::test]
    async fn a_sound_must_be_a_file_that_can_be_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sound = dir.path().join("ring.ogg");
        std::fs::write(&sound, "x").expect("write");
        let sound = sound.to_str().expect("utf-8");
        assert_eq!(readable_file(sound).await.expect("readable"), sound);
        let missing = format!("{sound}.missing");
        for bad in ["ring.ogg", dir.path().to_str().expect("utf-8"), &missing] {
            let refused = readable_file(bad).await;
            assert!(
                matches!(refused, Err(Error::InvalidRequest(_))),
                "{bad}: {refused:?}"
            );
        }
    }

    #[test]
    fn a_folder_the_service_may_not_write_to_says_how_to_allow_it() {
        let error = std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
        let (path, set_up) = (Path::new("/data/my 100%/phone"), Path::new("/data/my 100%"));
        let said = not_writable(path, set_up, &error);
        assert!(
            said.contains("cannot write to \"/data/my 100%/phone\""),
            "{said}"
        );
        // What is in it is named after the device, which may change.
        assert!(said.contains("To allow \"/data/my 100%\""), "{said}");
        assert!(
            said.contains("ReadWritePaths=\"-/data/my 100%%\""),
            "{said}"
        );
        assert_eq!(systemd_quoted(Path::new(r#"/a "b" \c"#)), r#"/a \"b\" \\c"#);
    }
}
