//! Plugin registry
//!
//! Single Responsibility: Store and look up plugins by capability.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::FutureExt;
use tokio::sync::RwLock;
use tracing::{debug, error, info};

use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};
use crate::utils::panic::payload_message;

use super::plugin::Plugin;

#[derive(Debug, Clone, serde::Serialize)]
pub struct PluginInfo {
    pub name: String,
    pub incoming_capabilities: Vec<String>,
    pub outgoing_capabilities: Vec<String>,
}

pub struct PluginRegistry {
    plugins: Arc<RwLock<HashMap<String, Arc<dyn Plugin>>>>,
    capability_index: Arc<RwLock<HashMap<String, Vec<String>>>>,
    /// Optional reference to the connection manager. When wired, the
    /// registry treats `notify_disconnected` as advisory only: a live
    /// generation for the device means the session continues and the
    /// incoming teardown is stale. Plugin state is per-device, not
    /// per-link — every plugin's view is stale together, so one guard
    /// covers them all. `None` falls through to the previous behavior
    /// (dispatch every teardown), which keeps every existing test and
    /// harness that never wired a connection manager working unchanged.
    connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    /// Optional per-device plugin switches. When wired, a plugin that is
    /// off for a device gets no hook and no packet for it. `None` falls
    /// through to the previous behavior (deliver every hook).
    plugin_switches: Option<Arc<super::switches::PluginSwitches>>,
    /// Plugin names in the order they were registered: the only stable
    /// order (the map's own iteration order changes from run to run).
    order: Arc<RwLock<Vec<String>>>,
    /// `(device_id, plugin)` pairs whose plugin heard the device connect,
    /// or was handed one of its packets, and has not heard it disconnect
    /// since. The teardown follows this, not the switch: a plugin switched
    /// off after it connected still holds what it took for the device.
    hooked: Arc<std::sync::Mutex<HashSet<(String, String)>>>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self {
            plugins: Arc::new(RwLock::new(HashMap::new())),
            capability_index: Arc::new(RwLock::new(HashMap::new())),
            connection_manager: None,
            plugin_switches: None,
            order: Arc::new(RwLock::new(Vec::new())),
            hooked: Arc::new(std::sync::Mutex::new(HashSet::new())),
        }
    }

    /// Wire the per-device plugin switches the hooks and the packet
    /// dispatch read. Mirrors `with_connection_manager`.
    pub fn with_plugin_switches(mut self, switches: Arc<super::switches::PluginSwitches>) -> Self {
        self.plugin_switches = Some(switches);
        self
    }

    /// Wire the connection manager so the registry can stand down
    /// `notify_disconnected` when a same-cert replacement is already live
    /// for the device. The audit §C residual window (a replacement can
    /// register between the guard check and the plugin dispatch) is
    /// recorded in FINDINGS.md — closing it would require threading a
    /// generation through the `Plugin` trait, which buys nothing
    /// measurable against 17 impls of churn.
    pub fn with_connection_manager(mut self, cm: Arc<crate::protocol::ConnectionManager>) -> Self {
        self.connection_manager = Some(cm);
        self
    }

    pub async fn register(&self, plugin: Arc<dyn Plugin>) {
        let name = plugin.name().to_string();
        let capabilities = plugin.incoming_capabilities();

        let old_capabilities = {
            let mut plugins = self.plugins.write().await;
            debug!(plugin = %name, event = "plugin_registered", "Registered plugin");
            let old = plugins
                .insert(name.clone(), plugin)
                .map(|old| old.incoming_capabilities());
            if old.is_none() {
                self.order.write().await.push(name.clone());
            }
            old
        };

        {
            let mut index = self.capability_index.write().await;
            // Replacing a plugin under the same name: strip its OLD
            // capabilities first — otherwise the index would route packet
            // types the replacement doesn't declare.
            if let Some(old_capabilities) = old_capabilities {
                for cap in old_capabilities {
                    if let Some(names) = index.get_mut(&cap) {
                        names.retain(|n| n != &name);
                        if names.is_empty() {
                            index.remove(&cap);
                        }
                    }
                }
            }
            for cap in capabilities {
                debug!(
                    plugin = %name,
                    capability = %cap,
                    event = "capability_registered",
                    "Registered capability"
                );
                // 1:N — more than one plugin may consume a packet type
                // (telephony + pausemusic both take kdeconnect.telephony);
                // a plain insert would silently clobber the first.
                let names = index.entry(cap).or_default();
                if !names.contains(&name) {
                    names.push(name.clone());
                }
            }
        }
    }

    pub async fn unregister(&self, name: &str) -> bool {
        let mut plugins = self.plugins.write().await;
        if let Some(plugin) = plugins.remove(name) {
            self.order.write().await.retain(|n| n != name);
            let caps = plugin.incoming_capabilities();
            drop(plugins);

            let mut index = self.capability_index.write().await;
            for cap in caps {
                // Remove only THIS plugin from the capability's list;
                // dropping the whole key would strip other consumers.
                if let Some(names) = index.get_mut(&cap) {
                    names.retain(|n| n != name);
                    if names.is_empty() {
                        index.remove(&cap);
                    }
                }
            }
            debug!(plugin = %name, event = "plugin_unregistered", "Unregistered plugin");
            true
        } else {
            false
        }
    }

    /// The first plugin registered for a capability. Kept for callers that
    /// expect one; new code that needs every consumer should use
    /// [`Self::get_all_by_capability`]. NOTE: pre-1:N this was LAST-wins
    /// (a plain `HashMap::insert` clobbered the previous registration);
    /// the flip to first-wins is deliberate — registration order is the
    /// only stable order.
    /// Index names that no longer resolve (unregister's two-lock window)
    /// are skipped, same tolerance as `get_all_by_capability`.
    pub async fn get_by_capability(&self, capability: &str) -> Option<Arc<dyn Plugin>> {
        let index = self.capability_index.read().await;
        let names = index.get(capability)?;
        let plugins = self.plugins.read().await;
        names.iter().find_map(|n| plugins.get(n).cloned())
    }

    /// Every plugin registered for a capability, in registration order.
    pub async fn get_all_by_capability(&self, capability: &str) -> Vec<Arc<dyn Plugin>> {
        let index = self.capability_index.read().await;
        let Some(names) = index.get(capability) else {
            return Vec::new();
        };
        let plugins = self.plugins.read().await;
        names
            .iter()
            .filter_map(|n| plugins.get(n).cloned())
            .collect()
    }

    pub async fn get(&self, name: &str) -> Option<Arc<dyn Plugin>> {
        let plugins = self.plugins.read().await;
        plugins.get(name).cloned()
    }

    /// Every registered plugin's name, in registration order.
    pub async fn list(&self) -> Vec<String> {
        self.order.read().await.clone()
    }

    pub async fn list_with_capabilities(&self) -> Vec<PluginInfo> {
        let plugins = self.plugins.read().await;
        plugins
            .values()
            .map(|p| PluginInfo {
                name: p.name().to_string(),
                incoming_capabilities: p.incoming_capabilities(),
                outgoing_capabilities: p.outgoing_capabilities(),
            })
            .collect()
    }

    pub async fn handle_packet(
        &self,
        device_id: &str,
        packet_type: &str,
        packet: Packet,
    ) -> Result<Option<Vec<Packet>>> {
        let plugins = self.get_all_by_capability(packet_type).await;
        if plugins.is_empty() {
            return Err(Error::NoPluginForPacketType(packet_type.to_string()));
        }

        // 1:N fan-out, mirroring the PacketRouter: every consumer of a
        // shared capability (telephony + pausemusic on kdeconnect.telephony)
        // gets the packet; responses merge; a failing plugin is logged and
        // doesn't starve its siblings, but when NO handler succeeded the
        // first error surfaces (an Ok(None) sibling still counts as
        // processed). NOT the hot path — production dispatch goes through
        // PacketRouter (app.rs init_plugins) — so this keeps a plain loop
        // and pays one packet clone per plugin for clarity (the
        // router's last-handler clone optimization is not worth
        // duplicating here).
        let mut all_responses = Vec::new();
        let mut first_error: Option<Error> = None;
        let mut any_ok = false;
        for plugin in plugins {
            if self.packet_dropped_for_disabled(plugin.name(), device_id, packet_type) {
                continue;
            }
            self.note_packet_delivered(plugin.name(), device_id);
            // A panicking plugin must not unwind out of the fan-out: the
            // siblings still have packets to handle. The router catches
            // the same way; the panic surfaces as a handler failure.
            // The call sits inside the caught block too: an implementation
            // that panics before returning its future is caught as well.
            let result =
                AssertUnwindSafe(async { plugin.handle_packet(device_id, packet.clone()).await })
                    .catch_unwind()
                    .await;
            match result {
                Ok(Ok(Some(mut responses))) => {
                    any_ok = true;
                    all_responses.append(&mut responses);
                }
                Ok(Ok(None)) => {
                    any_ok = true;
                }
                Ok(Err(e)) => {
                    error!(
                        device_id = %device_id,
                        plugin = plugin.name(),
                        error = %e,
                        event = "plugin_error",
                        "Plugin returned error handling packet"
                    );
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
                Err(panic) => {
                    let panic_msg =
                        log_hook_panic(plugin.name(), device_id, "handle_packet", panic);
                    if first_error.is_none() {
                        first_error = Some(Error::Internal(format!(
                            "Plugin panicked handling {packet_type}: {panic_msg}"
                        )));
                    }
                }
            }
        }
        if !all_responses.is_empty() {
            Ok(Some(all_responses))
        } else if !any_ok {
            match first_error {
                Some(e) => Err(e),
                None => Ok(None),
            }
        } else {
            Ok(None)
        }
    }

    pub async fn notify_connected(&self, device_id: &str) -> Vec<Packet> {
        // A switch change for this device waits for the connect, and the
        // connect for a change in flight: each sees the other's result.
        let _transition = self.begin_transition(device_id).await;
        let plugins = self.plugins.read().await;
        let mut packets = Vec::new();
        for (name, plugin) in plugins.iter() {
            if self.is_off_for(name, device_id) {
                continue;
            }
            packets.append(&mut self.dispatch_connected(name, plugin, device_id));
        }
        packets
    }

    /// Run one plugin's `on_connected` for a device, whatever its switch
    /// says — the caller decided — and remember that it connected, so the
    /// teardown reaches it. Used when a plugin is turned on for a device
    /// that is already connected. Unknown name: no packets.
    pub async fn connect_plugin(&self, name: &str, device_id: &str) -> Vec<Packet> {
        let Some(plugin) = self.get(name).await else {
            return Vec::new();
        };
        self.dispatch_connected(name, &plugin, device_id)
    }

    /// Have every plugin drop what it keeps of a device, whatever its
    /// switch says.
    pub async fn forget_device(&self, device_id: &str) {
        for name in self.list().await {
            self.forget_for_plugin(&name, device_id).await;
        }
    }

    /// Have one plugin drop what it keeps of a device. Unknown name:
    /// nothing.
    pub async fn forget_for_plugin(&self, name: &str, device_id: &str) {
        let Some(plugin) = self.get(name).await else {
            return;
        };
        let forgotten = AssertUnwindSafe(plugin.forget(device_id)).catch_unwind();
        if let Err(panic) = forgotten.await {
            log_hook_panic(name, device_id, "forget", panic);
        }
    }

    /// Run one plugin's `on_disconnected` for a device and forget that it
    /// connected. Used when a plugin is turned off for a device that is
    /// still connected. Unknown name: nothing.
    pub async fn disconnect_plugin(&self, name: &str, device_id: &str) {
        let Some(plugin) = self.get(name).await else {
            return;
        };
        // Only a plugin that is running for the device has something to
        // tear down; the device's own teardown may already have done it.
        if self.forget_hooked(name, device_id) {
            dispatch_disconnected(name, &plugin, device_id).await;
        }
    }

    /// The device's switch lock, when switches are wired; `None` (no
    /// lock) for a registry without them.
    async fn begin_transition(&self, device_id: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        match &self.plugin_switches {
            Some(switches) => Some(switches.begin_transition(device_id).await),
            None => None,
        }
    }

    fn dispatch_connected(
        &self,
        name: &str,
        plugin: &Arc<dyn Plugin>,
        device_id: &str,
    ) -> Vec<Packet> {
        // Recorded before the call: a plugin that panics part-way may
        // still hold something, and its teardown is what lets it go.
        self.hooked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((device_id.to_string(), name.to_string()));
        // A panicking plugin must not unwind out of the fan-out: the
        // siblings still need to hear about the connection. The
        // panicking plugin contributes no packets.
        let produced =
            std::panic::catch_unwind(AssertUnwindSafe(|| plugin.on_connected(device_id)));
        match produced {
            Ok(p) => {
                debug!(plugin = %name, device_id = %device_id, event = "plugin_connected", "Notified plugin of connection");
                p
            }
            Err(panic) => {
                log_hook_panic(name, device_id, "on_connected", panic);
                Vec::new()
            }
        }
    }

    /// Record that `name` was handed a packet from `device_id`. It may
    /// hold something for the device now (a battery level, sftp
    /// credentials) even if its connect hook has not run yet, so the
    /// teardown reaches it from here on.
    pub fn note_packet_delivered(&self, name: &str, device_id: &str) {
        self.hooked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((device_id.to_string(), name.to_string()));
    }

    /// Forget that `name` connected for `device_id`; true if it had.
    fn forget_hooked(&self, name: &str, device_id: &str) -> bool {
        self.hooked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(device_id.to_string(), name.to_string()))
    }

    pub async fn notify_disconnected(&self, device_id: &str) {
        // A switch change for this device waits for the teardown, and the
        // teardown for a change in flight (a plugin it turned on is then in
        // the record the teardown follows). Taken before the guard below,
        // so a reconnect made during the wait is seen.
        let _transition = self.begin_transition(device_id).await;

        // Generation-scoped guard (audit §C). If a live generation
        // exists for the device, the session continues and the
        // incoming teardown is stale — do not dispatch to any plugin.
        // Plugin state is per-device, not per-link: every plugin's
        // view of the device is stale at once, so the single guard
        // covers them all (sftp creds, screensaver slot, notification
        // history, …). Read-only — never mutate the manager from here.
        // A teardown meant while a connection exists is `notify_unpaired`.
        if let Some(cm) = &self.connection_manager {
            let id = device_id.to_string();
            if cm.get_generation(&id).await.is_some() {
                info!(
                    device_id = %device_id,
                    event = "teardown_superseded_by_live_replacement",
                    "Stale teardown while a live connection holds the device; not dispatching to plugins"
                );
                return;
            }
        }
        self.tear_down(device_id).await;
    }

    /// Have the plugins let go of a device that is no longer paired,
    /// connected as it may still be.
    pub async fn notify_unpaired(&self, device_id: &str) {
        let _transition = self.begin_transition(device_id).await;
        self.tear_down(device_id).await;
    }

    /// The caller holds the device's transition.
    async fn tear_down(&self, device_id: &str) {
        // Snapshot the plugin Arcs and release the read guard BEFORE
        // awaiting: plugin cleanup (sftp unmounts, up to `mount_timeout`
        // each) can hold the loop for seconds, and keeping the guard
        // across the awaits blocks every register/unregister for the
        // whole wait (PR #40 review).
        let plugins: Vec<(String, Arc<dyn Plugin>)> = self
            .plugins
            .read()
            .await
            .iter()
            .map(|(name, plugin)| (name.clone(), Arc::clone(plugin)))
            .collect();
        for (name, plugin) in &plugins {
            // A plugin that connected for this device tears down, even if
            // it has been switched off since. One that is off and never
            // connected has nothing to tear down.
            let connected = self.forget_hooked(name, device_id);
            if !connected && self.is_off_for(name, device_id) {
                continue;
            }
            dispatch_disconnected(name, plugin, device_id).await;
        }
    }

    /// Whether `plugin` is off for `device_id`. False when no switches are
    /// wired: the registry then delivers every hook.
    fn is_off_for(&self, plugin: &str, device_id: &str) -> bool {
        self.plugin_switches
            .as_ref()
            .is_some_and(|switches| !switches.is_enabled(plugin, device_id))
    }

    /// True, after a debug line, when `plugin` is off for `device_id`: the
    /// caller then drops the packet without calling the plugin.
    fn packet_dropped_for_disabled(
        &self,
        plugin: &str,
        device_id: &str,
        packet_type: &str,
    ) -> bool {
        if !self.is_off_for(plugin, device_id) {
            return false;
        }
        debug!(
            device_id = %device_id,
            plugin = %plugin,
            packet_type = %packet_type,
            event = "packet_dropped_plugin_disabled",
            "Dropped a packet for a plugin that is turned off for this device"
        );
        true
    }
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Run one plugin's `on_disconnected`. A panicking plugin must not unwind
/// out of the fan-out: the siblings still have to tear their state down.
async fn dispatch_disconnected(name: &str, plugin: &Arc<dyn Plugin>, device_id: &str) {
    let result = AssertUnwindSafe(async { plugin.on_disconnected(device_id).await })
        .catch_unwind()
        .await;
    match result {
        Ok(()) => {
            debug!(plugin = %name, device_id = %device_id, event = "plugin_disconnected", "Notified plugin of disconnection");
        }
        Err(panic) => {
            log_hook_panic(name, device_id, "on_disconnected", panic);
        }
    }
}

