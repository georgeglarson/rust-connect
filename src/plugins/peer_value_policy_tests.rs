//! Each plugin parse site follows plugins::peer_value: an unusable value
//! that drives an action refuses the packet; an unusable display-only
//! value is replaced by its default, with a warning. One row per site
//! whose handling changed.

use std::sync::Arc;

use serde_json::{json, Value};

use super::Plugin;
use crate::protocol::types::Packet;
use crate::utils::log_capture::{capture_logs_async, has_event};

const DEVICE: &str = "policytest-aaaaaaaaaaaaaaaaaaaaaa";

fn events() -> Arc<crate::plugins::events::PluginEventBroadcaster> {
    Arc::new(crate::plugins::events::PluginEventBroadcaster::new(
        16, "plugin",
    ))
}

/// Drive one packet; return whether it was refused and the log.
async fn drive(plugin: &dyn Plugin, packet_type: &str, body: Value) -> (bool, Vec<String>) {
    let packet = Packet::new(packet_type.to_string(), body);
    let mut refused = false;
    let lines = capture_logs_async(|| async {
        refused = plugin.handle_packet(DEVICE, packet).await.is_err();
    })
    .await;
    (refused, lines)
}

async fn assert_refused(plugin: &dyn Plugin, packet_type: &str, body: Value) {
    let (refused, lines) = drive(plugin, packet_type, body.clone()).await;
    assert!(refused, "{packet_type} {body} must be refused: {lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("peer_value_refused") && l.contains(DEVICE)),
        "{packet_type} {body}: the refusal names the device: {lines:?}"
    );
}

async fn assert_defaulted(plugin: &dyn Plugin, packet_type: &str, body: Value) {
    let (refused, lines) = drive(plugin, packet_type, body.clone()).await;
    assert!(
        !refused,
        "{packet_type} {body} must not be refused: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("peer_value_defaulted") && l.contains(DEVICE)),
        "{packet_type} {body}: the default is reported with the device: {lines:?}"
    );
    assert!(
        !has_event(&lines, "peer_value_refused"),
        "{packet_type} {body}: defaulted, not refused: {lines:?}"
    );
}

#[tokio::test]
async fn clipboard_refuses_unusable_content_or_timestamp() {
    let plugin = super::clipboard::ClipboardPlugin::new(events());
    assert_refused(&plugin, "kdeconnect.clipboard", json!({"content": 5})).await;
    assert_refused(
        &plugin,
        "kdeconnect.clipboard.connect",
        json!({"timestamp": "soon", "content": "c"}),
    )
    .await;
}

#[tokio::test]
async fn mpris_refuses_the_whole_command_packet() {
    let plugin = super::mpris::MprisPlugin::new(events());
    for body in [
        json!({"player": 5}),
        json!({"player": "p", "action": "Play", "setVolume": "loud"}),
        json!({"player": "p", "Seek": "x"}),
        json!({"player": "p", "requestNowPlaying": "yes"}),
        json!({"player": "p", "albumArtUrl": 5}),
    ] {
        assert_refused(&plugin, "kdeconnect.mpris.request", body).await;
    }
}

#[tokio::test]
async fn mpris_player_info_defaults_an_unusable_field() {
    let plugin = super::mpris::MprisPlugin::new(events());
    assert_defaulted(
        &plugin,
        "kdeconnect.mpris",
        json!({"player": "p", "title": 5, "isPlaying": true}),
    )
    .await;
}

#[tokio::test]
async fn runcommand_refuses_an_unusable_request() {
    let plugin = super::runcommand::RuncommandPlugin::new();
    assert_refused(&plugin, "kdeconnect.runcommand.request", json!({"key": 5})).await;
    assert_refused(
        &plugin,
        "kdeconnect.runcommand.request",
        json!({"requestCommandList": "yes"}),
    )
    .await;
}

#[tokio::test]
async fn remotecommands_defaults_an_unusable_list() {
    let plugin = super::remotecommands::RemoteCommandsPlugin::new(events());
    assert_defaulted(&plugin, "kdeconnect.runcommand", json!({"commandList": 5})).await;
    assert_defaulted(
        &plugin,
        "kdeconnect.runcommand",
        json!({"commandList": "{}", "canAddCommand": "yes"}),
    )
    .await;
}

#[tokio::test]
async fn pausemusic_refuses_an_unusable_call_event() {
    let plugin = super::pausemusic::PausemusicPlugin::new();
    assert_refused(&plugin, "kdeconnect.telephony", json!({"event": 5})).await;
    assert_refused(
        &plugin,
        "kdeconnect.telephony",
        json!({"event": "ringing", "isCancel": 1}),
    )
    .await;
    // A string other than "true"/"false" is not a cancel spelled oddly.
    assert_refused(
        &plugin,
        "kdeconnect.telephony",
        json!({"event": "ringing", "isCancel": "yes"}),
    )
    .await;
}

