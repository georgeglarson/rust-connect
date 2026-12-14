//! Popups for calls and batteries
//!
//! Single Responsibility: show on the desktop that a device rings, that a
//! call was missed, and how its battery is, for as long as that is true.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::DropGuard;
use tracing::warn;

use crate::app::AppState;
use crate::config::alerts::Occasion;
use crate::device::types::{DeviceEvent, DeviceId, DeviceState};
use crate::plugins::desktop_popup::{Popup, Stays};
use crate::plugins::events::PluginEvent;
use crate::plugins::notification_icon::Picture;
use crate::plugins::telephony::TelephonyInfo;
use crate::plugins::TelephonyPlugin;
use crate::protocol::types::Packet;

const MUTE: &str = "mute";
const RING: &str = "ring";

/// A contact's photo is a thumbnail. Anything much larger is not shown.
const MAX_PHOTO_BASE64: usize = 1024 * 1024;

/// The popups about one device. One goes with its guard.
#[derive(Default)]
struct About {
    /// The call, as event, number and name.
    call: Option<([Option<String>; 3], DropGuard)>,
    /// The level at which it said its battery was low.
    low: Option<(i32, Option<DropGuard>)>,
    full: Option<DropGuard>,
    /// The chosen level.
    at: Option<DropGuard>,
    /// The level before this one.
    level: Option<i32>,
}

/// Until shutdown: show calls and batteries as they change.
pub(crate) fn watch(state: &Arc<AppState>) {
    let mut events = state.plugin_events.subscribe();
    let mut devices = state.broadcaster.subscribe();
    let state = state.clone();
    tokio::spawn(async move {
        let mut about: HashMap<DeviceId, About> = HashMap::new();
        loop {
            tokio::select! {
                () = state.shutdown.cancelled() => return,
                event = events.recv() => match event {
                    Ok(PluginEvent::TelephonyUpdate { device_id, info }) => {
                        let about = about.entry(device_id.clone()).or_default();
                        call(&state, &device_id, about, info).await;
                    }
                    Ok(PluginEvent::Battery { device_id, current_charge, is_charging, is_low, .. }) => {
                        let about = about.entry(device_id.clone()).or_default();
                        let now = Battery { level: current_charge, charging: is_charging, low: is_low };
                        battery(&state, &device_id, about, now).await;
                    }
                    Err(RecvError::Lagged(_)) => catch_up(&state, &mut about).await,
                    Ok(_) => {}
                    Err(RecvError::Closed) => return,
                },
                event = devices.recv() => match event {
                    // The end of its call will not be heard of. How its
                    // battery was stays true.
                    Ok(DeviceEvent::StateChanged { device_id, new_state: DeviceState::Disconnected, .. }) => {
                        if let Some(about) = about.get_mut(&device_id) {
                            about.call = None;
                        }
                    }
                    Ok(DeviceEvent::Unpaired { device_id } | DeviceEvent::Removed { device_id }) => {
                        about.remove(&device_id);
                    }
                    Err(RecvError::Lagged(_)) => catch_up(&state, &mut about).await,
                    Ok(_) => {}
                    Err(RecvError::Closed) => return,
                },
            }
        }
    });
}

/// Show this, and have the guard close it.
fn show(state: &Arc<AppState>, device_id: &DeviceId, popup: Popup) -> DropGuard {
    let closed = state.shutdown.child_token();
    let guard = closed.clone().drop_guard();
    let (state, device_id) = (state.clone(), device_id.clone());
    tokio::spawn(async move {
        match state.popups.ask(&device_id, popup, closed).await.as_deref() {
            Some(MUTE) => {
                let mute = TelephonyPlugin::mute_request_packet();
                // It goes on ringing where this did not arrive.
                if send(&state, "telephony", &device_id, mute).await {
                    state.plugins.pausemusic.call_over(&device_id).await;
                }
            }
            Some(RING) => {
                let ring = state.plugins.findmyphone.ring_request();
                send(&state, "findmyphone", &device_id, ring).await;
            }
            _ => {}
        }
    });
    guard
}

