//! Application state shared across all components
//!
//! Single Responsibility: Hold and provide access to shared state.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::config::settings::AppSettings;
use crate::device::types::DeviceEvent;
use crate::device::{DeviceRegistry, EventBroadcaster, LifecycleManager};
use crate::plugins::{
    DesktopPopups, DeviceSettingsStore, PluginAccess, PluginEventBroadcaster, PluginRegistry,
    PluginSwitches,
};
use crate::protocol::{CertificateManager, ConnectionManager, PacketRouter, PairingHandler};
use crate::services::finding::Finding;
use crate::services::shortcuts::ShortcutsNow;
use crate::services::web_page::WebPage;
use crate::utils::log_recorder::LogRecorder;

pub struct AppState {
    pub settings: AppSettings,
    pub registry: Arc<DeviceRegistry>,
    pub lifecycle: Arc<LifecycleManager>,
    pub broadcaster: Arc<EventBroadcaster>,
    pub cert_manager: Arc<CertificateManager>,
    pub connection_manager: Arc<ConnectionManager>,
    pub pairing_handler: Arc<PairingHandler>,
    pub packet_router: Arc<PacketRouter>,
    pub plugin_registry: Arc<PluginRegistry>,
    pub plugin_events: Arc<PluginEventBroadcaster>,
    pub plugin_switches: Arc<PluginSwitches>,
    pub device_settings: Arc<DeviceSettingsStore>,
    pub popups: Arc<DesktopPopups>,
    pub shortcuts: ShortcutsNow,
    pub recorder: LogRecorder,
    pub finding: Finding,
    /// The web page, unless it is turned off.
    pub page: Option<Arc<WebPage>>,
    pub shutdown: CancellationToken,
    pub started_at: Instant,
    pub plugins: PluginAccess,
}

impl AppState {
    pub fn new(settings: AppSettings) -> crate::utils::Result<Self> {
        Self::new_inner(settings, true)
    }

    /// Build application state without opening desktop input devices.
    pub fn new_without_input(settings: AppSettings) -> crate::utils::Result<Self> {
        Self::new_inner(settings, false)
    }

