//! Per-device plugin switch changes
//!
//! Single Responsibility: bring a device in line with a plugin switch that
//! changed for it.

use tracing::debug;

use crate::app::AppState;
use crate::device::types::{DeviceEvent, DeviceId};
use crate::plugins::PluginRegistry;
use crate::protocol::ConnectionManager;
use std::sync::Arc;

use crate::plugins::SwitchSource;
use crate::utils::errors::{Error, Result};

/// Record the device's answer for the plugin. When that changes whether
/// the plugin is on for the device, a paired device with a live link is
/// brought in line at once. The change is announced on the device event
/// bus when the plugin's state changed, or only where it comes from.
/// Changes do not overlap: the first to start runs to the broadcast, and
/// the next starts from the state it left.
pub async fn set_plugin_switch(
    state: &Arc<AppState>,
    device_id: &DeviceId,
    plugin_name: &str,
    enabled: bool,
) -> Result<(bool, SwitchSource)> {
    // Once a change starts it runs to the end in its own task: a caller
    // that goes away (an HTTP client hanging up) does not leave the
    // setting saved with its hooks half run and its event never sent.
    let state = Arc::clone(state);
    let device_id = device_id.clone();
    let plugin_name = plugin_name.to_string();
    tokio::spawn(async move { change_switch(&state, &device_id, &plugin_name, enabled).await })
        .await
        .map_err(|e| Error::Internal(format!("the plugin switch change stopped: {e}")))?
}

/// The change itself, under the device's switch lock. The device is
/// looked up again under the lock: one removed while this change waited
/// gets no setting (it would come back if the device were seen again).
/// Answers the plugin's state as this change left it.
async fn change_switch(
    state: &AppState,
    device_id: &DeviceId,
    plugin_name: &str,
    enabled: bool,
) -> Result<(bool, SwitchSource)> {
    let _transition = state.plugin_switches.begin_transition(device_id).await;
    state.registry.get(device_id).await?;
    let (was_enabled, was_source) = state.plugin_switches.state(plugin_name, device_id);
    state
        .plugin_switches
        .set(device_id, plugin_name, enabled)
        .await?;
    let (now_enabled, now_source) = state.plugin_switches.state(plugin_name, device_id);

    // Only a plugin that went on or off sees the device differently; the
    // same answer from another source is nothing to bring it in line with.
    if was_enabled != now_enabled {
        bring_a_connected_device_in_line(state, device_id, plugin_name, now_enabled).await;
    }
    // Also when it was off before: config.toml may have turned it off
    // between two runs, with everything kept.
    if !now_enabled {
        let plugins = &state.plugin_registry;
        plugins.forget_for_plugin(plugin_name, device_id).await;
    }

    if (was_enabled, was_source) == (now_enabled, now_source) {
        return Ok((now_enabled, now_source));
    }
    state
        .broadcaster
        .broadcast(DeviceEvent::PluginSettingsChanged {
            device_id: device_id.to_string(),
            plugin: plugin_name.to_string(),
            enabled: now_enabled,
        });
    Ok((now_enabled, now_source))
}

/// Drop a removed device's plugin switches and other settings. It waits for a switch change
/// in flight for the device (its hooks included) rather than land in the
/// middle. By now the device is gone, so a save that fails is worth a
/// line (the switches would be back at the next start) but must not fail
/// the removal. Unpair does not come here: as in KDE Connect, a device
/// paired again comes back with the plugins it had.
///
/// Call it from a task of its own (`DELETE` runs the whole removal in
/// one): dropped between the file's write and the live map's update, the
/// next save would write the device's switches back.
pub(crate) async fn forget_device(state: &AppState, device_id: &DeviceId) {
    let _transition = state.plugin_switches.begin_transition(device_id).await;
    if let Err(e) = state.plugin_switches.forget_device(device_id).await {
        tracing::warn!(
            device_id = %device_id,
            error = %e,
            event = "plugin_settings_save_failed",
            "Could not save the per-device plugin switches after removing the device"
        );
    }
    if let Err(e) = state.device_settings.forget_device(device_id).await {
        tracing::warn!(
            device_id = %device_id,
            error = %e,
            event = "device_settings_save_failed",
            "Could not save the per-device settings after removing the device"
        );
    }
}