async fn send(state: &AppState, plugin: &str, device_id: &DeviceId, packet: Packet) -> bool {
    let cm = &state.connection_manager;
    let sent = cm.send_packet_from(plugin, device_id, &packet).await;
    if let Err(e) = &sent {
        warn!(device_id = %device_id, plugin, error = %e, event = "popup_button_failed", "Could not do what a popup's button is for");
    }
    sent.is_ok()
}

/// Events were missed, so a call may be over and a device gone. A popup of
/// a call that does go on is the lesser loss.
async fn catch_up(state: &Arc<AppState>, about: &mut HashMap<DeviceId, About>) {
    for device_id in about.keys().cloned().collect::<Vec<_>>() {
        if !state.pairing_handler.is_paired(&device_id).await {
            about.remove(&device_id);
            continue;
        }
        let Some(about) = about.get_mut(&device_id) else {
            continue;
        };
        about.call = None;
        if let Some(now) = state.plugins.battery.get_battery(&device_id) {
            let now = Battery {
                level: now.current_charge,
                charging: now.is_charging,
                low: now.is_low(),
            };
            battery(state, &device_id, about, now).await;
        }
    }
}

async fn call(state: &Arc<AppState>, device_id: &DeviceId, about: &mut About, info: TelephonyInfo) {
    let this = [
        Some(info.event.clone()),
        info.phone_number.clone(),
        info.contact_name.clone(),
    ];
    if info.is_cancel {
        // A second call can end while the first goes on.
        let another = about.call.as_ref().is_some_and(|([_, number, _], _)| {
            number.is_some() && this[1].is_some() && *number != this[1]
        });
        if !another {
            about.call = None;
        }
        return;
    }
    // Ringing comes a second time once the phone knows the number.
    if about.call.as_ref().is_some_and(|(shown, _)| *shown == this) {
        return;
    }
    let on = state.popups.device_name(device_id).await;
    let on = on.unwrap_or_else(|| tr!("the phone").to_string());
    let (body, buttons, stays) = match info.event.as_str() {
        "ringing" => (
            tr!("Incoming call on {on}", on),
            vec![(MUTE, tr!("Mute"))],
            Stays::OnScreen,
        ),
        "talking" => (tr!("Ongoing call on {on}", on), vec![], Stays::Shortly),
        "missedCall" => (tr!("Missed call on {on}", on), vec![], Stays::UntilClosed),
        _ => return,
    };
    about.call = None;
    if !state.device_settings.get(device_id).call_popup {
        return;
    }
    let text = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
    let photo = text(info.phone_thumbnail).filter(|photo| photo.len() <= MAX_PHOTO_BASE64);
    let picture = tokio::task::spawn_blocking(move || {
        // Android breaks the lines of its base64.
        let photo: String = photo?.split_ascii_whitespace().collect();
        Picture::read(&base64::prelude::BASE64_STANDARD.decode(photo).ok()?)
    });
    let popup = Popup {
        summary: text(info.contact_name)
            .or_else(|| text(info.phone_number))
            .unwrap_or_else(|| tr!("Unknown caller").to_string()),
        body,
        buttons,
        picture: picture.await.ok().flatten(),
        stays,
        about: Some(match info.event.as_str() {
            "missedCall" => Occasion::MissedCall,
            _ => Occasion::Call,
        }),
        silent: info.event == "talking",
    };
    let shown = show(state, device_id, popup);
    if info.event == "missedCall" {
        // Not a call that goes on: nothing ends it but the user.
        let _ = shown.disarm();
    } else {
        about.call = Some((this, shown));
    }
}

#[derive(Debug, Clone, Copy)]
struct Battery {
    /// -1: the device has none.
    level: i32,
    charging: bool,
    low: bool,
}