    fn new_inner(settings: AppSettings, enable_input: bool) -> crate::utils::Result<Self> {
        settings.ensure_dirs_exist()?;

        let cert_manager = Arc::new(CertificateManager::new(settings.cert_dir.clone()));
        cert_manager.init()?;

        let pairing_path = settings.data_dir.join("paired.json");
        // No with_timeout override: the requester/accepter timeouts stay at
        // the Android-conformant 30s/25s defaults (PairingHandler.kt:151/88).
        // The old pairing_timeout_mins config (default 30 MINUTES) let a
        // stale outgoing request outlive the phone's 25s accepter timeout,
        // which broke a live pair round vs a test phone on 2026-07-30: the
        // phone's fresh request was mis-classified as the accept of our
        // expired one, we answered with plugin traffic instead of pair=true,
        // and the unpaired phone correctly rejected with pair=false.
        //
        // The broadcaster is wired into the handler (Task #1042 fix lane
        // E — pairing-event seam) so accept / force-accept emit
        // `DeviceEvent::Paired` and `unpair` emits `DeviceEvent::Unpaired`;
        // capability gates that filter on `is_paired` re-evaluate on those.
        // ONE pairing handler, fully wired (persistence + broadcaster)
        // BEFORE the registry borrows its paired-ids handle. The handle is
        // the inner `Arc` of THIS handler's paired map; a second
        // `PairingHandler::new` allocates a fresh map, and a registry
        // holding the first handler's handle never sees a real pairing —
        // devices.json was written as `{}` on every save for a month
        // (2026-09-02 audit A2, pinned by `tests::test_registry_persists_
        // a_device_the_live_pairing_handler_marks_paired`).
        let broadcaster = Arc::new(EventBroadcaster::new(256, "device"));
        let pairing_handler = Arc::new(
            PairingHandler::new(cert_manager.clone())
                .with_persistence(pairing_path)
                .with_broadcaster(broadcaster.clone()),
        );

        // The registry needs to tell truly-paired devices from pre-auth
        // ones that merely reached Connected (finding L2-1, Sprint 2
        // security audit), so it shares the live handler's paired map.
        let devices_path = settings.data_dir.join("devices.json");
        let registry = Arc::new(
            DeviceRegistry::with_persistence(devices_path)
                .with_paired_source(pairing_handler.paired_handle()),
        );
        let lifecycle = Arc::new(LifecycleManager::new(registry.clone(), broadcaster.clone()));

        // The per-device plugin switches: the `[plugins]` lists from the
        // config, the device overrides from the data dir. ONE instance —
        // the connection manager's send gate and the registry's hooks
        // must answer the same way for the same device and plugin.
        let plugin_switches = Arc::new(PluginSwitches::new(
            &settings.plugins,
            Some(settings.data_dir.join("plugin-settings.json")),
        ));

        let device_settings = Arc::new(DeviceSettingsStore::new(
            settings.data_dir.join("device-settings.json"),
        ));

        let connection_manager = Arc::new(ConnectionManager::new(cert_manager.clone())?);
        // The identity unicast (the mDNS resolve and the reverse-connection
        // fallback) targets 1716 — where stock Android listens, and where
        // it cannot be told otherwise — AND our configured `udp_port` when
        // it differs. The connection manager is the ONE source both
        // senders read.
        connection_manager.set_discovery_udp_port(settings.udp_port);
        connection_manager.set_plugin_switches(plugin_switches.clone());
        connection_manager.set_paired_source(pairing_handler.paired_handle());
        let packet_router = Arc::new(PacketRouter::new());
        // Wire the connection manager so `notify_disconnected` stands
        // down when a same-cert replacement is already live for the
        // device (audit §C, registry-level supersede guard).
        let plugin_registry = Arc::new(
            PluginRegistry::new()
                .with_connection_manager(connection_manager.clone())
                .with_plugin_switches(plugin_switches.clone()),
        );
        let plugin_events = Arc::new(PluginEventBroadcaster::new(256, "plugin"));
        let shutdown = CancellationToken::new();
        let started_at = Instant::now();

        let popups: Arc<DesktopPopups> = Arc::default();
        let page = WebPage::new(&settings).map(Arc::new);
        let plugins = crate::plugins::load_default_plugins(
            plugin_events.clone(),
            connection_manager.clone(),
            pairing_handler.clone(),
            device_settings.clone(),
            plugin_switches.clone(),
            registry.clone(),
            &settings,
            enable_input,
            broadcaster.clone(),
            popups.clone(),
            page.clone(),
        );

        // The commands every device may run, from the config file. Those of
        // one device are kept with its settings. With neither, every request
        // is refused.
        plugins
            .runcommand
            .register_from_config(&settings.runcommand);

        let finding = Finding::new(&settings);
        popups.set_alerts(finding.alerts());
        connection_manager.network.send_replace(finding.lan());
        Ok(Self {
            settings,
            registry,
            lifecycle,
            broadcaster,
            cert_manager,
            connection_manager,
            pairing_handler,
            packet_router,
            plugin_registry,
            plugin_events,
            plugin_switches,
            device_settings,
            popups,
            shortcuts: ShortcutsNow::default(),
            recorder: LogRecorder::default(),
            finding,
            page,
            shutdown,
            started_at,
            plugins,
        })
    }

    pub async fn init_plugins(self: &Arc<Self>) {
        crate::plugins::load_all(&self.plugin_registry, &self.plugins).await;
        let registered: HashSet<String> = self.plugin_registry.list().await.into_iter().collect();
        warn_about_unknown_config_names(&self.plugin_switches, &registered);
        self.index_outgoing_packet_types().await;
        self.wire_packet_router().await;
        self.drop_what_unpaired_devices_had();
        crate::services::pairing::watch(self);
        crate::services::device_popups::watch(self);
    }