/// Log a plugin hook's panic and return its message. The event name is
/// the router's (`plugin_panic`), so one log filter finds both.
fn log_hook_panic(
    plugin: &str,
    device_id: &str,
    hook: &'static str,
    panic: Box<dyn std::any::Any + Send>,
) -> String {
    let panic_msg = payload_message(panic);
    error!(
        plugin = %plugin,
        device_id = %device_id,
        panic = %panic_msg,
        event = "plugin_panic",
        hook = hook,
        "A plugin hook panicked; continuing with the others"
    );
    panic_msg
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::plugins::switches::PluginSwitches;
    use crate::utils::test_support::HookRecorder;

    struct MockPlugin {
        name: String,
        incoming: Vec<String>,
    }

    impl MockPlugin {
        fn new(name: &str, incoming: Vec<&str>) -> Self {
            Self {
                name: name.to_string(),
                incoming: incoming.into_iter().map(|s| s.to_string()).collect(),
            }
        }
    }

    #[async_trait::async_trait]
    impl Plugin for MockPlugin {
        fn name(&self) -> &str {
            &self.name
        }

        fn incoming_capabilities(&self) -> Vec<String> {
            self.incoming.clone()
        }

        fn outgoing_capabilities(&self) -> Vec<String> {
            vec![]
        }

        async fn handle_packet(
            &self,
            _device_id: &str,
            _packet: Packet,
        ) -> Result<Option<Vec<Packet>>> {
            Ok(None)
        }
    }

    /// Which lifecycle hook a plugin panics in.
    #[derive(Clone, Copy)]
    enum Hook {
        Connected,
        Disconnected,
        HandlePacket,
    }

    /// Panics in the hook it was built for.
    struct HookPanickingPlugin {
        name: String,
        hook: Hook,
    }

    #[async_trait::async_trait]
    impl Plugin for HookPanickingPlugin {
        fn name(&self) -> &str {
            &self.name
        }

        fn incoming_capabilities(&self) -> Vec<String> {
            vec!["kdeconnect.hooked".to_string()]
        }

        fn outgoing_capabilities(&self) -> Vec<String> {
            vec![]
        }

        async fn handle_packet(
            &self,
            _device_id: &str,
            _packet: Packet,
        ) -> Result<Option<Vec<Packet>>> {
            match self.hook {
                Hook::HandlePacket => panic!("this plugin's packet hook is broken"),
                _ => Ok(None),
            }
        }

        fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
            match self.hook {
                Hook::Connected => panic!("this plugin's connect hook is broken"),
                _ => Vec::new(),
            }
        }

        async fn on_disconnected(&self, _device_id: &str) {
            if let Hook::Disconnected = self.hook {
                panic!("this plugin's disconnect hook is broken");
            }
        }
    }

    /// Records the hooks it was called through.
    struct RecordingPlugin {
        connected: Arc<std::sync::atomic::AtomicBool>,
        disconnected: Arc<std::sync::atomic::AtomicBool>,
        handled: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl Plugin for RecordingPlugin {
        fn name(&self) -> &str {
            "recorder"
        }

        fn incoming_capabilities(&self) -> Vec<String> {
            vec!["kdeconnect.hooked".to_string()]
        }

        fn outgoing_capabilities(&self) -> Vec<String> {
            vec![]
        }

        async fn handle_packet(
            &self,
            _device_id: &str,
            _packet: Packet,
        ) -> Result<Option<Vec<Packet>>> {
            self.handled
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(None)
        }

        fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
            self.connected
                .store(true, std::sync::atomic::Ordering::SeqCst);
            vec![Packet::ping()]
        }

        async fn on_disconnected(&self, _device_id: &str) {
            self.disconnected
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A plugin whose `on_connected` panics must not take the fan-out
    /// down with it: the other plugins still need to hear about the
    /// connection, and the panicking one contributes no packets.
    #[tokio::test]
    async fn test_panicking_on_connected_does_not_stop_the_fan_out() {
        let registry = PluginRegistry::new();
        let recorder = RecordingPlugin {
            connected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let connected = recorder.connected.clone();
        registry
            .register(Arc::new(HookPanickingPlugin {
                name: "panicker".to_string(),
                hook: Hook::Connected,
            }))
            .await;
        registry.register(Arc::new(recorder)).await;

        let packets = registry.notify_connected("device1").await;

        assert!(
            connected.load(std::sync::atomic::Ordering::SeqCst),
            "the second plugin must still be called"
        );
        assert_eq!(
            packets.len(),
            1,
            "the panicking plugin contributes no packets"
        );
    }

    /// The same for the disconnect hook.
    #[tokio::test]
    async fn test_panicking_on_disconnected_does_not_stop_the_fan_out() {
        let registry = PluginRegistry::new();
        let recorder = RecordingPlugin {
            connected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let disconnected = recorder.disconnected.clone();
        registry
            .register(Arc::new(HookPanickingPlugin {
                name: "panicker".to_string(),
                hook: Hook::Disconnected,
            }))
            .await;
        registry.register(Arc::new(recorder)).await;

        registry.notify_disconnected("device1").await;

        assert!(
            disconnected.load(std::sync::atomic::Ordering::SeqCst),
            "the second plugin must still be called"
        );
    }

    /// And for the packet hook.
    #[tokio::test]
    async fn test_panicking_handle_packet_does_not_stop_the_fan_out() {
        let registry = PluginRegistry::new();
        let recorder = RecordingPlugin {
            connected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let handled = recorder.handled.clone();
        registry
            .register(Arc::new(HookPanickingPlugin {
                name: "panicker".to_string(),
                hook: Hook::HandlePacket,
            }))
            .await;
        registry.register(Arc::new(recorder)).await;

        registry
            .handle_packet("device1", "kdeconnect.hooked", Packet::ping())
            .await
            .expect("the surviving plugin handled the packet");

        assert!(
            handled.load(std::sync::atomic::Ordering::SeqCst),
            "the second plugin must still be called"
        );
    }

    /// Panics in `handle_packet` before it returns a future: what a
    /// hand-written (non-`async fn`) implementation can do.
    struct EagerPanickingPlugin;

    #[async_trait::async_trait]
    impl Plugin for EagerPanickingPlugin {
        fn name(&self) -> &str {
            "eager-panicker"
        }

        fn incoming_capabilities(&self) -> Vec<String> {
            vec!["kdeconnect.hooked".to_string()]
        }

        fn outgoing_capabilities(&self) -> Vec<String> {
            vec![]
        }

        fn handle_packet<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
            _packet: Packet,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<Option<Vec<Packet>>>> + Send + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            panic!("this plugin panics before it returns a future")
        }
    }

    /// A panic raised while the hook builds its future is caught too.
    #[tokio::test]
    async fn test_eager_panic_in_handle_packet_does_not_stop_the_fan_out() {
        let registry = PluginRegistry::new();
        let recorder = RecordingPlugin {
            connected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let handled = recorder.handled.clone();
        registry.register(Arc::new(EagerPanickingPlugin)).await;
        registry.register(Arc::new(recorder)).await;

        registry
            .handle_packet("device1", "kdeconnect.hooked", Packet::ping())
            .await
            .expect("the surviving plugin handled the packet");

        assert!(handled.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn test_register_and_lookup() {
        let registry = PluginRegistry::new();
        let plugin = Arc::new(MockPlugin::new("ping", vec!["kdeconnect.ping"]));
        registry.register(plugin).await;

        assert!(registry
            .get_by_capability("kdeconnect.ping")
            .await
            .is_some());
        assert!(registry
            .get_by_capability("kdeconnect.unknown")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn test_list() {
        let registry = PluginRegistry::new();
        registry
            .register(Arc::new(MockPlugin::new("a", vec![])))
            .await;
        registry
            .register(Arc::new(MockPlugin::new("b", vec![])))
            .await;

        let mut names = registry.list().await;
        names.sort();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[tokio::test]
    async fn test_unregister() {
        let registry = PluginRegistry::new();
        registry
            .register(Arc::new(MockPlugin::new("ping", vec!["kdeconnect.ping"])))
            .await;

        assert!(registry.unregister("ping").await);
        assert!(!registry.unregister("ping").await);
        assert!(registry
            .get_by_capability("kdeconnect.ping")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn test_replaced_plugin_loses_old_capabilities() {
        // Re-registering the same name with different capabilities must not
        // leave the replacement reachable under its predecessor's types.
        let registry = PluginRegistry::new();
        registry
            .register(Arc::new(MockPlugin::new("plug", vec!["kdeconnect.old"])))
            .await;
        registry
            .register(Arc::new(MockPlugin::new("plug", vec!["kdeconnect.new"])))
            .await;

        assert!(registry
            .get_all_by_capability("kdeconnect.old")
            .await
            .is_empty());
        assert_eq!(
            registry.get_all_by_capability("kdeconnect.new").await.len(),
            1
        );
        assert!(registry
            .handle_packet("d", "kdeconnect.old", Packet::ping())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_capability_index_supports_multiple_consumers() {
        // telephony + pausemusic both consume kdeconnect.telephony: the
        // index must keep both, and unregistering one must not strip the
        // other.
        let registry = PluginRegistry::new();
        registry
            .register(Arc::new(MockPlugin::new(
                "telephony",
                vec!["kdeconnect.telephony"],
            )))
            .await;
        registry
            .register(Arc::new(MockPlugin::new(
                "pausemusic",
                vec!["kdeconnect.telephony"],
            )))
            .await;

        let all = registry.get_all_by_capability("kdeconnect.telephony").await;
        assert_eq!(all.len(), 2);

        assert!(registry.unregister("telephony").await);
        let all = registry.get_all_by_capability("kdeconnect.telephony").await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name(), "pausemusic");

        assert!(registry.unregister("pausemusic").await);
        assert!(registry
            .get_all_by_capability("kdeconnect.telephony")
            .await
            .is_empty());
        assert!(registry
            .get_by_capability("kdeconnect.telephony")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn test_handle_packet() {
        let registry = PluginRegistry::new();
        registry
            .register(Arc::new(MockPlugin::new("ping", vec!["kdeconnect.ping"])))
            .await;

        let packet = Packet::ping();
        let result = registry
            .handle_packet("test", "kdeconnect.ping", packet)
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_handle_packet_unknown() {
        let registry = PluginRegistry::new();
        let packet = Packet::ping();
        let result = registry
            .handle_packet("test", "kdeconnect.unknown", packet)
            .await;
        assert!(result.is_err());
    }

    struct NotifyMockPlugin {
        name: String,
        connected_devices: Arc<std::sync::Mutex<Vec<String>>>,
        disconnected_devices: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl NotifyMockPlugin {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_string(),
                connected_devices: Arc::new(std::sync::Mutex::new(Vec::new())),
                disconnected_devices: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait::async_trait]
    impl Plugin for NotifyMockPlugin {
        fn name(&self) -> &str {
            &self.name
        }

        fn incoming_capabilities(&self) -> Vec<String> {
            vec![]
        }

        fn outgoing_capabilities(&self) -> Vec<String> {
            vec![]
        }

        async fn handle_packet(
            &self,
            _device_id: &str,
            _packet: Packet,
        ) -> Result<Option<Vec<Packet>>> {
            Ok(None)
        }

        fn on_connected(&self, device_id: &str) -> Vec<Packet> {
            self.connected_devices
                .lock()
                .expect("Value expected to be present")
                .push(device_id.to_string());
            vec![]
        }

        async fn on_disconnected(&self, device_id: &str) {
            self.disconnected_devices
                .lock()
                .expect("Value expected to be present")
                .push(device_id.to_string());
        }
    }

    #[tokio::test]
    async fn test_notify_connected() {
        let registry = PluginRegistry::new();
        let plugin_a = Arc::new(NotifyMockPlugin::new("a"));
        let plugin_b = Arc::new(NotifyMockPlugin::new("b"));
        registry.register(plugin_a.clone()).await;
        registry.register(plugin_b.clone()).await;

        let packets = registry.notify_connected("dev-1").await;
        assert!(packets.is_empty());

        let a_devices = plugin_a
            .connected_devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let b_devices = plugin_b
            .connected_devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_eq!(a_devices, vec!["dev-1"]);
        assert_eq!(b_devices, vec!["dev-1"]);
    }

    #[tokio::test]
    async fn test_notify_disconnected() {
        let registry = PluginRegistry::new();
        let plugin = Arc::new(NotifyMockPlugin::new("test"));
        registry.register(plugin.clone()).await;

        registry.notify_disconnected("dev-1").await;
        registry.notify_disconnected("dev-2").await;

        let disconnected = plugin
            .disconnected_devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_eq!(disconnected, vec!["dev-1", "dev-2"]);
    }

    /// PR #40 review (coderabbit + cubic-dev): the notify loop held the
    /// `plugins` read guard across every `on_disconnected` await. The sftp
    /// cleanup alone can take up to `mount_timeout` per device, so
    /// `register`/`unregister` blocked for the whole cleanup. The guard
    /// must be released before the awaits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notify_disconnected_does_not_block_registration_on_slow_cleanup() {
        struct SlowCleanupPlugin {
            entered: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
        }

        #[async_trait::async_trait]
        impl Plugin for SlowCleanupPlugin {
            fn name(&self) -> &str {
                "slow-cleanup"
            }

            fn incoming_capabilities(&self) -> Vec<String> {
                vec![]
            }

            fn outgoing_capabilities(&self) -> Vec<String> {
                vec![]
            }

            async fn handle_packet(
                &self,
                _device_id: &str,
                _packet: Packet,
            ) -> Result<Option<Vec<Packet>>> {
                Ok(None)
            }

            async fn on_disconnected(&self, _device_id: &str) {
                // notify_one, not notify_waiters: the counterpart can fire
                // while this task is between this notify and registering
                // the release waiter below; notify_one stores a permit
                // instead of losing the wake (hung the full suite once).
                self.entered.notify_one();
                self.release.notified().await;
            }
        }

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let registry = Arc::new(PluginRegistry::new());
        registry
            .register(Arc::new(SlowCleanupPlugin {
                entered: entered.clone(),
                release: release.clone(),
            }))
            .await;

        // Register the waiter BEFORE spawning so the notify can't be lost.
        let entered_fut = entered.notified();
        tokio::pin!(entered_fut);
        entered_fut.as_mut().enable();

        let r = registry.clone();
        let notify = tokio::spawn(async move { r.notify_disconnected("dev-1").await });
        entered_fut.await; // cleanup is now mid-await inside notify_disconnected

        // Registration must not wait for the cleanup to finish.
        let r = registry.clone();
        let registered = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            r.register(Arc::new(MockPlugin::new("late", vec![]))),
        )
        .await;
        assert!(
            registered.is_ok(),
            "register blocked while notify_disconnected awaited a slow plugin"
        );

        release.notify_one();
        notify.await.expect("notify_disconnected completes");
    }

    /// Audit §C, R1: a stale teardown that arrives while a same-cert
    /// replacement is already live for the device must NOT dispatch to
    /// any plugin — the session continues, plugin state is per-device,
    /// and the SFTP creds / screensaver cookie / etc. all belong to the
    /// replacement. Pre-fix: the registry hands the teardown to every
    /// plugin and sftp wipes the replacement's freshly-stored creds.
    /// Uses the real `ConnectionManager`'s test-only generation shadow
    /// (no TLS handshake required) — the unit semantics of
    /// `get_generation` are in-process.
    /// A teardown that waits on the device's switch lock looks for a live
    /// replacement after the wait: a reconnect that lands meanwhile makes
    /// it stale, and it must not tear down the fresh connection's plugins.
    #[tokio::test]
    async fn test_a_teardown_that_waited_on_the_lock_sees_a_reconnect_made_meanwhile() {
        let temp_dir = tempfile::TempDir::new().expect("tempdir");
        let cert_manager = Arc::new(crate::protocol::CertificateManager::new(
            temp_dir.path().to_path_buf(),
        ));
        cert_manager.init().expect("init");
        let cm = Arc::new(crate::protocol::ConnectionManager::new(cert_manager).expect("cm"));
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        let registry = Arc::new(
            PluginRegistry::new()
                .with_connection_manager(cm.clone())
                .with_plugin_switches(switches.clone()),
        );
        let plugin = Arc::new(HookRecorder::new("recorder", &[]));
        registry.register(plugin.clone()).await;
        registry.connect_plugin("recorder", "dev-1").await;

        let guard = switches.begin_transition("dev-1").await;
        let teardown = tokio::spawn({
            let registry = registry.clone();
            async move { registry.notify_disconnected("dev-1").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cm.mark_generation_for_test("dev-1", 8);
        drop(guard);
        teardown.await.expect("join");

        assert!(
            plugin.disconnected().is_empty(),
            "the reconnect made the teardown stale"
        );
    }

    #[tokio::test]
    async fn test_notify_disconnected_superseded_while_replacement_live() {
        let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
        let cert_manager = Arc::new(crate::protocol::CertificateManager::new(
            temp_dir.path().to_path_buf(),
        ));
        cert_manager.init().expect("Value expected to be present");
        let cm = Arc::new(
            crate::protocol::ConnectionManager::new(cert_manager)
                .expect("Value expected to be present"),
        );

        let registry = PluginRegistry::new().with_connection_manager(cm.clone());
        let plugin = Arc::new(NotifyMockPlugin::new("recorder"));
        registry.register(plugin.clone()).await;

        // A live replacement connection for "dev-1": get_generation
        // must return Some so the guard stands down.
        cm.mark_generation_for_test("dev-1", 7);

        registry.notify_disconnected("dev-1").await;

        let disconnected = plugin
            .disconnected_devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert!(
            disconnected.is_empty(),
            "stale teardown must not reach any plugin while a live generation holds the device; got {disconnected:?}"
        );
    }

    /// Audit §C, R2: companion to R1 — when no live generation
    /// exists, the registry MUST still dispatch teardown so the
    /// genuine-disconnect path keeps working. Pins the no-guard
    /// baseline against an over-broad guard (one that swallowed
    /// genuine teardowns alongside stale ones).
    #[tokio::test]
    async fn test_teardown_proceeds_when_no_live_connection() {
        let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
        let cert_manager = Arc::new(crate::protocol::CertificateManager::new(
            temp_dir.path().to_path_buf(),
        ));
        cert_manager.init().expect("Value expected to be present");
        let cm = Arc::new(
            crate::protocol::ConnectionManager::new(cert_manager)
                .expect("Value expected to be present"),
        );

        let registry = PluginRegistry::new().with_connection_manager(cm.clone());
        let plugin = Arc::new(NotifyMockPlugin::new("recorder"));
        registry.register(plugin.clone()).await;

        // No live generation for "dev-1" — guard must pass.
        registry.notify_disconnected("dev-1").await;

        let disconnected = plugin
            .disconnected_devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_eq!(
            disconnected,
            vec!["dev-1".to_string()],
            "genuine teardown must be dispatched when no live generation exists"
        );
    }

    fn no_lists() -> crate::config::settings::PluginsConfig {
        crate::config::settings::PluginsConfig::default()
    }

    /// A plugin that is off for a device gets none of the hooks for it —
    /// not `on_connected`, not a packet, not `on_disconnected` — and every
    /// one of them for a device where it is on.
    #[tokio::test]
    async fn test_a_plugin_off_for_a_device_gets_no_hook_or_packet_for_it() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        switches.set("d1", "recorder", false).await.expect("set");
        let registry = PluginRegistry::new().with_plugin_switches(switches);
        let plugin = Arc::new(HookRecorder::new("recorder", &["kdeconnect.hooked"]));
        registry.register(plugin.clone()).await;

        assert_eq!(
            registry.notify_connected("d1").await.len(),
            0,
            "a plugin that is off contributes no connect-time packet"
        );
        assert_eq!(
            registry.notify_connected("d2").await.len(),
            2,
            "the recorder answers two packets where the plugin is on"
        );
        registry
            .handle_packet("d1", "kdeconnect.hooked", Packet::ping())
            .await
            .expect("the packet is dropped, not failed");
        registry
            .handle_packet("d2", "kdeconnect.hooked", Packet::ping())
            .await
            .expect("handled for the device where the plugin is on");
        registry.notify_disconnected("d1").await;
        registry.notify_disconnected("d2").await;

        assert_eq!(plugin.connected(), vec!["d2".to_string()]);
        assert_eq!(plugin.handled(), vec!["d2".to_string()]);
        assert_eq!(plugin.disconnected(), vec!["d2".to_string()]);
    }

    /// A plugin switched off after it heard the device connect still hears
    /// it disconnect. The switch can flip while the link is already gone
    /// (the toggle then runs no hook of its own) and before the teardown
    /// reaches the plugin; skipping it by its switch would leave what it
    /// holds in place — for screensaver-inhibit, a laptop that never
    /// locks (#102). A second teardown does not repeat it.
    #[tokio::test]
    async fn test_a_plugin_turned_off_after_it_connected_still_hears_the_disconnect() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        let registry = PluginRegistry::new().with_plugin_switches(switches.clone());
        let plugin = Arc::new(HookRecorder::new("recorder", &[]));
        registry.register(plugin.clone()).await;

        registry.notify_connected("d1").await;
        switches.set("d1", "recorder", false).await.expect("set");
        registry.notify_disconnected("d1").await;
        registry.notify_disconnected("d1").await;

        assert_eq!(plugin.connected(), vec!["d1".to_string()]);
        assert_eq!(
            plugin.disconnected(),
            vec!["d1".to_string()],
            "the plugin that connected tears down once, whatever its switch says now"
        );
    }

    /// Turned off while the device is connected, a plugin tears down then
    /// and not a second time when the device later disconnects; turned on
    /// again, it is part of the next teardown.
    #[tokio::test]
    async fn test_a_plugin_switched_while_connected_tears_down_exactly_once() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        let registry = PluginRegistry::new().with_plugin_switches(switches.clone());
        let plugin = Arc::new(HookRecorder::new("recorder", &[]));
        registry.register(plugin.clone()).await;

        registry.notify_connected("d1").await;
        switches
            .set("d1", "recorder", false)
            .await
            .expect("set off");
        registry.disconnect_plugin("recorder", "d1").await;
        registry.notify_disconnected("d1").await;
        assert_eq!(plugin.disconnected(), vec!["d1".to_string()]);

        registry.notify_connected("d1").await;
        assert_eq!(plugin.connected(), vec!["d1".to_string()], "off: no hook");
        switches.set("d1", "recorder", true).await.expect("set on");
        registry.connect_plugin("recorder", "d1").await;
        switches
            .set("d1", "recorder", false)
            .await
            .expect("set off again");
        registry.notify_disconnected("d1").await;
        assert_eq!(
            plugin.disconnected(),
            vec!["d1".to_string(), "d1".to_string()],
            "connected by the switch, torn down by the device's disconnect"
        );
    }

    /// The device's teardown waits for a switch change in flight for that
    /// device, so a plugin the change turns on is in the record the
    /// teardown follows rather than left running for a device that is
    /// gone. Another device is not held up.
    #[tokio::test]
    async fn test_a_teardown_waits_for_a_switch_change_in_flight() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        let registry = Arc::new(PluginRegistry::new().with_plugin_switches(switches.clone()));
        let plugin = Arc::new(HookRecorder::new("recorder", &[]));
        registry.register(plugin.clone()).await;
        registry.notify_connected("d2").await;

        let guard = switches.begin_transition("d1").await;
        // What the change does while it holds the lock: turn the plugin on.
        registry.connect_plugin("recorder", "d1").await;
        let teardown = tokio::spawn({
            let registry = registry.clone();
            async move { registry.notify_disconnected("d1").await }
        });
        // Bounded only so a lock shared across devices fails here instead
        // of hanging the suite; d2's teardown takes microseconds.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            registry.notify_disconnected("d2"),
        )
        .await
        .expect("d2's teardown is not held up by d1's switch change");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            plugin.disconnected(),
            vec!["d2".to_string()],
            "d1's teardown waits; d2's does not"
        );
        drop(guard);
        teardown.await.expect("join");
        assert_eq!(
            plugin.disconnected(),
            vec!["d2".to_string(), "d1".to_string()],
            "then the plugin the change turned on is torn down"
        );
    }

    /// A plugin turned off after the device's own teardown already ran is
    /// not torn down a second time.
    #[tokio::test]
    async fn test_turning_off_after_the_teardown_does_not_tear_down_again() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        let registry = PluginRegistry::new().with_plugin_switches(switches);
        let plugin = Arc::new(HookRecorder::new("recorder", &[]));
        registry.register(plugin.clone()).await;

        registry.notify_connected("d1").await;
        registry.notify_disconnected("d1").await;
        registry.disconnect_plugin("recorder", "d1").await;

        assert_eq!(plugin.disconnected(), vec!["d1".to_string()]);
    }

    /// Plugins are listed in the order they were registered, so whatever
    /// reads the list (the outgoing-type index that names the plugin in a
    /// 409) gives the same answer on every run. A name registered again
    /// keeps its place; one unregistered leaves the list.
    #[tokio::test]
    async fn test_list_is_in_registration_order() {
        let registry = PluginRegistry::new();
        let names: Vec<String> = (0..16).rev().map(|i| format!("p{i:02}")).collect();
        for name in &names {
            registry
                .register(Arc::new(HookRecorder::new(name, &[])))
                .await;
        }
        assert_eq!(registry.list().await, names);

        registry
            .register(Arc::new(HookRecorder::new("p15", &[])))
            .await;
        assert_eq!(
            registry.list().await,
            names,
            "re-registering keeps the place"
        );

        assert!(registry.unregister("p07").await);
        let expected: Vec<String> = names.iter().filter(|n| *n != "p07").cloned().collect();
        assert_eq!(registry.list().await, expected);
    }

    /// The defaults reach the hooks: one of the three plugins KDE Connect
    /// ships off stays off for every device until the config turns it on.
    #[tokio::test]
    async fn test_a_default_off_plugin_gets_no_hooks_until_the_config_enables_it() {
        let registry = PluginRegistry::new()
            .with_plugin_switches(Arc::new(PluginSwitches::new(&no_lists(), None)));
        let plugin = Arc::new(HookRecorder::new("sendnotifications", &[]));
        registry.register(plugin.clone()).await;

        registry.notify_connected("d1").await;
        assert!(
            plugin.connected().is_empty(),
            "off by default: {:?}",
            plugin.connected()
        );

        let enable = crate::config::settings::PluginsConfig {
            enable: vec!["sendnotifications".to_string()],
            disable: Vec::new(),
        };
        let registry = PluginRegistry::new()
            .with_plugin_switches(Arc::new(PluginSwitches::new(&enable, None)));
        let plugin = Arc::new(HookRecorder::new("sendnotifications", &[]));
        registry.register(plugin.clone()).await;

        registry.notify_connected("d1").await;
        assert_eq!(plugin.connected(), vec!["d1".to_string()]);
    }

    /// A packet type whose only consumer is off for the device is dropped
    /// — `Ok(None)`, the same answer the router gives — not reported as a
    /// type no plugin takes.
    #[tokio::test]
    async fn test_handle_packet_is_ok_none_when_every_consumer_is_off() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        switches.set("d1", "recorder", false).await.expect("set");
        let registry = PluginRegistry::new().with_plugin_switches(switches);
        let plugin = Arc::new(HookRecorder::new("recorder", &["kdeconnect.hooked"]));
        registry.register(plugin.clone()).await;

        let result = registry
            .handle_packet("d1", "kdeconnect.hooked", Packet::ping())
            .await;

        assert!(
            matches!(result, Ok(None)),
            "dropped, not failed: {result:?}"
        );
        assert!(plugin.handled().is_empty());
    }

    /// Two plugins take one packet type and one of them is off: the other
    /// still gets the packet, and the one that is off sees nothing of it.
    #[tokio::test]
    async fn test_handle_packet_skips_the_consumer_that_is_off_and_keeps_the_rest() {
        let switches = Arc::new(PluginSwitches::new(&no_lists(), None));
        switches.set("d1", "pausemusic", false).await.expect("set");
        let registry = PluginRegistry::new().with_plugin_switches(switches);
        let off = Arc::new(HookRecorder::new("pausemusic", &["kdeconnect.telephony"]));
        let on = Arc::new(HookRecorder::new("telephony", &["kdeconnect.telephony"]));
        registry.register(off.clone()).await;
        registry.register(on.clone()).await;

        let result = registry
            .handle_packet("d1", "kdeconnect.telephony", Packet::ping())
            .await;

        assert!(matches!(result, Ok(None)), "{result:?}");
        assert!(off.handled().is_empty());
        assert_eq!(on.handled(), vec!["d1".to_string()]);
    }

    /// Without switches the registry behaves as it always did: a registry
    /// built by hand (every test, every harness) delivers every hook.
    #[tokio::test]
    async fn test_a_registry_without_switches_delivers_every_hook() {
        let registry = PluginRegistry::new();
        let plugin = Arc::new(HookRecorder::new(
            "screensaver-inhibit",
            &["kdeconnect.hooked"],
        ));
        registry.register(plugin.clone()).await;

        registry.notify_connected("d1").await;
        registry
            .handle_packet("d1", "kdeconnect.hooked", Packet::ping())
            .await
            .expect("handled");
        registry.notify_disconnected("d1").await;

        assert_eq!(plugin.connected(), vec!["d1".to_string()]);
        assert_eq!(plugin.handled(), vec!["d1".to_string()]);
        assert_eq!(plugin.disconnected(), vec!["d1".to_string()]);
    }
}