#[tokio::test]
async fn telephony_defaults_an_unusable_display_field() {
    let plugin = super::telephony::TelephonyPlugin::new(events());
    assert_defaulted(
        &plugin,
        "kdeconnect.telephony",
        json!({"event": "ringing", "contactName": 5}),
    )
    .await;
}

/// pausemusic refuses the same packet: a call listed as still going while
/// nothing was paused for it would be half an answer.
#[tokio::test]
async fn telephony_refuses_an_unusable_cancel() {
    let plugin = super::telephony::TelephonyPlugin::new(events());
    assert_refused(
        &plugin,
        "kdeconnect.telephony",
        json!({"event": "ringing", "isCancel": "yes"}),
    )
    .await;
    assert!(plugin.get_calls(DEVICE).is_empty(), "the call was listed");
}

#[tokio::test]
async fn battery_refuses_a_charge_that_is_not_a_percentage() {
    let events = events();
    let mut seen = events.subscribe();
    let plugin = super::battery::BatteryPlugin::new(events);
    for charge in [-2, 101, 250] {
        assert_refused(
            &plugin,
            "kdeconnect.battery",
            json!({"currentCharge": charge, "isCharging": false, "thresholdEvent": 0}),
        )
        .await;
        assert!(plugin.get_battery(DEVICE).is_none(), "{charge} is shown");
    }
    for charge in [0, 100] {
        let body = json!({"currentCharge": charge, "isCharging": false, "thresholdEvent": 0});
        let (refused, lines) = drive(&plugin, "kdeconnect.battery", body).await;
        assert!(!refused, "{lines:?}");
        assert_eq!(
            plugin.get_battery(DEVICE).expect("shown").current_charge,
            charge
        );
    }
    // "No battery" takes the last charge away.
    let body = json!({"currentCharge": -1, "isCharging": false, "thresholdEvent": 0});
    let (refused, lines) = drive(&plugin, "kdeconnect.battery", body).await;
    assert!(!refused, "{lines:?}");
    assert!(plugin.get_battery(DEVICE).is_none());
    let mut told = Vec::new();
    while let Ok(crate::plugins::PluginEvent::Battery { current_charge, .. }) = seen.try_recv() {
        told.push(current_charge);
    }
    assert_eq!(told, [0, 100, -1], "the web page follows these");
}

/// One contact without an id does not cost the phone its other contacts.
#[tokio::test]
async fn contacts_skips_a_null_id() {
    let plugin = super::contacts::ContactsPlugin::new();
    let packet = Packet::new(
        "kdeconnect.contacts.response_uids_timestamps".to_string(),
        json!({"uids": ["1", null], "1": "1700000000000"}),
    );
    let asked = plugin.handle_packet(DEVICE, packet).await.expect("handled");
    let asked = asked.expect("the contact is asked for");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].body["uids"], json!(["1"]));
    // Nothing but nulls is not an empty phone book.
    assert_refused(
        &plugin,
        "kdeconnect.contacts.response_uids_timestamps",
        json!({"uids": [null]}),
    )
    .await;
}

/// A name the phone chose is written with its line breaks escaped: it must
/// not be able to add a line to the log.
#[tokio::test]
async fn a_line_break_from_the_phone_stays_inside_its_log_line() {
    const FORGED: &str = "x\nERROR forged";
    let runcommand = super::runcommand::RuncommandPlugin::new();
    let telephony = super::telephony::TelephonyPlugin::new(events());
    let connectivity = super::connectivity::ConnectivityPlugin::new(events());
    let plugins: [(&dyn Plugin, &str, serde_json::Value); 3] = [
        (
            &runcommand,
            "kdeconnect.runcommand.request",
            json!({ "key": FORGED }),
        ),
        (
            &telephony,
            "kdeconnect.telephony",
            json!({ "event": FORGED }),
        ),
        (
            &connectivity,
            "kdeconnect.connectivity_report",
            json!({"signalStrengths": {"1": {"networkType": FORGED, "signalStrength": 1}}}),
        ),
    ];
    for (plugin, packet_type, body) in plugins {
        let (_, lines) = drive(plugin, packet_type, body).await;
        assert!(!lines.is_empty(), "{packet_type}: nothing was logged");
        assert!(
            !lines.iter().any(|l| l.starts_with("ERROR forged")),
            "{packet_type}: {lines:?}"
        );
    }

    let lines = crate::utils::log_capture::capture_logs(|| {
        let path = format!("/{FORGED}");
        assert!(super::share::SharePlugin::sanitize_filename(&path).is_none());
    });
    assert_eq!(lines.len(), 1, "a refused file name: {lines:?}");
}