    /// The commands they started, and what the plugins keep of them.
    fn drop_what_unpaired_devices_had(&self) {
        use tokio::sync::broadcast::error::RecvError;
        let mut events = self.broadcaster.subscribe();
        let runcommand = self.plugins.runcommand.clone();
        let pairing_handler = self.pairing_handler.clone();
        let plugins = self.plugin_registry.clone();
        let devices = self.registry.clone();
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = shutdown.cancelled() => return,
                    event = events.recv() => event,
                };
                match event {
                    Ok(DeviceEvent::Unpaired { device_id }) => {
                        runcommand.end_for(&device_id);
                        plugins.forget_device(&device_id).await;
                    }
                    // The one missed may have been an unpairing.
                    Err(RecvError::Lagged(_)) => {
                        runcommand.end_for_unpaired(&pairing_handler).await;
                        for device in devices.list().await {
                            if !pairing_handler.is_paired(&device.id).await {
                                plugins.forget_device(&device.id).await;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    /// Tell the switches which plugin sends each packet type, so
    /// `send_packet` can refuse a type whose every owner is off.
    async fn index_outgoing_packet_types(&self) {
        for name in self.plugin_registry.list().await {
            if let Some(plugin) = self.plugin_registry.get(&name).await {
                self.plugin_switches
                    .register_outgoing(plugin.name(), &plugin.outgoing_capabilities());
            }
        }
    }

    /// Give the router one closure per (plugin, incoming packet type). The
    /// closure drops the packet for a device the plugin is off for, and
    /// otherwise records the delivery, so the plugin's teardown reaches it.
    async fn wire_packet_router(&self) {
        for name in self.plugin_registry.list().await {
            let Some(plugin) = self.plugin_registry.get(&name).await else {
                continue;
            };
            for capability in plugin.incoming_capabilities() {
                let switches = self.plugin_switches.clone();
                let registry = self.plugin_registry.clone();
                let plugin = plugin.clone();
                self.packet_router
                    .register(&capability, move |device_id, packet| {
                        let switches = switches.clone();
                        let registry = registry.clone();
                        let plugin = plugin.clone();
                        let device_id = device_id.to_string();
                        async move {
                            // Held while the packet is handled: a switch
                            // change for the device waits for it, so its
                            // teardown sees what the packet stored.
                            let _transition = switches.begin_transition(&device_id).await;
                            if !switches.is_enabled(plugin.name(), &device_id) {
                                tracing::debug!(
                                    device_id = %device_id,
                                    plugin = plugin.name(),
                                    packet_type = %packet.packet_type,
                                    event = "packet_dropped_plugin_disabled",
                                    "Dropped a packet for a plugin that is turned off for this device"
                                );
                                return Ok(None);
                            }
                            registry.note_packet_delivered(plugin.name(), &device_id);
                            plugin.handle_packet(&device_id, packet).await
                        }
                    })
                    .await;
            }
        }
    }

    pub async fn initialize(self: &Arc<Self>) -> crate::utils::Result<()> {
        self.init_plugins().await;

        let plugins = self.plugin_registry.list().await;
        tracing::info!(
            plugin_count = plugins.len(),
            plugins = ?plugins,
            event = "plugins_loaded",
            "Plugins loaded and wired to packet router"
        );

        Ok(())
    }
}

/// Name, at warn, every `(list, name)` in the config lists that no
/// registered plugin answers to. The name is kept — it only has no effect.
fn warn_about_unknown_config_names(switches: &PluginSwitches, registered: &HashSet<String>) {
    for (list, name) in switches.unknown_config_names(|name| registered.contains(name)) {
        tracing::warn!(
            plugin = %name,
            list,
            event = "unknown_plugin_in_config",
            "A name in the [plugins] lists matches no registered plugin; it is kept and has no effect"
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::device::types::{Device, DeviceType};

    /// The connection manager must carry the CONFIGURED discovery port:
    /// the identity unicast targets 1716 AND our configured `udp_port`
    /// when it differs, and the connection manager is the one source
    /// both senders read.
    #[test]
    fn test_state_carries_the_configured_discovery_port() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        settings.udp_port = 50123;
        let state = AppState::new_without_input(settings).unwrap();

        assert_eq!(
            state.connection_manager.discovery_udp_port(),
            50123,
            "the connection manager must carry the configured discovery port"
        );
    }

    /// The per-device plugin switches are built from `[plugins]` in the
    /// config and from `<data_dir>/plugin-settings.json`: the config lists
    /// apply to every device, the file to the devices it names.
    #[test]
    fn test_state_builds_plugin_switches_from_the_config_and_the_data_dir() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        settings.plugins.disable = vec!["battery".to_string()];
        std::fs::write(
            temp.path().join("plugin-settings.json"),
            r#"{"d1": {"ping": false}}"#,
        )
        .unwrap();
        let state = AppState::new_without_input(settings).unwrap();

        assert!(!state.plugin_switches.is_enabled("battery", "any"));
        assert!(!state
            .plugin_switches
            .is_enabled("screensaver-inhibit", "any"));
        assert!(
            !state.plugin_switches.is_enabled("ping", "d1"),
            "the data-dir file is loaded"
        );
        assert!(state.plugin_switches.is_enabled("ping", "d2"));
    }

    /// The daemon was killed while this computer rang.
    #[tokio::test]
    async fn the_next_start_puts_the_volumes_back() {
        use crate::plugins::systemvolume::backend::{LocalSinkState, MockBackend, VolumeBackend};
        let temp = tempfile::TempDir::new().unwrap();
        let left = temp.path().join("volumes-to-put-back.json");
        std::fs::write(&left, r#"{"before": {"speaker": true}}"#).unwrap();
        let sink = LocalSinkState {
            name: "speaker".to_string(),
            muted: Some(false),
            ..Default::default()
        };
        let sound = MockBackend::new().with_sinks(vec![sink]);

        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        let state = AppState::new_without_input(settings).unwrap();
        state.plugins.pausemusic.begin_with(sound.clone()).await;
        assert_eq!(sound.list_sinks().await.unwrap()[0].muted, Some(true));
        assert!(!left.exists(), "it is done only once");
    }

    /// The same switches reach the connection manager, so its send gate and
    /// the plugins that ask it (`plugin_enabled`) see one answer.
    #[test]
    fn test_state_hands_the_switches_to_the_connection_manager() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        settings.plugins.disable = vec!["battery".to_string()];
        let state = AppState::new_without_input(settings).unwrap();

        assert!(!state.connection_manager.plugin_enabled("battery", "d1"));
        assert!(state.connection_manager.plugin_enabled("ping", "d1"));
    }

    /// A state with its plugins loaded and wired, built from `plugins`.
    async fn initialized_state(
        plugins: crate::config::settings::PluginsConfig,
    ) -> (Arc<AppState>, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().unwrap();
        let mut settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        settings.plugins = plugins;
        let state = Arc::new(AppState::new_without_input(settings).unwrap());
        state.initialize().await.unwrap();
        (state, temp)
    }

    /// A packet for a plugin that is off for the device is dropped by the
    /// router: `Ok(None)`, the plugin's `handle_packet` never runs, and the
    /// drop is on record. The same packet for another device is handled.
    #[tokio::test]
    async fn test_router_drops_a_packet_for_a_plugin_that_is_off_for_the_device() {
        let config = crate::config::settings::PluginsConfig {
            enable: Vec::new(),
            disable: vec!["battery".to_string()],
        };
        let (state, _temp) = initialized_state(config).await;
        let packet = || {
            crate::protocol::types::Packet::new(
                "kdeconnect.battery".to_string(),
                serde_json::json!({"currentCharge": 50, "isCharging": false, "thresholdEvent": 0}),
            )
        };

        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            let result = state.packet_router.route("d1", packet()).await.unwrap();
            assert!(result.is_none(), "dropped: {result:?}");
        })
        .await;

        assert!(
            state.plugins.battery.get_battery("d1").is_none(),
            "the plugin saw nothing"
        );
        assert!(
            crate::utils::log_capture::has_event(&lines, "packet_dropped_plugin_disabled"),
            "{lines:?}"
        );

        let (state, _temp) =
            initialized_state(crate::config::settings::PluginsConfig::default()).await;
        state.packet_router.route("d2", packet()).await.unwrap();
        assert!(
            state.plugins.battery.get_battery("d2").is_some(),
            "handled where the plugin is on"
        );
    }

    /// A plugin that has been handed a device's packet may hold state for
    /// it before its connect hook has run (the listener calls the hooks
    /// 500 ms after the link is up, and packets flow at once). Turned off
    /// for the device in that window, it is still torn down.
    #[tokio::test]
    async fn test_a_plugin_that_got_a_packet_before_its_connect_hook_is_torn_down_when_turned_off()
    {
        let (state, _temp) =
            initialized_state(crate::config::settings::PluginsConfig::default()).await;
        let packet = crate::protocol::types::Packet::new(
            "kdeconnect.battery".to_string(),
            serde_json::json!({"currentCharge": 50, "isCharging": false, "thresholdEvent": 0}),
        );
        state.packet_router.route("d1", packet).await.unwrap();
        assert!(state.plugins.battery.get_battery("d1").is_some());

        state
            .plugin_registry
            .disconnect_plugin("battery", "d1")
            .await;

        assert!(
            state.plugins.battery.get_battery("d1").is_none(),
            "what it held for the device is gone"
        );
    }

    /// A plugin whose packet handler takes time, and stores the device
    /// at its end, the way the sftp handler stores credentials after an
    /// await. Its teardown drops what it holds for the device.
    struct SlowHolder {
        held: std::sync::Mutex<std::collections::HashSet<String>>,
    }

    #[async_trait::async_trait]
    impl crate::plugins::Plugin for SlowHolder {
        fn name(&self) -> &str {
            "slowholder"
        }
        fn incoming_capabilities(&self) -> Vec<String> {
            vec!["kdeconnect.slowholder".to_string()]
        }
        fn outgoing_capabilities(&self) -> Vec<String> {
            Vec::new()
        }
        async fn handle_packet(
            &self,
            device_id: &str,
            _packet: crate::protocol::types::Packet,
        ) -> crate::utils::errors::Result<Option<Vec<crate::protocol::types::Packet>>> {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            self.held.lock().unwrap().insert(device_id.to_string());
            Ok(None)
        }
        fn on_connected(&self, _device_id: &str) -> Vec<crate::protocol::types::Packet> {
            Vec::new()
        }
        async fn on_disconnected(&self, device_id: &str) {
            self.held.lock().unwrap().remove(device_id);
        }
    }

    /// A switch-off that lands while one of the device's packets is being
    /// handled waits for it, so its teardown drops what that packet stored.
    /// Without the wait the handler stores it after the teardown, and the
    /// plugin, now off, keeps it.
    #[tokio::test]
    async fn test_a_switch_off_waits_for_a_packet_being_handled() {
        const PHONE: &str = "phoneaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).unwrap());
        let plugin = Arc::new(SlowHolder {
            held: std::sync::Mutex::new(std::collections::HashSet::new()),
        });
        state
            .plugin_registry
            .register(plugin.clone() as Arc<dyn crate::plugins::Plugin>)
            .await;
        state.initialize().await.unwrap();
        state
            .registry
            .add(crate::device::Device::new(
                PHONE.to_string(),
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
            .insert(PHONE.to_string(), jiff::Timestamp::now());
        state.connection_manager.mark_generation_for_test(PHONE, 7);

        let delivery = tokio::spawn({
            let state = state.clone();
            async move {
                let packet = crate::protocol::types::Packet::new(
                    "kdeconnect.slowholder".to_string(),
                    serde_json::json!({}),
                );
                state.packet_router.route(PHONE, packet).await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        crate::services::plugin_switch::set_plugin_switch(
            &state,
            &PHONE.to_string(),
            "slowholder",
            false,
        )
        .await
        .unwrap();
        delivery.await.unwrap().unwrap();

        assert!(
            plugin.held.lock().unwrap().is_empty(),
            "the off plugin holds nothing for the phone"
        );
    }

    /// Loading the plugins also tells the switches which plugin sends each
    /// packet type — what `send_packet` reads before it refuses a send.
    #[tokio::test]
    async fn test_state_indexes_each_plugins_outgoing_packet_types() {
        let (state, _temp) =
            initialized_state(crate::config::settings::PluginsConfig::default()).await;
        assert_eq!(
            state
                .plugin_switches
                .blocked_outgoing("d1", "kdeconnect.battery.request"),
            None
        );
        assert_eq!(
            state
                .plugin_switches
                .blocked_outgoing("d1", "kdeconnect.ping"),
            None
        );

        let config = crate::config::settings::PluginsConfig {
            enable: Vec::new(),
            disable: vec!["battery".to_string(), "ping".to_string()],
        };
        let (state, _temp) = initialized_state(config).await;
        assert_eq!(
            state
                .plugin_switches
                .blocked_outgoing("d1", "kdeconnect.battery.request")
                .as_deref(),
            Some("battery")
        );
        assert_eq!(
            state
                .plugin_switches
                .blocked_outgoing("d1", "kdeconnect.ping")
                .as_deref(),
            Some("ping")
        );
        assert_eq!(
            state
                .plugin_switches
                .blocked_outgoing("d1", "kdeconnect.no-plugin-sends-this"),
            None
        );
    }

    /// A name in `[plugins] enable` or `disable` that no registered plugin
    /// answers to is kept and reported once, at warn, with the list it sat
    /// in. Names that match a plugin are not reported.
    #[test]
    fn test_unknown_config_names_are_reported_once_each() {
        use crate::utils::deferred_logs::DeferredLogs;
        use tracing::Level;
        let switches = PluginSwitches::new(
            &crate::config::settings::PluginsConfig {
                enable: vec!["bogus".to_string(), "battery".to_string()],
                disable: vec!["ghost".to_string(), "bogus".to_string()],
            },
            None,
        );
        let registered: std::collections::HashSet<String> =
            ["battery".to_string()].into_iter().collect();

        let ((), logs) =
            DeferredLogs::capture(|| warn_about_unknown_config_names(&switches, &registered));

        let reported: Vec<&str> = logs
            .lines()
            .iter()
            .filter(|(level, _)| *level == Level::WARN)
            .map(|(_, line)| line.as_str())
            .collect();
        assert_eq!(reported.len(), 2, "{reported:?}");
        assert!(reported
            .iter()
            .all(|line| line.contains("unknown_plugin_in_config")));
        assert!(
            reported.iter().any(|line| line.contains("plugin=bogus")),
            "{reported:?}"
        );
        assert!(
            reported.iter().any(|line| line.contains("plugin=ghost")),
            "{reported:?}"
        );
        assert!(
            reported.iter().any(|line| line.contains("list=disable")),
            "{reported:?}"
        );
    }

    /// The registry gets the same switches the connection manager got: a
    /// plugin that is off for a device is not told the device connected.
    #[tokio::test]
    async fn test_state_hands_the_switches_to_the_plugin_registry() {
        let config = crate::config::settings::PluginsConfig {
            enable: Vec::new(),
            disable: vec!["battery".to_string()],
        };
        let (state, _temp) = initialized_state(config).await;
        let packets = state.plugin_registry.notify_connected("d1").await;
        assert!(
            packets
                .iter()
                .all(|packet| packet.packet_type != "kdeconnect.battery.request"),
            "battery is off for d1, so it sends no connect-time packet: {packets:?}"
        );

        let (state, _temp) =
            initialized_state(crate::config::settings::PluginsConfig::default()).await;
        let packets = state.plugin_registry.notify_connected("d1").await;
        assert!(
            packets
                .iter()
                .any(|packet| packet.packet_type == "kdeconnect.battery.request"),
            "battery is on, so it asks for the state: {packets:?}"
        );
    }

    /// Regression for the 2026-09-02 audit finding A2: `AppState::new`
    /// built the registry's paired-ids handle from one `PairingHandler`
    /// and then stored a DIFFERENT `PairingHandler` in the state, so the
    /// registry never saw a real pairing and `devices.json` was always
    /// written as `{}`. The registry's own unit tests wire the handle by
    /// hand and could not catch it; only a test through `AppState` can.
    #[tokio::test]
    async fn test_registry_persists_a_device_the_live_pairing_handler_marks_paired() {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        let state = AppState::new_without_input(settings).unwrap();

        let id = "paired-device-aaaaaaaaaaaaaaaaaaaaa".to_string();
        state
            .pairing_handler
            .paired_handle()
            .write()
            .await
            .insert(id.clone(), jiff::Timestamp::now());

        let device = Device::new(id.clone(), "Phone".to_string(), DeviceType::Phone, 8);
        state.registry.add(device).await.unwrap();

        let json = std::fs::read_to_string(temp.path().join("devices.json")).unwrap();
        assert!(
            json.contains(&id),
            "devices.json must carry a device the live pairing handler says is paired; got {json}"
        );
    }
}
