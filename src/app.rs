//! Application state shared across all components
//!
//! Single Responsibility: Hold and provide access to shared state.

use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::config::settings::AppSettings;
use crate::device::{DeviceRegistry, EventBroadcaster, LifecycleManager};
use crate::plugins::{PluginAccess, PluginEventBroadcaster, PluginRegistry, PluginSwitches};
use crate::protocol::{CertificateManager, ConnectionManager, PacketRouter, PairingHandler};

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

        let connection_manager = Arc::new(ConnectionManager::new(cert_manager.clone())?);
        // The identity unicast (the mDNS resolve and the reverse-connection
        // fallback) targets 1716 — where stock Android listens, and where
        // it cannot be told otherwise — AND our configured `udp_port` when
        // it differs. The connection manager is the ONE source both
        // senders read.
        connection_manager.set_discovery_udp_port(settings.udp_port);
        connection_manager.set_plugin_switches(plugin_switches.clone());
        let packet_router = Arc::new(PacketRouter::new());
        // Wire the connection manager so `notify_disconnected` stands
        // down when a same-cert replacement is already live for the
        // device (audit §C, registry-level supersede guard).
        let plugin_registry =
            Arc::new(PluginRegistry::new().with_connection_manager(connection_manager.clone()));
        let plugin_events = Arc::new(PluginEventBroadcaster::new(256, "plugin"));
        let shutdown = CancellationToken::new();
        let started_at = Instant::now();

        let plugins = crate::plugins::load_default_plugins(
            plugin_events.clone(),
            cert_manager.clone(),
            connection_manager.clone(),
            pairing_handler.clone(),
            settings.data_dir.clone(),
            enable_input,
            broadcaster.clone(),
        );

        // Populate the runcommand allowlist from the config file at boot.
        // There is intentionally no runtime write path (no REST, no DBus,
        // no signal handler) — the allowlist can only change by editing
        // the config and restarting the daemon. Empty config keeps the
        // prior safe-by-default behavior (every request blocked).
        plugins
            .runcommand
            .register_from_config(&settings.runcommand);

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
            shutdown,
            started_at,
            plugins,
        })
    }

    pub async fn init_plugins(&self) {
        crate::plugins::load_all(&self.plugin_registry, &self.plugins).await;

        let plugin_registry = self.plugin_registry.clone();
        let packet_router = self.packet_router.clone();
        for plugin_name in self.plugin_registry.list().await {
            if let Some(plugin) = plugin_registry.get(&plugin_name).await {
                for cap in plugin.incoming_capabilities() {
                    let plugin = plugin.clone();
                    packet_router
                        .register(&cap, move |device_id, packet| {
                            let device_id = device_id.to_string();
                            let plugin = plugin.clone();
                            async move { plugin.handle_packet(&device_id, packet).await }
                        })
                        .await;
                }
            }
        }
    }

    pub async fn initialize(&self) -> crate::utils::Result<()> {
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
            .insert(id.clone(), chrono::Utc::now());

        let device = Device::new(id.clone(), "Phone".to_string(), DeviceType::Phone, 8);
        state.registry.add(device).await.unwrap();

        let json = std::fs::read_to_string(temp.path().join("devices.json")).unwrap();
        assert!(
            json.contains(&id),
            "devices.json must carry a device the live pairing handler says is paired; got {json}"
        );
    }
}
