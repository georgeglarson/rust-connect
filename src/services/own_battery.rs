//! This computer's battery
//!
//! Single Responsibility: follow it in UPower, and tell the devices when it
//! changes.

use std::future::Future;
use std::sync::Arc;

use futures::StreamExt;
use tracing::{debug, info};

use crate::app::AppState;
use crate::plugins::battery::{BatteryInfo, BatteryPlugin, PLUGIN_NAME};

/// At this much it is low (batteryplugin.cpp:78).
const LOW: i32 = 15;

/// UPower is asked again after this long when it does not answer.
const AGAIN: std::time::Duration = std::time::Duration::from_secs(60);

/// UPower's device for all of this computer's batteries together.
#[zbus::proxy(
    interface = "org.freedesktop.UPower.Device",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower/devices/DisplayDevice"
)]
trait Battery {
    #[zbus(property)]
    fn is_present(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn percentage(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
}

/// Called from the production entry point only: the battery of whoever runs
/// the tests is none of theirs.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = keep_following(&state, zbus::Connection::system, AGAIN) => {}
        }
    });
}

/// Until UPower is there, or there again. What it said last is not true for
/// long.
async fn keep_following<Bus>(
    state: &AppState,
    connect: impl Fn() -> Bus,
    again: std::time::Duration,
) where
    Bus: Future<Output = zbus::Result<zbus::Connection>>,
{
    let mut said = false;
    loop {
        let ended = match connect().await {
            Ok(bus) => follow(state, &bus).await,
            Err(error) => Err(error),
        };
        if !std::mem::replace(&mut said, true) {
            info!(error = ?ended.err(), event = "own_battery_unknown", "UPower does not say how this computer's battery is");
        }
        now_is(state, None).await;
        tokio::time::sleep(again).await;
    }
}

async fn follow(state: &AppState, bus: &zbus::Connection) -> zbus::Result<()> {
    let battery = BatteryProxy::new(bus).await?;
    // One that starts again does not say how the battery is now.
    let mut gone = battery.inner().receive_owner_changed().await?;
    let mut present = battery.receive_is_present_changed().await;
    let mut percentage = battery.receive_percentage_changed().await;
    let mut charging = battery.receive_state_changed().await;
    // Each stream starts with the value there is.
    while tokio::select! {
        next = present.next() => next.is_some(),
        next = percentage.next() => next.is_some(),
        next = charging.next() => next.is_some(),
        _ = gone.next() => false,
    } {
        let now = if battery.is_present().await? {
            let (percentage, state) = (battery.percentage().await?, battery.state().await?);
            Some(reading(percentage, state))
        } else {
            None
        };
        now_is(state, now).await;
    }
    Ok(())
}

async fn now_is(state: &AppState, battery: Option<BatteryInfo>) {
    if state.plugins.battery.set_own(battery) {
        tell(state).await;
    }
}

/// `state`: 1 charging, 2 in use, 3 empty, 4 full, 5 and 6 waiting to charge
/// or to be used.
fn reading(percentage: f64, state: u32) -> BatteryInfo {
    let charge = percentage.round().clamp(0.0, 100.0) as i32;
    let in_use = matches!(state, 2 | 3 | 6);
    BatteryInfo {
        current_charge: charge,
        is_charging: matches!(state, 1 | 4 | 5),
        threshold_event: i32::from(in_use && charge <= LOW),
    }
}