async fn battery(state: &Arc<AppState>, device_id: &DeviceId, about: &mut About, now: Battery) {
    let settings = state.device_settings.get(device_id);
    let before = about.level.replace(now.level);
    let before = before.filter(|level| *level >= 0);
    let name = state.popups.device_name(device_id).await;
    let name = name.unwrap_or_default();
    let popup = |summary: String| Popup {
        summary,
        body: format!("{}%", now.level),
        buttons: vec![(RING, tr!("Make it ring"))],
        stays: Stays::UntilClosed,
        about: Some(Occasion::Battery),
        ..Popup::default()
    };
    let reached = |level| now.charging && now.level >= level;
    let just_reached = |level| reached(level) && before.is_some_and(|before| before < level);

    // Some devices say it once, some with every percent. It is over when
    // the device charges or has more than it had then.
    if now.level < 0 || now.charging || about.low.as_ref().is_some_and(|(at, _)| now.level > *at) {
        about.low = None;
    }
    if now.low && about.low.is_none() {
        let shown = settings
            .battery_low
            .then(|| show(state, device_id, popup(tr!("{name}: battery low", name))));
        about.low = Some((now.level, shown));
    }

    if !reached(100) {
        about.full = None;
    }
    if just_reached(100) && settings.battery_full {
        about.full = Some(show(
            state,
            device_id,
            popup(tr!("{name} is fully charged", name)),
        ));
    }

    let chosen = i32::from(settings.battery_at);
    if chosen == 0 || !reached(chosen) {
        about.at = None;
    }
    if chosen > 0 && just_reached(chosen) {
        about.at = Some(show(
            state,
            device_id,
            popup(tr!("{name} has charged", name)),
        ));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::{Device, DeviceType};
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::plugins::systemvolume::backend::MockBackend;
    use crate::plugins::{CallVolume, DeviceSettings};
    use std::sync::atomic::Ordering::SeqCst;

    async fn rig(
        set: impl FnOnce(&mut DeviceSettings),
    ) -> (Arc<AppState>, Desktop, tempfile::TempDir) {
        let (state, dir) = test_state();
        let device = Device::new(PEER_ID.to_string(), "S21".into(), DeviceType::Phone, 8);
        state.registry.add(device).await.expect("new");
        state
            .device_settings
            .change(PEER_ID, set)
            .await
            .expect("set");
        let desktop = Desktop::start().await;
        desktop.show(&state.popups, state.registry.clone()).await;
        watch(&state);
        (state, desktop, dir)
    }

    /// What the phone sends, through the plugin.
    async fn says(state: &AppState, mut body: serde_json::Value) {
        let kind = if body.get("event").is_some() {
            "telephony"
        } else {
            body["thresholdEvent"] = i32::from(body["low"] == true).into();
            "battery"
        };
        let packet = Packet::new(format!("kdeconnect.{kind}"), body);
        let plugins = [
            state.plugins.telephony.clone() as Arc<dyn crate::plugins::Plugin>,
            state.plugins.battery.clone(),
        ];
        let plugin = plugins.iter().find(|p| p.name() == kind).expect("plugin");
        plugin.handle_packet(PEER_ID, packet).await.expect("taken");
    }

    macro_rules! says {
        ($state:expr, $($body:tt)+) => { says(&$state, serde_json::json!({ $($body)+ })).await };
    }

    /// The numbers of the popups that are gone, once there are this many.
    async fn gone(desktop: &Desktop, count: usize) -> Vec<u32> {
        until(|| desktop.closed().len() >= count).await;
        desktop.closed()
    }

    #[tokio::test]
    async fn a_call_is_shown_while_it_lasts_and_a_missed_one_until_it_is_seen() {
        let (state, desktop, _dir) = rig(|_| {}).await;
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("png");
        let photo = base64::prelude::BASE64_STANDARD.encode(png.into_inner());
        let photo = format!("{}\n{}", &photo[..20], &photo[20..]);
        says!(state, "event": "ringing", "phoneNumber": "555", "contactName": "Mum", "phoneThumbnail": photo);
        let popup = desktop.popup(1).await;
        assert_eq!(popup.summary, "Mum");
        assert_eq!(popup.body, "Incoming call on S21");
        assert_eq!(popup.buttons, ["mute", "Mute"]);
        assert_eq!(popup.timeout, 0);
        assert!(popup.hints.contains_key("image-data"));

        // The same again is the same call; another name is not.
        says!(state, "event": "ringing", "phoneNumber": "555", "contactName": "Mum");
        says!(state, "event": "talking", "phoneNumber": "555");
        let popup = desktop.popup(2).await;
        assert_eq!(
            (popup.summary.as_str(), popup.body.as_str()),
            ("555", "Ongoing call on S21")
        );
        assert_eq!(gone(&desktop, 1).await, [1]);
        // The end of another call is not the end of this one.
        says!(state, "event": "ringing", "phoneNumber": "556", "isCancel": "true");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(desktop.closed(), [1]);
        says!(state, "event": "talking", "phoneNumber": "555", "isCancel": "true");
        assert_eq!(gone(&desktop, 2).await, [1, 2]);

        says!(state, "event": "missedCall");
        let missed = desktop.popup(3).await;
        assert_eq!(
            (missed.summary.as_str(), missed.timeout),
            ("Unknown caller", 0)
        );
        says!(state, "event": "ringing", "phoneNumber": "555");
        desktop.popup(4).await;
        state.broadcaster.broadcast(DeviceEvent::StateChanged {
            device_id: PEER_ID.to_string(),
            old_state: DeviceState::Connected,
            new_state: DeviceState::Disconnected,
        });
        assert_eq!(gone(&desktop, 3).await, [1, 2, 4]);
    }

    #[tokio::test]
    async fn the_buttons_reach_the_phone_and_mute_ends_what_the_call_did_here() {
        let (state, desktop, _dir) = rig(|_| {}).await;
        let volume = MockBackend::new();
        volume.microphone_muted.store(false, SeqCst);
        let pausemusic = &state.plugins.pausemusic;
        pausemusic.set_volume_backend(volume.clone());
        pausemusic
            .change_volume(PEER_ID, CallVolume::Keep, true)
            .await;
        assert!(volume.microphone_muted.load(SeqCst));
        // What does not reach the phone ends nothing here.
        says!(state, "event": "ringing");
        desktop.popup(1).await;
        desktop.press(1, "mute").await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(volume.microphone_muted.load(SeqCst));
        says!(state, "event": "ringing", "isCancel": "true");

        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let us = OUR_ID.to_string();
        for (event, button, sent) in [
            ("ringing", "mute", "kdeconnect.telephony.request_mute"),
            ("", "ring", "kdeconnect.findmyphone.request"),
        ] {
            let number = desktop.count() + 1;
            if event.is_empty() {
                says!(state, "currentCharge": 9, "isCharging": false, "low": true);
            } else {
                says!(state, "event": event);
            }
            desktop.popup(number).await;
            desktop.press(number as u32, button).await;
            let wait = std::time::Duration::from_secs(5);
            let packet = tokio::time::timeout(wait, peer.recv_packet(&us)).await;
            let packet = packet.expect("in time").expect("a packet");
            assert_eq!(packet.packet_type, sent);
        }
        until(|| !volume.microphone_muted.load(SeqCst)).await;
        server.abort();
    }

    #[tokio::test]
    async fn after_missed_events_no_call_is_left_and_the_battery_is_as_it_is() {
        let (state, desktop, _dir) = rig(|_| {}).await;
        let (_peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let id = PEER_ID.to_string();
        let mut about = HashMap::from([
            (id.clone(), About::default()),
            ("gone".to_string(), About::default()),
        ]);
        for about in about.values_mut() {
            about.call = Some((
                [None, None, None],
                state.shutdown.child_token().drop_guard(),
            ));
        }
        says!(state, "currentCharge": 9, "isCharging": false, "low": true);
        desktop.popup(1).await;
        catch_up(&state, &mut about).await;
        assert_eq!(about.keys().collect::<Vec<_>>(), [&id]);
        assert!(about[&id].call.is_none());
        assert_eq!(about[&id].level, Some(9));
        server.abort();
    }

    #[tokio::test]
    async fn a_low_battery_is_said_once_until_it_charges_or_has_more() {
        let (state, desktop, _dir) = rig(|_| {}).await;
        says!(state, "currentCharge": 15, "isCharging": false, "low": true);
        let popup = desktop.popup(1).await;
        assert_eq!(
            (popup.summary.as_str(), popup.body.as_str()),
            ("S21: battery low", "15%")
        );
        says!(state, "currentCharge": 14, "isCharging": false, "low": true);
        says!(state, "currentCharge": 14, "isCharging": false);
        says!(state, "currentCharge": 14, "isCharging": true);
        assert_eq!(gone(&desktop, 1).await, [1]);
        says!(state, "currentCharge": 15, "isCharging": false, "low": true);
        desktop.popup(2).await;
        says!(state, "currentCharge": 16, "isCharging": false);
        assert_eq!(gone(&desktop, 2).await, [1, 2]);
        assert_eq!(desktop.count(), 2);
    }

    #[tokio::test]
    async fn a_level_is_said_when_it_is_reached() {
        let (state, desktop, _dir) = rig(|s| (s.battery_full, s.battery_at) = (true, 80)).await;
        // Connected at that level: not reached now.
        says!(state, "currentCharge": 85, "isCharging": true);
        says!(state, "currentCharge": 79, "isCharging": false);
        says!(state, "currentCharge": 79, "isCharging": true);
        says!(state, "currentCharge": 81, "isCharging": true);
        assert_eq!(desktop.popup(1).await.summary, "S21 has charged");
        says!(state, "currentCharge": 100, "isCharging": true);
        assert_eq!(desktop.popup(2).await.summary, "S21 is fully charged");
        assert!(desktop.closed().is_empty());
        says!(state, "currentCharge": 100, "isCharging": false);
        let mut both = gone(&desktop, 2).await;
        both.sort_unstable();
        assert_eq!(both, [1, 2]);
        // A battery that was not there has not just been charged.
        says!(state, "currentCharge": -1, "isCharging": false);
        says!(state, "currentCharge": 85, "isCharging": true);
        says!(state, "currentCharge": 100, "isCharging": true);
        assert_eq!(desktop.popup(3).await.summary, "S21 is fully charged");
        assert_eq!(desktop.count(), 3);
    }

    /// The last popup shows that the others would have been: the events are
    /// taken in order.
    #[tokio::test]
    async fn what_is_turned_off_is_not_shown() {
        let off = |s: &mut DeviceSettings| {
            (s.battery_low, s.battery_full, s.call_popup) = (false, false, false);
            s.battery_at = 99;
        };
        let (state, desktop, _dir) = rig(off).await;
        says!(state, "event": "ringing", "phoneNumber": "555");
        says!(state, "currentCharge": 9, "isCharging": false, "low": true);
        // A battery that was not there has not just been charged.
        says!(state, "currentCharge": -1, "isCharging": false);
        says!(state, "currentCharge": 100, "isCharging": true);
        says!(state, "currentCharge": 98, "isCharging": true);
        says!(state, "currentCharge": 100, "isCharging": true);
        let popup = desktop.popup(1).await;
        assert_eq!(popup.summary, "S21 has charged");
        assert!(desktop.closed().is_empty(), "nor was it shown before");
        assert_eq!(desktop.count(), 1);
    }
}
