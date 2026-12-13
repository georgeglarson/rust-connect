//! Plugin loader
//!
//! Single Responsibility: Create and register all built-in plugins.

use super::registry::PluginRegistry;
use super::{PluginAccess, PluginEventBroadcaster};
use crate::device::EventBroadcaster;
use std::sync::Arc;

// Each argument is one of the daemon's shared parts, handed on as it is.
#[allow(clippy::too_many_arguments)]
pub fn load_default_plugins(
    plugin_events: Arc<PluginEventBroadcaster>,
    cert_manager: Arc<crate::protocol::crypto::CertificateManager>,
    connection_manager: Arc<crate::protocol::ConnectionManager>,
    pairing_handler: Arc<crate::protocol::pairing::PairingHandler>,
    device_settings: Arc<super::DeviceSettingsStore>,
    plugin_switches: Arc<super::PluginSwitches>,
    registry: Arc<crate::device::DeviceRegistry>,
    settings: &crate::config::settings::AppSettings,
    enable_input: bool,
    device_broadcaster: Arc<EventBroadcaster>,
    popups: Arc<super::DesktopPopups>,
    page: Option<Arc<crate::services::web_page::WebPage>>,
) -> PluginAccess {
    let desktop_input = Arc::new(if enable_input {
        super::DesktopInput::of_this_computer()
    } else {
        super::DesktopInput::default()
    });

    // The connection manager is the fan-out path for local clipboard
    // changes; the session clipboard backend itself is enabled only at
    // the production entry point (bootstrap.rs create_state).
    let clipboard = Arc::new(
        super::ClipboardPlugin::new(plugin_events.clone())
            .with_device_settings(device_settings.clone())
            .with_files(settings.data_dir.join("clipboard"))
            .with_connection_manager(connection_manager.clone()),
    );

    let notifying_apps = Arc::new(super::NotifyingApps::new(
        settings.data_dir.join("notifying-apps.json"),
    ));
    let output_mutes: Arc<super::OutputMutes> = Arc::default();

    PluginAccess {
        share: Arc::new(
            super::SharePlugin::new()
                .with_devices(registry.clone())
                .with_popups(popups.clone())
                .with_cert_manager(cert_manager.clone())
                .with_connection_manager(connection_manager.clone())
                .with_events(plugin_events.clone())
                .with_clipboard(clipboard.clone())
                .with_device_settings(device_settings.clone()),
        ),
        battery: Arc::new(super::BatteryPlugin::new(plugin_events.clone())),
        sms: Arc::new(
            super::SmsPlugin::with_events(plugin_events.clone())
                .with_folder(settings.data_dir.join("messages"))
                .with_connection_manager(connection_manager.clone()),
        ),
        clipboard: clipboard.clone(),
        // Same fan-out wiring as clipboard: local player updates must reach
        // devices outside handle_packet. The session D-Bus backend itself is
        // enabled only at the production entry point (bootstrap.rs).
        mpris: Arc::new(
            super::MprisPlugin::new(plugin_events.clone())
                .with_connection_manager(connection_manager.clone())
                .with_device_settings(device_settings.clone())
                .with_album_art(settings.data_dir.join("album-art")),
        ),
        notification: Arc::new(
            super::NotificationPlugin::with_storage(
                plugin_events.clone(),
                settings.data_dir.clone(),
                cert_manager.clone(),
                connection_manager.clone(),
            )
            // Remember what we showed, so a daemon restart does not pop
            // every notification the phone is still holding. The file
            // lives in the runtime directory, so a reboot starts clean.
            .with_shown_memory(super::notification::shown_memory_path_from_env())
            .with_page(page.clone())
            .with_clipboard(clipboard.clone())
            .with_popups(popups.clone()),
        ),
        telephony: Arc::new(super::TelephonyPlugin::new(plugin_events.clone())),
        // Session D-Bus pause backend is enabled only at the production
        // entry point (bootstrap.rs create_state), same as clipboard/mpris.
        pausemusic: Arc::new(
            super::PausemusicPlugin::new()
                .with_device_settings(device_settings.clone())
                .with_output_mutes(output_mutes.clone()),
        ),
        connectivity: Arc::new(super::ConnectivityPlugin::new(plugin_events.clone())),
        sftp: Arc::new(
            super::SftpPlugin::with_events_and_data_dir(
                plugin_events.clone(),
                settings.data_dir.clone(),
            )
            .with_connection_manager(connection_manager.clone())
            .with_devices(registry.clone())
            .with_device_settings(device_settings.clone())
            .with_popups(popups.clone()),
        ),
        mousepad: Arc::new(super::mousepad::MousepadPlugin::new(desktop_input.clone())),
        desktop_input: desktop_input.clone(),
        lock: Arc::new(
            super::LockPlugin::new()
                .with_events(plugin_events.clone())
                .with_device_settings(device_settings.clone())
                .with_popups(popups.clone()),
        ),
        // The systemvolume provider side needs the connection manager
        // so pactl subscribe events can push live deltas to paired
        // phones; the controller side shares the same plugin instance.
        systemvolume: Arc::new(
            super::SystemVolumePlugin::new()
                .with_connection_manager(connection_manager.clone(), plugin_events.clone()),
        ),
        ping: Arc::new(super::PingPlugin::new().with_popups(popups.clone())),
        findmyphone: Arc::new(super::FindMyPhonePlugin::new()),
        findthisdevice: Arc::new(
            super::FindThisDevicePlugin::new()
                .with_popups(popups.clone())
                .with_events(plugin_events.clone())
                .with_device_settings(device_settings.clone())
                .with_output_mutes(output_mutes),
        ),
        presenter: {
            let presenter = super::PresenterPlugin::new(desktop_input.clone())
                .with_device_settings(device_settings.clone());
            Arc::new(if enable_input {
                presenter.with_pointer_on_screen()
            } else {
                presenter
            })
        },
        shareinputdevicesremote: Arc::new(
            super::ShareInputDevicesRemotePlugin::new(desktop_input)
                .with_switches(plugin_switches)
                .with_connection_manager(connection_manager.clone()),
        ),
        virtualmonitor: Arc::new(
            super::VirtualMonitorPlugin::new()
                .with_popups(popups.clone())
                .with_events(plugin_events.clone())
                .with_connection_manager(connection_manager.clone()),
        ),
        mmtelephony: Arc::default(),
        contacts: Arc::new(
            super::ContactsPlugin::with_events(plugin_events.clone())
                .with_folder(settings.data_dir.join("contacts"))
                .with_device_settings(device_settings.clone()),
        ),
        runcommand: Arc::new(
            super::RuncommandPlugin::new()
                .with_connection_manager(connection_manager.clone())
                .with_device_settings(device_settings.clone())
                .with_registry(registry.clone())
                .with_editor(page),
        ),
        sendnotifications: Arc::new(
            super::SendNotificationsPlugin::new(plugin_events.clone(), pairing_handler.clone())
                .with_connection_manager(connection_manager.clone())
                .with_device_settings(device_settings.clone())
                .with_notifying_apps(notifying_apps),
        ),
        remotekeyboard: Arc::new(super::RemoteKeyboardPlugin::new(plugin_events.clone())),
        digitizer: Arc::new(super::DigitizerPlugin::new().with_popups(popups.clone())),
        // Session D-Bus screensaver backend is enabled only at the
        // production entry point (bootstrap.rs create_state).
        screensaver_inhibit: Arc::new(super::ScreensaverInhibitPlugin::new()),
        remotecommands: Arc::new(
            super::RemoteCommandsPlugin::new(plugin_events.clone())
                .with_folder(settings.data_dir.join("remote-commands")),
        ),
        // Session portal backend is enabled only at the production
        // entry point (bootstrap.rs create_state), same gate as
        // clipboard/mpris/screensaver_inhibit/pausemusic/systemvolume.
        //
        // The capability gate (Task #1042 fix lane B) needs the
        // device-event broadcaster — the subscription lives in
        // `spawn_capability_gate` and reacts to
        // `StateChanged(Connected/Disconnected)` to activate on the
        // first capable peer and deactivate on the last one leaving.
        //
        // The pairing handler (panel M4 round 3 fix — security
        // headline) is the predicate that separates an
        // already-handshaked unpaired LAN peer from a trusted
        // consumer. The fan-out filter and the activation gate both
        // read it; without this wire, an unpaired connected-capable
        // peer is a relay target for captured keystrokes / motion.
        shareinputdevices: Arc::new(
            super::ShareInputDevicesPlugin::new()
                .with_connection_manager(connection_manager.clone())
                .with_pairing_handler(pairing_handler.clone())
                .with_event_broadcaster(device_broadcaster.clone())
                .with_device_settings(device_settings.clone()),
        ),
    }
}