/// Bring a device in line when it is paired and its link is up. A device
/// that is only paired keeps the switch for its next connect; one that is
/// connected without being paired is not trusted with a hook.
async fn bring_a_connected_device_in_line(
    state: &AppState,
    device_id: &DeviceId,
    plugin_name: &str,
    now_enabled: bool,
) {
    let paired = state.pairing_handler.is_paired(device_id).await;
    let connected = state.connection_manager.is_connected(device_id).await;
    if paired && connected {
        apply_to_connected_device(
            &state.plugin_registry,
            plugin_name,
            device_id,
            &state.connection_manager,
            now_enabled,
        )
        .await;
    }
}

/// Bring one plugin's view of a device it is connected to in line with its
/// switch. Turned off, the plugin hears the device disconnect — it lifts
/// what it was holding for the device (a screensaver inhibition, stored
/// state). Turned on, it hears the device connect, and each packet that
/// answers goes to the device, sent in the plugin's name. The hooks go
/// through the registry, which contains a panicking plugin and keeps the
/// record the device's teardown follows.
pub async fn apply_to_connected_device(
    registry: &PluginRegistry,
    plugin_name: &str,
    device_id: &DeviceId,
    connection_manager: &ConnectionManager,
    now_enabled: bool,
) {
    if !now_enabled {
        registry.disconnect_plugin(plugin_name, device_id).await;
        return;
    }
    for packet in registry.connect_plugin(plugin_name, device_id).await {
        if let Err(e) = connection_manager
            .send_packet_from(plugin_name, device_id, &packet)
            .await
        {
            debug!(
                device_id = %device_id,
                plugin = plugin_name,
                packet_type = %packet.packet_type,
                error = %e,
                event = "plugin_switch_init_send_failed",
                "Could not send a packet the plugin produced for the device it was turned on for"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::config::settings::AppSettings;
    use crate::device::types::{DeviceEvent, DeviceId};
    use crate::plugins::screensaver_inhibit::{ScreensaverBackend, ScreensaverInhibitPlugin};
    use crate::plugins::Plugin;
    use crate::protocol::types::Packet;
    use crate::utils::test_support::{live_link_pair, HookRecorder};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const OUR_ID: &str = "ouraaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    /// Both ends of the test link know each other under this id.
    const PEER: &str = "peeraaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// `PEER` as the device id the protocol layer takes.
    fn peer() -> DeviceId {
        PEER.to_string()
    }

    /// A state with a plain `recorder` registered, and the recorder.
    async fn state_with_recorder(
        paired: bool,
        connected: bool,
    ) -> (Arc<AppState>, Arc<HookRecorder>, tempfile::TempDir) {
        let recorder = Arc::new(HookRecorder::new("recorder", &[]));
        let (state, temp) = state_with(recorder.clone(), paired, connected).await;
        (state, recorder, temp)
    }

    /// A state with `recorder` registered and `PEER` paired (or not) and
    /// connected (or not — the test-only generation shadow stands in for a
    /// link, as no packet has to travel).
    async fn state_with(
        recorder: Arc<HookRecorder>,
        paired: bool,
        connected: bool,
    ) -> (Arc<AppState>, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).unwrap());
        state
            .plugin_registry
            .register(recorder.clone() as Arc<dyn Plugin>)
            .await;
        state
            .registry
            .add(crate::device::Device::new(
                PEER.to_string(),
                "Peer".to_string(),
                crate::device::DeviceType::Phone,
                8,
            ))
            .await
            .unwrap();
        if paired {
            state
                .pairing_handler
                .paired_handle()
                .write()
                .await
                .insert(PEER.to_string(), jiff::Timestamp::now());
        }
        if connected {
            state.connection_manager.mark_generation_for_test(PEER, 7);
        }
        (state, temp)
    }

    /// The one event a switch change may have put on the device bus since
    /// `rx` was subscribed — the plugin it is about and whether that
    /// plugin is on for `PEER` now — or `None`.
    fn settings_changed_event(
        rx: &mut tokio::sync::broadcast::Receiver<DeviceEvent>,
    ) -> Option<(String, bool)> {
        match rx.try_recv() {
            Ok(DeviceEvent::PluginSettingsChanged {
                device_id,
                plugin,
                enabled,
            }) => {
                assert_eq!(device_id, PEER, "the event names the device");
                Some((plugin, enabled))
            }
            Ok(other) => panic!("unexpected event {other:?}"),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => None,
            Err(e) => panic!("event bus: {e}"),
        }
    }

    #[tokio::test]
    async fn turning_a_plugin_off_disconnects_it_for_the_connected_device() {
        let recorder = Arc::new(HookRecorder::new("recorder", &[]));
        let registry = PluginRegistry::new();
        registry.register(recorder.clone() as Arc<dyn Plugin>).await;
        let (cm, _far_end, _temp) = live_link_pair(OUR_ID, PEER).await;
        registry.notify_connected(PEER).await;

        apply_to_connected_device(&registry, "recorder", &peer(), &cm, false).await;

        assert_eq!(recorder.disconnected(), vec![PEER.to_string()]);
        assert_eq!(
            recorder.connected(),
            vec![PEER.to_string()],
            "only the connect"
        );
    }

    #[tokio::test]
    async fn turning_a_plugin_on_connects_it_and_sends_each_of_its_packets() {
        let recorder = Arc::new(HookRecorder::new("recorder", &[]));
        let registry = PluginRegistry::new();
        registry.register(recorder.clone() as Arc<dyn Plugin>).await;
        let (cm, far_end, _temp) = live_link_pair(OUR_ID, PEER).await;

        apply_to_connected_device(&registry, "recorder", &peer(), &cm, true).await;

        assert_eq!(recorder.connected(), vec![PEER.to_string()]);
        assert!(recorder.disconnected().is_empty());
        let first: Packet = far_end.recv_packet(&peer()).await.unwrap();
        let second: Packet = far_end.recv_packet(&peer()).await.unwrap();
        assert_eq!(first.packet_type, "kdeconnect.ping");
        assert_eq!(
            second.packet_type, "kdeconnect.hooked",
            "every packet `on_connected` returned goes out, in order"
        );
    }

    #[tokio::test]
    async fn switching_off_while_paired_and_connected_disconnects_the_plugin_once() {
        let (state, recorder, _temp) = state_with_recorder(true, true).await;
        state.plugin_registry.notify_connected(PEER).await;

        set_plugin_switch(&state, &peer(), "recorder", false)
            .await
            .expect("set");

        assert_eq!(recorder.disconnected(), vec![PEER.to_string()]);
        assert_eq!(
            recorder.connected(),
            vec![PEER.to_string()],
            "only the connect"
        );
        assert!(!state.plugin_switches.is_enabled("recorder", PEER));
    }

    #[tokio::test]
    async fn switching_on_while_paired_and_connected_connects_the_plugin_once() {
        let (state, recorder, _temp) = state_with_recorder(true, true).await;
        state.plugin_registry.notify_connected(PEER).await;
        set_plugin_switch(&state, &peer(), "recorder", false)
            .await
            .expect("set off");
        let mut rx = state.broadcaster.subscribe();

        set_plugin_switch(&state, &peer(), "recorder", true)
            .await
            .expect("set on");

        assert_eq!(
            recorder.connected(),
            vec![PEER.to_string(), PEER.to_string()],
            "the device's connect, then the switch's"
        );
        assert_eq!(recorder.disconnected(), vec![PEER.to_string()]);
        assert!(state.plugin_switches.is_enabled("recorder", PEER));
        // The source is the device's own answer before and after; the
        // on/off change alone is announced.
        assert_eq!(
            settings_changed_event(&mut rx),
            Some(("recorder".to_string(), true))
        );
        assert_eq!(settings_changed_event(&mut rx), None, "one event");
    }

    #[tokio::test]
    async fn a_change_is_announced_on_the_device_event_bus() {
        let (state, _recorder, _temp) = state_with_recorder(true, true).await;
        let mut rx = state.broadcaster.subscribe();

        set_plugin_switch(&state, &peer(), "recorder", false)
            .await
            .expect("set");

        assert_eq!(
            settings_changed_event(&mut rx),
            Some(("recorder".to_string(), false))
        );
    }

    #[tokio::test]
    async fn a_paired_device_that_is_not_connected_gets_no_hook() {
        let (state, recorder, _temp) = state_with_recorder(true, false).await;
        let mut rx = state.broadcaster.subscribe();

        set_plugin_switch(&state, &peer(), "recorder", false)
            .await
            .expect("set");

        assert!(recorder.disconnected().is_empty());
        assert!(recorder.connected().is_empty());
        assert!(
            !state.plugin_switches.is_enabled("recorder", PEER),
            "the switch is recorded"
        );
        assert_eq!(
            settings_changed_event(&mut rx),
            Some(("recorder".to_string(), false))
        );
    }

    #[tokio::test]
    async fn a_connected_device_that_is_not_paired_gets_no_hook() {
        let (state, recorder, _temp) = state_with_recorder(false, true).await;

        set_plugin_switch(&state, &peer(), "recorder", false)
            .await
            .expect("set");

        assert!(recorder.disconnected().is_empty());
        assert!(recorder.connected().is_empty());
        assert!(
            !state.plugin_switches.is_enabled("recorder", PEER),
            "the switch is recorded"
        );
    }

    /// Turning on a plugin that is on by default moves only the source of
    /// the answer, from the default to the device's own. No hook runs —
    /// the plugin's view of the device is the same — and the event says
    /// what moved.
    #[tokio::test]
    async fn a_change_that_only_moves_the_source_is_announced_without_a_hook() {
        let (state, recorder, _temp) = state_with_recorder(true, true).await;
        let mut rx = state.broadcaster.subscribe();

        set_plugin_switch(&state, &peer(), "recorder", true)
            .await
            .expect("set");

        assert!(recorder.connected().is_empty());
        assert!(recorder.disconnected().is_empty());
        assert_eq!(
            settings_changed_event(&mut rx),
            Some(("recorder".to_string(), true)),
            "the event names the plugin and whether it is on"
        );
        assert_eq!(
            settings_changed_event(&mut rx),
            None,
            "one event for one change"
        );
        assert_eq!(
            state.plugin_switches.state("recorder", PEER),
            (true, crate::plugins::SwitchSource::Device)
        );
    }

    /// Such as what was kept before config.toml turned it off.
    #[tokio::test]
    async fn turning_off_what_is_off_drops_what_it_kept_all_the_same() {
        let (state, _recorder, _temp) = state_with_recorder(true, true).await;
        let sms = state.plugins.sms.clone();
        for name in ["recorder", "sms"] {
            state.plugin_registry.register(sms.clone()).await;
            set_plugin_switch(&state, &peer(), "sms", false)
                .await
                .expect("set off");
            let body = serde_json::json!({ "messages": [{ "_id": 1, "thread_id": 1, "date": 1 }] });
            let packet = Packet::new("kdeconnect.sms.messages".to_string(), body);
            sms.handle_packet(PEER, packet).await.expect("kept");
            set_plugin_switch(&state, &peer(), name, false)
                .await
                .expect("set off again");
            let is_left = !sms.get_threads(PEER).is_empty();
            assert_eq!(is_left, name == "recorder", "{name}");
        }
    }

    #[tokio::test]
    async fn a_change_that_changes_nothing_tells_no_one() {
        // The device's own answer is "on" already; "on" again changes
        // neither the state nor where it comes from. No hook, no event.
        let (state, recorder, _temp) = state_with_recorder(true, true).await;
        let mut rx = state.broadcaster.subscribe();
        set_plugin_switch(&state, &peer(), "recorder", true)
            .await
            .expect("set on");
        assert_eq!(
            settings_changed_event(&mut rx),
            Some(("recorder".to_string(), true)),
            "the first change moved the source and said so"
        );

        set_plugin_switch(&state, &peer(), "recorder", true)
            .await
            .expect("set on again");

        assert!(recorder.connected().is_empty());
        assert!(recorder.disconnected().is_empty());
        assert_eq!(
            settings_changed_event(&mut rx),
            None,
            "nothing changed for the device"
        );
        assert!(state.plugin_switches.is_enabled("recorder", PEER));
        assert_eq!(
            state.plugin_switches.state("recorder", PEER),
            (true, crate::plugins::SwitchSource::Device)
        );
    }

    /// An "off" and an "on" change for the same device and plugin, spawned
    /// together — the "on" one first in odd rounds — and both saved. After
    /// both, the plugin's last hook must agree with the switch.
    async fn overlap_an_off_and_an_on_change(
        state: &Arc<AppState>,
        recorder: &HookRecorder,
        round: usize,
    ) {
        let change = |enabled: bool| {
            let (state, device, plugin) = (state.clone(), peer(), "recorder".to_string());
            tokio::spawn(async move { set_plugin_switch(&state, &device, &plugin, enabled).await })
        };
        let (first, second) = if round.is_multiple_of(2) {
            (change(false), change(true))
        } else {
            (change(true), change(false))
        };
        let (first, second) = tokio::join!(first, second);
        first.expect("set").expect("the first change is saved");
        second.expect("set").expect("the second change is saved");

        let enabled = state.plugin_switches.is_enabled("recorder", PEER);
        assert_eq!(
            recorder.last_hook_connected(),
            Some(enabled),
            "round {round}: the last hook follows the last switch"
        );
    }

    /// Two changes for one device and plugin that overlap run one after
    /// the other, so the last hook follows the last switch. Spawned
    /// together without that, both read the same old state; the first
    /// hooks and the second finds nothing to do, and the plugin is left
    /// connected to a device it is switched off for — or disconnected
    /// from one it is on for. Both spawn orders, fifty rounds, on two
    /// worker threads so the two changes really run at the same time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_changes_leave_the_plugin_where_the_last_switch_says() {
        let (state, recorder, _temp) = state_with_recorder(true, true).await;
        state.plugin_registry.notify_connected(PEER).await;

        for round in 0..50 {
            overlap_an_off_and_an_on_change(&state, &recorder, round).await;
        }
    }

    /// The hook that finishes last is the one that counts when a teardown
    /// takes time, as an unmount does. So a change keeps the others
    /// waiting until its hook has run, not only until its state is
    /// recorded: released there, the "off" change would still be tearing
    /// the plugin down while the "on" change connects it, and leave it
    /// disconnected.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_changes_run_their_hooks_in_the_order_of_their_changes() {
        let recorder = Arc::new(
            HookRecorder::new("recorder", &[]).with_disconnect_delay(Duration::from_millis(20)),
        );
        let (state, _temp) = state_with(recorder.clone(), true, true).await;
        state.plugin_registry.notify_connected(PEER).await;

        for round in 0..50 {
            overlap_an_off_and_an_on_change(&state, &recorder, round).await;
        }
    }

    /// A screensaver backend that counts what it is asked to do.
    #[derive(Default)]
    struct CountingScreensaver {
        inhibits: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl ScreensaverBackend for CountingScreensaver {
        async fn inhibit(&self, _app_name: &str, _reason: &str) -> Option<u32> {
            self.inhibits.fetch_add(1, Ordering::SeqCst);
            Some(1)
        }

        async fn uninhibit_and_stimulate(&self, _cookie: u32) -> std::result::Result<(), String> {
            Ok(())
        }
    }

    /// Issue #102, the report itself: "the laptop never locks while a phone
    /// is connected". A paired phone connects — the connect path tells the
    /// plugins — and no inhibit request reaches the screensaver backend,
    /// because `screensaver-inhibit` is off by default. Turned on for that
    /// phone while it stays connected, it inhibits. This starts at the init
    /// helper every connect path calls, not at a socket, and a fake backend
    /// stands in for D-Bus: whether the desktop then locks is its own call.
    #[tokio::test]
    async fn a_connected_paired_phone_requests_no_inhibit_by_default() {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).unwrap());
        state.initialize().await.unwrap();
        // The real plugin, on a counting screensaver instead of the bus.
        let screensaver = Arc::new(CountingScreensaver::default());
        let plugin = ScreensaverInhibitPlugin::new().with_backend(screensaver.clone());
        state
            .plugin_registry
            .register(Arc::new(plugin) as Arc<dyn Plugin>)
            .await;
        state
            .registry
            .add(crate::device::Device::new(
                peer(),
                "Phone".to_string(),
                crate::device::DeviceType::Phone,
                8,
            ))
            .await
            .unwrap();
        state
            .pairing_handler
            .paired_handle()
            .write()
            .await
            .insert(peer(), jiff::Timestamp::now());
        state
            .connection_manager
            .mark_generation_for_test(&peer(), 7);

        // What the listener does 500 ms after a paired device connects.
        crate::services::plugin_init::send_plugin_init_packets(&state, &peer()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(
            screensaver.inhibits.load(Ordering::SeqCst),
            0,
            "no inhibit request when a phone connects: screensaver-inhibit is off by default"
        );

        set_plugin_switch(&state, &peer(), "screensaver-inhibit", true)
            .await
            .expect("set");

        let deadline = Instant::now() + Duration::from_secs(5);
        while screensaver.inhibits.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            screensaver.inhibits.load(Ordering::SeqCst) >= 1,
            "turned on for the phone, the plugin inhibits"
        );
    }

    #[tokio::test]
    async fn a_change_that_could_not_be_saved_tells_no_one() {
        let (state, recorder, temp) = state_with_recorder(true, true).await;
        // A directory where the temp file belongs: the save cannot write it.
        std::fs::create_dir_all(temp.path().join("plugin-settings.json.tmp")).unwrap();
        let mut rx = state.broadcaster.subscribe();

        assert!(set_plugin_switch(&state, &peer(), "recorder", false)
            .await
            .is_err());

        assert!(recorder.disconnected().is_empty());
        assert!(state.plugin_switches.is_enabled("recorder", PEER));
        assert_eq!(
            settings_changed_event(&mut rx),
            None,
            "nothing changed for the device"
        );
    }

    /// A switch change that starts runs to the end even if its caller goes
    /// away mid-change (an HTTP client hanging up drops the request): the
    /// plugin's teardown finishes and the change is announced.
    #[tokio::test]
    async fn a_change_whose_caller_goes_away_still_finishes() {
        let recorder = Arc::new(
            HookRecorder::new("recorder", &[]).with_disconnect_delay(Duration::from_millis(300)),
        );
        let (state, _temp) = state_with(recorder.clone(), true, true).await;
        state.plugin_registry.notify_connected(PEER).await;
        let mut rx = state.broadcaster.subscribe();

        let caller = tokio::spawn({
            let state = state.clone();
            async move { set_plugin_switch(&state, &peer(), "recorder", false).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        caller.abort();
        tokio::time::sleep(Duration::from_millis(500)).await;

        assert_eq!(
            recorder.disconnected(),
            vec![PEER.to_string()],
            "the teardown finished"
        );
        assert_eq!(
            settings_changed_event(&mut rx),
            Some(("recorder".to_string(), false)),
            "and the change was announced"
        );
    }

    /// A change that waited on the device's lock while the device was
    /// removed saves nothing for it: the device is looked up again under
    /// the lock.
    #[tokio::test]
    async fn a_change_for_a_device_removed_while_it_waited_saves_nothing() {
        use crate::plugins::SwitchSource;
        let (state, _recorder, _temp) = state_with_recorder(true, false).await;

        let guard = state.plugin_switches.begin_transition(PEER).await;
        let change = tokio::spawn({
            let state = state.clone();
            async move { set_plugin_switch(&state, &peer(), "recorder", false).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        state.registry.remove(&peer()).await.unwrap();
        drop(guard);

        assert!(
            matches!(
                change.await.unwrap(),
                Err(crate::utils::errors::Error::DeviceNotFound(_))
            ),
            "the device is gone"
        );
        assert_eq!(
            state.plugin_switches.state("recorder", PEER).1,
            SwitchSource::Default
        );
    }
}