#[tokio::test]
async fn sftp_refuses_unusable_mount_values() {
    let plugin = super::sftp::SftpPlugin::new();
    for body in [
        json!(["not", "an", "object"]),
        json!({"ip": "127.0.0.1", "port": 1739, "user": 5, "password": "p", "path": "/"}),
        json!({"ip": 5, "port": 1739, "user": "u", "password": "p", "path": "/"}),
    ] {
        assert_refused(&plugin, "kdeconnect.sftp", body).await;
    }
}

#[tokio::test]
async fn share_refuses_unusable_text_url_or_filename() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let plugin = super::share::SharePlugin::new().with_download_dir(dir.path().to_path_buf());
    for body in [
        json!({"text": 5, "numberOfFiles": 3, "totalPayloadSize": 10}),
        json!({"url": [], "numberOfFiles": 3, "totalPayloadSize": 10}),
        json!({"filename": 5, "numberOfFiles": 3, "totalPayloadSize": 10}),
    ] {
        assert_refused(&plugin, "kdeconnect.share.request", body).await;
        assert!(
            plugin.batch_totals(DEVICE).is_none(),
            "a refused packet records nothing, its batch totals included"
        );
    }
}

/// A `filename: null` still marks a file share, as before: the text that
/// came with it is not copied.
#[tokio::test]
async fn share_null_filename_is_still_a_file_share() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let plugin = super::share::SharePlugin::new().with_download_dir(dir.path().to_path_buf());
    let (refused, lines) = drive(
        &plugin,
        "kdeconnect.share.request",
        json!({"filename": null, "text": "copied?"}),
    )
    .await;
    assert!(!refused, "{lines:?}");
    assert!(
        !lines.iter().any(|l| l.contains("share_text")),
        "the text must not be taken: {lines:?}"
    );
}

#[tokio::test]
async fn systemvolume_request_refuses_before_changing_anything() {
    use super::systemvolume::backend::{LocalSinkState, MockBackend};
    let plugin = super::systemvolume::SystemVolumePlugin::new();
    let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
        name: "s".into(),
        ..Default::default()
    }]);
    plugin.set_backend(backend.clone()).await;
    assert_refused(
        &plugin,
        "kdeconnect.systemvolume.request",
        json!({"name": "s", "muted": true, "volume": "loud"}),
    )
    .await;
    assert!(
        backend.calls.lock().expect("test value").is_empty(),
        "a refused request changes nothing: {:?}",
        backend.calls.lock().expect("test value")
    );
}

#[tokio::test]
async fn systemvolume_sink_report_defaults_an_unusable_value() {
    let plugin = super::systemvolume::SystemVolumePlugin::new();
    assert_defaulted(&plugin, "kdeconnect.systemvolume", json!({"sinkList": 5})).await;
}

#[tokio::test]
async fn lock_refuses_a_command_and_defaults_a_report() {
    let plugin = super::lock::LockPlugin::new();
    assert_refused(
        &plugin,
        "kdeconnect.lock.request",
        json!({"setLocked": "yes"}),
    )
    .await;
    assert_defaulted(&plugin, "kdeconnect.lock", json!({"isLocked": "yes"})).await;
}

#[tokio::test]
async fn digitizer_refuses_unusable_session_and_pen_values() {
    let plugin = super::digitizer::DigitizerPlugin::new();
    assert_refused(
        &plugin,
        "kdeconnect.digitizer.session",
        json!({"action": 5}),
    )
    .await;
    for body in [
        json!({"active": "no"}),
        json!({"tool": 5}),
        json!({"pressure": "hard"}),
        json!({"pressure": -0.1}),
    ] {
        let mut refused = false;
        let lines = capture_logs_async(|| async {
            refused = super::digitizer::build_digitizer_events(DEVICE, &body, 100, 100).is_err();
        })
        .await;
        assert!(refused, "{body} must be refused: {lines:?}");
        assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
    }
}

#[tokio::test]
async fn contacts_refuses_an_unusable_vcard() {
    let plugin = super::contacts::ContactsPlugin::new();
    assert_refused(
        &plugin,
        "kdeconnect.contacts.response_vcards",
        json!({"uids": ["1"], "1": 5}),
    )
    .await;
    assert_refused(
        &plugin,
        "kdeconnect.contacts.response_uids_timestamps",
        json!({"uids": ["1", 2]}),
    )
    .await;
}