async fn tell(state: &AppState) {
    let packet = state.plugins.battery.own_packet();
    let packet = packet.unwrap_or_else(BatteryPlugin::no_battery_packet);
    let cm = &state.connection_manager;
    for device in cm.connected_device_ids_with(PLUGIN_NAME).await {
        if let Err(e) = cm.send_packet_from(PLUGIN_NAME, &device, &packet).await {
            debug!(device_id = %device, error = %e, event = "own_battery_not_sent", "Could not tell a device about this computer's battery");
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use std::time::Duration;

    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::plugins::desktop_popup::fake::Desktop;

    /// The level, the state, and whether there is a battery.
    struct Upower(f64, u32, bool);

    #[zbus::interface(name = "org.freedesktop.UPower.Device")]
    impl Upower {
        #[zbus(property)]
        fn is_present(&self) -> bool {
            self.2
        }
        #[zbus(property)]
        fn percentage(&self) -> f64 {
            self.0
        }
        #[zbus(property)]
        fn state(&self) -> u32 {
            self.1
        }
    }

    #[test]
    fn low_is_only_what_runs_down() {
        let low = |percentage, state| reading(percentage, state).threshold_event;
        assert_eq!(
            [low(15.4, 2), low(15.5, 2), low(5.0, 1), low(5.0, 4)],
            [1, 0, 0, 0]
        );
        let charging = |state| reading(50.0, state).is_charging;
        assert_eq!(
            [1, 2, 3, 4, 5, 6].map(charging),
            [true, false, false, true, true, false]
        );
    }

    #[tokio::test]
    async fn devices_hear_how_it_is_and_when_it_changes() {
        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let us = OUR_ID.to_string();
        let desktop = Desktop::start().await;
        let (upower, bus) = (desktop.connect().await, desktop.connect().await);
        let path = "/org/freedesktop/UPower/devices/DisplayDevice";
        let there = upower.object_server();
        there.at(path, Upower(41.6, 2, true)).await.expect("served");
        let name = "org.freedesktop.UPower";
        upower.request_name(name).await.expect("name");
        let following = tokio::spawn({
            let state = state.clone();
            // The bus is not there the first time either.
            let asked = std::sync::atomic::AtomicBool::new(false);
            async move {
                let connect = || {
                    let first = !asked.swap(true, std::sync::atomic::Ordering::SeqCst);
                    let bus = bus.clone();
                    async move {
                        if first {
                            return Err(zbus::Error::InvalidReply);
                        }
                        Ok(bus)
                    }
                };
                keep_following(&state, connect, Duration::from_millis(10)).await;
            }
        });

        let hears = |charge: i32, charging: bool| {
            let (peer, us) = (peer.clone(), us.clone());
            async move {
                let wait = std::time::Duration::from_secs(5);
                let packet = tokio::time::timeout(wait, peer.recv_packet(&us)).await;
                let packet = packet.expect("in time").expect("a packet");
                assert_eq!(packet.packet_type, "kdeconnect.battery");
                assert_eq!(
                    packet.body,
                    serde_json::json!({ "currentCharge": charge, "isCharging": charging, "thresholdEvent": 0 })
                );
            }
        };
        hears(42, false).await;
        let there = there.interface::<_, Upower>(path).await;
        let there = there.expect("there");
        there.get_mut().await.1 = 1;
        there
            .get()
            .await
            .state_changed(there.signal_emitter())
            .await
            .expect("said");
        hears(42, true).await;

        // A device that connects or asks is told at once.
        let battery = state.plugins.battery.clone() as Arc<dyn crate::plugins::Plugin>;
        let told = battery.on_connected(PEER_ID);
        assert_eq!(told.len(), 2);
        assert_eq!(told[1].packet_type, "kdeconnect.battery");
        assert_eq!(told[1].body["currentCharge"], 42);
        let asks = crate::protocol::types::Packet::new(
            "kdeconnect.battery.request".to_string(),
            serde_json::json!({ "request": true }),
        );
        let answer = battery.handle_packet(PEER_ID, asks).await.expect("taken");
        assert_eq!(answer.expect("an answer")[0].body["currentCharge"], 42);
        assert!(state.plugins.battery.get_battery(PEER_ID).is_none());

        // It is taken out, put back, and UPower starts again.
        let mut upower_now = there.get_mut().await;
        upower_now.2 = false;
        upower_now
            .is_present_changed(there.signal_emitter())
            .await
            .expect("said");
        hears(-1, false).await;
        assert_eq!(battery.on_connected(PEER_ID).len(), 1);
        upower_now.2 = true;
        upower_now
            .is_present_changed(there.signal_emitter())
            .await
            .expect("said");
        drop(upower_now);
        hears(42, true).await;
        upower.release_name(name).await.expect("gone");
        hears(-1, false).await;
        upower.request_name(name).await.expect("back");
        hears(42, true).await;
        following.abort();
        server.abort();
    }
}