pub async fn load_all(registry: &PluginRegistry, plugins: &PluginAccess) {
    for plugin in plugins.all() {
        registry.register(plugin).await;
    }
}

// Test-only helper that wires every plugin explicitly; the flat parameter list is
// intentional so each plugin's registration can be asserted individually.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn load_all_with_plugins(
    registry: &PluginRegistry,
    _plugin_events: std::sync::Arc<super::PluginEventBroadcaster>,
    share_plugin: std::sync::Arc<super::SharePlugin>,
    battery_plugin: std::sync::Arc<super::BatteryPlugin>,
    sms_plugin: std::sync::Arc<super::SmsPlugin>,
    clipboard_plugin: std::sync::Arc<super::ClipboardPlugin>,
    mpris_plugin: std::sync::Arc<super::MprisPlugin>,
    notification_plugin: std::sync::Arc<super::NotificationPlugin>,
    telephony_plugin: std::sync::Arc<super::TelephonyPlugin>,
    pairing_handler: std::sync::Arc<crate::protocol::pairing::PairingHandler>,
) {
    use super::contacts::ContactsPlugin;
    use super::findmyphone::FindMyPhonePlugin;
    use super::lock::LockPlugin;
    use super::mousepad::MousepadPlugin;
    use super::pausemusic::PausemusicPlugin;
    use super::ping::PingPlugin;
    use super::plugin::Plugin;
    use super::presenter::PresenterPlugin;
    use super::runcommand::RuncommandPlugin;
    use super::systemvolume::SystemVolumePlugin;

    let plugins: Vec<std::sync::Arc<dyn Plugin>> = vec![
        std::sync::Arc::new(PingPlugin::new()),
        battery_plugin,
        notification_plugin,
        sms_plugin,
        clipboard_plugin,
        share_plugin,
        mpris_plugin,
        telephony_plugin,
        std::sync::Arc::new(PausemusicPlugin::new()),
        std::sync::Arc::new(MousepadPlugin::default()),
        std::sync::Arc::new(LockPlugin::new()),
        std::sync::Arc::new(SystemVolumePlugin::new()),
        std::sync::Arc::new(FindMyPhonePlugin::new()),
        std::sync::Arc::new(PresenterPlugin::default()),
        std::sync::Arc::new(ContactsPlugin::new()),
        std::sync::Arc::new(RuncommandPlugin::new()),
        std::sync::Arc::new(super::sendnotifications::SendNotificationsPlugin::new(
            _plugin_events.clone(),
            pairing_handler.clone(),
        )),
        std::sync::Arc::new(super::remotekeyboard::RemoteKeyboardPlugin::new(
            _plugin_events.clone(),
        )),
        std::sync::Arc::new(super::digitizer::DigitizerPlugin::new()),
        std::sync::Arc::new(super::remotecommands::RemoteCommandsPlugin::new(
            _plugin_events.clone(),
        )),
    ];

    for plugin in plugins {
        registry.register(plugin).await;
    }
}