#[tokio::test]
async fn notification_defaults_an_unusable_display_field() {
    let plugin = super::notification::NotificationPlugin::new_without_desktop(events());
    assert_defaulted(
        &plugin,
        "kdeconnect.notification",
        json!({"id": "n1", "appName": "a", "title": 5, "text": "t"}),
    )
    .await;
}

#[tokio::test]
async fn notification_refuses_unusable_cancel_id_or_icon_hash() {
    let plugin = super::notification::NotificationPlugin::new_without_desktop(events());
    for body in [
        json!({"id": "n1", "isCancel": "yes"}),
        json!({"id": 7, "title": "t"}),
        json!({"id": "n1", "title": "t", "payloadHash": "../../etc/passwd"}),
    ] {
        assert_refused(&plugin, "kdeconnect.notification", body).await;
    }
}

#[tokio::test]
async fn remotekeyboard_drops_a_state_report_it_cannot_read() {
    // `state` is required: unusable, the report is dropped as when it is
    // absent, and the warning says so instead of claiming a default.
    let plugin = super::remotekeyboard::RemoteKeyboardPlugin::new(events());
    let (_, lines) = drive(
        &plugin,
        "kdeconnect.mousepad.keyboardstate",
        json!({"state": "on"}),
    )
    .await;
    assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
    assert!(!has_event(&lines, "peer_value_defaulted"), "{lines:?}");
    assert!(lines.join("\n").contains(DEVICE), "{lines:?}");
}

#[tokio::test]
async fn sms_keeps_a_message_without_its_unusable_field() {
    let plugin = super::sms::SmsPlugin::new();
    assert_defaulted(
        &plugin,
        "kdeconnect.sms.messages",
        json!({"messages": [{"messageID": 1, "threadID": 7, "body": 5, "date": 1}]}),
    )
    .await;
    assert_eq!(
        plugin.get_thread(DEVICE, 7).len(),
        1,
        "the message is kept, minus its body"
    );
}

#[tokio::test]
async fn mousepad_refuses_an_unmapped_special_key() {
    let plugin = super::mousepad::MousepadPlugin::new_without_input();
    assert_refused(
        &plugin,
        "kdeconnect.mousepad.request",
        json!({"specialKey": 99, "key": "a"}),
    )
    .await;
}

#[tokio::test]
async fn presenter_refuses_a_delta_too_large_to_move() {
    let plugin = super::presenter::PresenterPlugin::new_without_input();
    for body in [json!({"dx": 1e300}), json!({"dy": -1e10})] {
        assert_refused(&plugin, "kdeconnect.presenter", body).await;
    }
}

#[tokio::test]
async fn share_refuses_transfer_info_that_does_not_parse() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let plugin = super::share::SharePlugin::new().with_download_dir(dir.path().to_path_buf());
    let mut packet = Packet::new(
        "kdeconnect.share.request".to_string(),
        json!({"filename": "a.jpg", "numberOfFiles": 2, "totalPayloadSize": 10}),
    );
    packet.payload_transfer_info = Some(json!({"port": "secret-ish"}));
    let mut refused = false;
    let lines = capture_logs_async(|| async {
        refused = plugin.handle_packet(DEVICE, packet).await.is_err();
    })
    .await;
    assert!(refused, "{lines:?}");
    assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
    assert!(!lines.join("\n").contains("secret-ish"), "{lines:?}");
    assert!(plugin.batch_totals(DEVICE).is_none(), "nothing recorded");
}

#[tokio::test]
async fn typed_bodies_must_be_objects() {
    let plugin = super::presenter::PresenterPlugin::new_without_input();
    assert_refused(&plugin, "kdeconnect.presenter", json!([5.0, 5.0, false])).await;
}

#[tokio::test]
async fn sftp_refuses_port_zero_and_never_logs_a_password() {
    let plugin = super::sftp::SftpPlugin::new();
    assert_refused(
        &plugin,
        "kdeconnect.sftp",
        json!({"ip": "127.0.0.1", "port": 0, "user": "u", "password": "p", "path": "/"}),
    )
    .await;
    let (refused, lines) = drive(
        &plugin,
        "kdeconnect.sftp",
        json!({"ip": "127.0.0.1", "port": 1739, "user": "u", "password": 482913, "path": "/"}),
    )
    .await;
    assert!(refused, "{lines:?}");
    assert!(!lines.join("\n").contains("482913"), "{lines:?}");
}

#[tokio::test]
async fn mousepad_refuses_a_move_too_large_for_the_device() {
    let plugin = super::mousepad::MousepadPlugin::new_without_input();
    assert_refused(&plugin, "kdeconnect.mousepad.request", json!({"dx": 1e12})).await;
    // A move of exactly i32::MIN fits the cast.
    let (refused, lines) = drive(
        &plugin,
        "kdeconnect.mousepad.request",
        json!({"dx": f64::from(i32::MIN)}),
    )
    .await;
    assert!(!refused, "{lines:?}");
    // A click comes before any key: an unmapped specialKey beside it
    // is unused.
    let (refused, lines) = drive(
        &plugin,
        "kdeconnect.mousepad.request",
        json!({"singleclick": true, "specialKey": 99}),
    )
    .await;
    assert!(!refused, "{lines:?}");
    // A scroll uses only the sign: its magnitude is no reason to refuse.
    let (refused, lines) = drive(
        &plugin,
        "kdeconnect.mousepad.request",
        json!({"scroll": true, "dy": 1e12}),
    )
    .await;
    assert!(!refused, "{lines:?}");
}

#[tokio::test]
async fn digitizer_refuses_an_unknown_session_action() {
    let plugin = super::digitizer::DigitizerPlugin::new();
    assert_refused(
        &plugin,
        "kdeconnect.digitizer.session",
        json!({"action": "pause"}),
    )
    .await;
}

#[tokio::test]
async fn mpris_refuses_an_unknown_loop_status() {
    let plugin = super::mpris::MprisPlugin::new(events());
    assert_refused(
        &plugin,
        "kdeconnect.mpris.request",
        json!({"player": "p", "setLoopStatus": "Forever"}),
    )
    .await;
}

#[tokio::test]
async fn sms_refuses_a_body_that_holds_no_messages() {
    let plugin = super::sms::SmsPlugin::new();
    assert_refused(&plugin, "kdeconnect.sms.messages", json!("x")).await;
}

#[tokio::test]
async fn digitizer_lift_releases_whatever_pressure_says() {
    // A lift with an unusable pressure still releases the touch; pressure
    // a little over 1.0 (Android allows it) is clamped, not refused.
    for body in [
        json!({"touching": false, "pressure": -3}),
        json!({"touching": true, "pressure": 1.2}),
    ] {
        assert!(
            super::digitizer::build_digitizer_events(DEVICE, &body, 100, 100).is_ok(),
            "{body}"
        );
    }
}

#[tokio::test]
async fn typed_bodies_read_null_as_absent() {
    let plugin = super::presenter::PresenterPlugin::new_without_input();
    let (refused, lines) = drive(&plugin, "kdeconnect.presenter", json!({"stop": null})).await;
    assert!(!refused, "{lines:?}");
}

#[tokio::test]
async fn sftp_keeps_the_mount_when_only_the_shown_lists_are_bad() {
    let plugin = super::sftp::SftpPlugin::new();
    assert_defaulted(
        &plugin,
        "kdeconnect.sftp",
        json!({"ip": "127.0.0.1", "port": 1739, "user": "u", "password": "p", "path": "/", "multiPaths": ["/a", 5]}),
    )
    .await;
}

#[tokio::test]
async fn clipboard_refuses_a_negative_timestamp() {
    let plugin = super::clipboard::ClipboardPlugin::new(events());
    assert_refused(
        &plugin,
        "kdeconnect.clipboard.connect",
        json!({"timestamp": -1, "content": "c"}),
    )
    .await;
}

#[tokio::test]
async fn mousepad_keeps_the_click_when_only_is_ack_is_bad() {
    let plugin = super::mousepad::MousepadPlugin::new_without_input();
    assert_defaulted(
        &plugin,
        "kdeconnect.mousepad.request",
        json!({"singleclick": true, "isAck": "yes"}),
    )
    .await;
}

/// An entry of a display list that cannot be read is left out and
/// reported as a default; the packet is not refused, and nothing says it is.
#[tokio::test]
async fn an_unreadable_list_entry_is_left_out_not_refused() {
    let sms = super::sms::SmsPlugin::new();
    assert_defaulted(
        &sms,
        "kdeconnect.sms.messages",
        json!({"messages": ["not-a-message"]}),
    )
    .await;
    let volume = super::systemvolume::SystemVolumePlugin::new();
    assert_defaulted(
        &volume,
        "kdeconnect.systemvolume",
        json!({"sinkList": ["not-a-sink"]}),
    )
    .await;
    let commands = super::remotecommands::RemoteCommandsPlugin::new(events());
    assert_defaulted(
        &commands,
        "kdeconnect.runcommand",
        json!({"commandList": "{\"k\": 5}"}),
    )
    .await;
    assert_defaulted(
        &commands,
        "kdeconnect.runcommand",
        json!({"commandList": "not json"}),
    )
    .await;
}
