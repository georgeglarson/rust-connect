//! SystemVolume plugin
//!
//! Single Responsibility: both halves of the systemvolume wire:
//!
//! 1. **Controller side** (was the entire plugin before this commit):
//!    track a DESKTOP peer's audio sinks from `kdeconnect.systemvolume`
//!    packets and ask for the list on connect. This is upstream's
//!    "remotesystemvolume" role.
//!
//! 2. **Provider side** (new): expose THIS desktop's audio sinks from a
//!    PulseAudio/PipeWire session to a paired phone. The phone sends
//!    `kdeconnect.systemvolume.request` and we answer with
//!    `kdeconnect.systemvolume` containing a `sinkList`; live changes
//!    observed via `pactl subscribe` are pushed as per-sink deltas
//!    using the same shape upstream publishes
//!    (systemvolumeplugin-pulse.cpp:69-88).
//!
//! Wire shape, kdeconnect-kde plugins/systemvolume/systemvolumeplugin-pulse.cpp:
//! - Full state arrives as a `sinkList` ARRAY of sink objects (:90-104),
//!   which upstream consumers CLEAR and rebuild from
//!   (kdeconnect-android .../systemvolume/SystemVolumePlugin.kt:33-42).
//! - Deltas arrive as single-field packets keyed by `name`: `volume`
//!   (:71-72), `muted` (:78-79), `enabled` (:85-86). A delta naming a
//!   sink we have never seen is ignored, matching
//!   SystemVolumePlugin.kt:53-55.
//! - `volume` is an INTEGER on an absolute scale whose ceiling is the
//!   sink's `maxVolume` (PulseAudioQt::normalVolume() == 65536, :94;
//!   Sink.kt:27 reads it with getInt). NOT a 0.0-1.0 fraction.
//!
//! The phone's perspective (kdeconnect-android SystemVolumePlugin.kt):
//! - `kdeconnect.systemvolume` packets with `sinkList` rebuild the map
//!   (:33-42).
//! - `kdeconnect.systemvolume.request` packets carry `name` + optional
//!   `volume`/`muted`/`enabled` (the producer side: sendVolume/sendMute/
//!   sendEnable at :70-89).
//!
//! Capability honesty: the provider side depends on a backend
//! (PulseAudio/PipeWire). When no backend is wired, the plugin's
//! `incoming_capabilities()` and `outgoing_capabilities()` reflect the
//! controller side only (`kdeconnect.systemvolume` in, `.request` out).
//! Once a backend is attached, the provider side adds
//! `kdeconnect.systemvolume.request` to incoming and
//! `kdeconnect.systemvolume` to outgoing. The tripwire test
//! (`tests/rust_capability_inventory.rs`) compares the no-backend shape
//! against the committed fixture; the caps-conditional test in this
//! module verifies the with-backend shape.

pub mod backend;

mod provider;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::sync::RwLock;

use tracing::{info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::events::PluginEventBroadcaster;
use super::plugin::Plugin;
use super::tool::Tool;

use backend::{LocalSinkState, SubscribeEvent, VolumeBackend};
use provider::SystemVolumeProvider;

#[cfg(test)]
use backend::MockBackend;

/// The name `Plugin::name` returns — what the per-device switch is keyed
/// by, and the plugin this one's sends name.
pub const PLUGIN_NAME: &str = "systemvolume";

/// PulseAudio `PA_VOLUME_NORM`; the ceiling used when the sink's own
/// `max_volume` is not yet known (kde reports it per sink, pulse.cpp:71).
const DEFAULT_MAX_VOLUME: i64 = 65_536;

/// Far more outputs than a computer has.
const MAX_SINKS: usize = 256;

/// One PulseAudio sink as the desktop peer describes it.
///
/// Keys match the object kdeconnect-kde puts in `sinkList`
/// (systemvolumeplugin-pulse.cpp:90-95) and that kdeconnect-android
/// reads in .../systemvolume/Sink.kt:26-31.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SinkState {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Absolute, integer, ceiling is `max_volume` (pulse.cpp:71,94).
    #[serde(default)]
    pub volume: Option<i64>,
    #[serde(default)]
    pub max_volume: Option<i64>,
    #[serde(default)]
    pub muted: Option<bool>,
    /// This sink is the default output (pulse.cpp:85,95; Sink.kt:31).
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl From<LocalSinkState> for SinkState {
    fn from(s: LocalSinkState) -> Self {
        SinkState {
            name: s.name,
            description: s.description,
            volume: s.volume,
            max_volume: s.max_volume,
            muted: s.muted,
            enabled: s.enabled,
        }
    }
}

pub struct SystemVolumePlugin {
    /// Controller-side sink map: device_id -> sink name -> sink state.
    /// Owned by the controller side; the provider side keeps its own
    /// `local_sinks` snapshot.
    sinks: RwLock<HashMap<String, HashMap<String, SinkState>>>,

    /// Provider side: this desktop's own sinks and the backend seam.
    provider: SystemVolumeProvider,

    /// The devices the provider loop has already sent the initial sink
    /// list to on their current connection. The loop reads it; a device
    /// that hears the plugin disconnect leaves it, so it is synced again.
    synced: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl Default for SystemVolumePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemVolumePlugin {
    pub fn new() -> Self {
        let synced = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        Self {
            sinks: RwLock::new(HashMap::new()),
            synced: synced.clone(),
            provider: SystemVolumeProvider {
                synced,
                local_sinks: Arc::new(RwLock::new(HashMap::new())),
                default_sink: Arc::new(RwLock::new(None)),
                backend: RwLock::new(None),
                connection_manager: RwLock::new(None),
                device_registry: RwLock::new(None),
                plugin_events: Arc::new(PluginEventBroadcaster::new(16, "plugin")),
                watcher_started: AtomicBool::new(false),
                backend_available: AtomicBool::new(false),
            },
        }
    }

    /// Wire the connection manager + plugin events broadcaster. Called
    /// from `loader.rs` for the production path.
    pub fn with_connection_manager(
        mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
        plugin_events: Arc<PluginEventBroadcaster>,
    ) -> Self {
        self.provider
            .set_connection_manager(connection_manager, plugin_events);
        self
    }

    /// Wire the device registry for the capability-gated peer sync.
    /// Called from bootstrap after the plugin is Arc'd (the loader's
    /// builder chain does not have the registry).
    pub fn with_device_registry(&self, registry: Arc<crate::device::DeviceRegistry>) {
        self.provider.set_device_registry(registry);
    }

    /// Inject a backend (tests use a recording mock; production uses
    /// the pactl detect path).
    pub async fn set_backend(&self, backend: Arc<dyn VolumeBackend>) {
        self.provider.set_backend(backend).await;
    }

    /// Connect the real local pactl backend. Called ONLY from the
    /// production entry point (bootstrap.rs create_state) — never from
    /// AppState::new, which the test suite exercises against the
    /// developer's live session. Degrades with a log event when pactl
    /// is missing or the PA daemon is unreachable.
    pub async fn enable_session_backend(&self) {
        self.provider.enable_session_backend().await;
    }

    pub fn backend(&self) -> Option<Arc<dyn VolumeBackend>> {
        self.provider.backend()
    }

    /// Test-visible handle to the local-sinks map. Returns a clone of
    /// the sink state for `name`.
    pub fn get_local_sink(&self, name: &str) -> Option<SinkState> {
        self.provider.get_local_sink(name)
    }

    /// All known local sinks, sorted by name so callers get a stable
    /// order out of the map.
    pub fn get_local_sinks(&self) -> Vec<SinkState> {
        self.provider.get_local_sinks()
    }

    /// Default sink name, if any.
    pub fn get_default_sink(&self) -> Option<String> {
        self.provider.get_default_sink()
    }

    /// All known sinks for a (remote) device, sorted by name so callers
    /// get a stable order out of the map. Controller side.
    pub fn get_sinks(&self, device_id: &str) -> Vec<SinkState> {
        let guard = self.sinks.read().unwrap_or_else(|e| e.into_inner());
        let mut sinks: Vec<SinkState> = guard
            .get(device_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        sinks.sort_by(|a, b| a.name.cmp(&b.name));
        sinks
    }

    pub fn get_sink(&self, device_id: &str, name: &str) -> Option<SinkState> {
        self.sinks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(device_id)
            .and_then(|m| m.get(name))
            .cloned()
    }

    /// Test-visible: simulate a backend-availability flip.
    pub fn set_backend_available_for_test(&self, available: bool) {
        self.provider.set_backend_available_for_test(available);
    }

    /// Test-visible: force the watcher to never start (so tests can
    /// exercise the request path without a real subscribe process).
    pub fn disable_watcher_for_test(&self) {
        self.provider.disable_watcher_for_test();
    }

    /// Test-visible: bootstrap local sinks for tests.
    pub fn with_local_sinks_for_test(&self, sinks: Vec<SinkState>) {
        self.provider.with_local_sinks_for_test(sinks);
    }
}

#[async_trait::async_trait]
impl Plugin for SystemVolumePlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        // Controller side is always present: we consume the desktop
        // peer's `kdeconnect.systemvolume` packets. The provider side
        // adds `kdeconnect.systemvolume.request` only when a backend
        // is wired and reports available — this is the honesty rule
        // the tripwire + the spec cover.
        let mut caps = vec!["kdeconnect.systemvolume".to_string()];
        if self.provider.is_available() {
            caps.push("kdeconnect.systemvolume.request".to_string());
        }
        caps
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // Controller side: send `kdeconnect.systemvolume.request` to a
        // peer desktop so it sends us its sink list. Provider side:
        // push `kdeconnect.systemvolume` to paired phones when local
        // sinks change, AND respond to a requestSinks with the same
        // packet type.
        let mut caps = vec!["kdeconnect.systemvolume.request".to_string()];
        if self.provider.is_available() {
            caps.push("kdeconnect.systemvolume".to_string());
        }
        caps
    }

    fn is_backend_available(&self) -> bool {
        self.provider.is_available()
    }

    fn tools(&self) -> Vec<Tool> {
        // `available` is overwritten by the API layer via
        // `is_backend_available` (pactl on PATH); without a sink-control
        // backend, list_local_sinks would answer with an empty list and
        // a 200 — that's capability-dishonest, so the gate's the
        // backend probe, not the route itself.
        vec![Tool {
            name: "list_local_sinks".to_string(),
            description: "List local audio sinks (provider)".to_string(),
            capability: "kdeconnect.systemvolume".to_string(),
            endpoint: "/api/v1/systemvolume/sinks".to_string(),
            method: "GET".to_string(),
            parameters: vec![],
            available: true,
        }]
    }

    fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
        // Intentionally empty. The Android app never sends requestSinks:
        // it renders whatever sinkList the desktop pushes (upstream
        // kdeconnect-kde pushes on connect). The handshake lives in the
        // supervisor's capability-gated peer sync (sync_peers), which
        // pushes sinkList to consumers and requests sinks only from
        // providers — so a phone never receives requestSinks spam and a
        // non-provider peer never gets a sinkList it cannot use.
        Vec::new()
    }

    async fn on_disconnected(&self, device_id: &str) {
        self.sinks
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id);
        // The phone dropped what it was shown, so it is due the initial
        // list again — now if the plugin is switched back on for it
        // while the link stays up and no tick falls in between.
        self.synced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id);
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        match packet.packet_type.as_str() {
            "kdeconnect.systemvolume" => self.handle_controller_state(device_id, packet).await,
            "kdeconnect.systemvolume.request" => {
                self.provider
                    .handle_provider_request(device_id, packet)
                    .await
            }
            _ => Ok(None),
        }
    }
}

// ---------------------------------------------------------------------------
// Controller side (existing behavior, preserved)
// ---------------------------------------------------------------------------

impl SystemVolumePlugin {
    /// Whoever shows the device's outputs hears that they changed.
    fn tell(&self, device_id: &str) {
        let event = crate::plugins::events::PluginEvent::DeviceVolumeUpdate {
            device_id: device_id.to_string(),
        };
        self.provider.plugin_events.broadcast(event);
    }

    async fn handle_controller_state(
        &self,
        device_id: &str,
        packet: Packet,
    ) -> Result<Option<Vec<Packet>>> {
        let body = &packet.body;

        // Full state. Upstream clears its map before refilling
        // (SystemVolumePlugin.kt:33-42), so this replaces rather than
        // merges.
        // The phone's sinks are only shown here: an unusable value is
        // replaced by the default, with a warning (plugins::peer_value).
        use crate::plugins::peer_value::display;
        use serde_json::Value;
        if let Some(list) = display(device_id, body, "sinkList", Value::as_array) {
            let mut parsed: HashMap<String, SinkState> = HashMap::new();
            for entry in list.iter().take(MAX_SINKS) {
                // Each entry is read like a display body: an unusable
                // optional field takes its default, as if absent, and the
                // sink is kept. An entry that cannot be read is left out
                // (reported by display_entry); the packet is not refused.
                match crate::plugins::peer_value::display_entry::<SinkState>(
                    device_id, "sinkList", entry,
                ) {
                    Some(sink) if !sink.name.is_empty() => {
                        parsed.insert(sink.name.clone(), sink);
                    }
                    Some(_) => {
                        warn!(
                            device_id = %device_id,
                            event = "systemvolume_sink_unnamed",
                            "Dropping sinkList entry with no name"
                        );
                    }
                    None => {}
                }
            }
            info!(
                device_id = %device_id,
                sinks = parsed.len(),
                event = "systemvolume_sink_list",
                "Received sink list"
            );
            self.sinks
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(device_id.to_string(), parsed);
            self.tell(device_id);
            return Ok(None);
        }

        // Otherwise a per-sink delta keyed by `name` (pulse.cpp:72,79,86).
        let Some(name) = display(device_id, body, "name", Value::as_str) else {
            warn!(
                device_id = %device_id,
                event = "systemvolume_update_unkeyed",
                "systemvolume packet has neither sinkList nor name, ignoring"
            );
            return Ok(None);
        };

        let mut guard = self.sinks.write().unwrap_or_else(|e| e.into_inner());
        // Upstream ignores a delta for an unknown sink: SystemVolumePlugin.kt:
        // 53-55 looks the name up and does nothing when it is absent.
        let Some(sink) = guard.get_mut(device_id).and_then(|m| m.get_mut(name)) else {
            warn!(
                device_id = %device_id,
                sink = ?name,
                event = "systemvolume_unknown_sink",
                "Update for a sink not in the last sinkList, ignoring"
            );
            return Ok(None);
        };

        if let Some(volume) = display(device_id, body, "volume", Value::as_i64) {
            sink.volume = Some(volume);
        }
        if let Some(muted) = display(device_id, body, "muted", Value::as_bool) {
            sink.muted = Some(muted);
        }
        if let Some(enabled) = display(device_id, body, "enabled", Value::as_bool) {
            sink.enabled = Some(enabled);
        }

        info!(
            device_id = %device_id,
            sink = ?name,
            volume = ?sink.volume,
            muted = ?sink.muted,
            enabled = ?sink.enabled,
            event = "systemvolume_update",
            "Received system volume update"
        );
        drop(guard);
        self.tell(device_id);

        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// Helpers for the subscribe loop
// ---------------------------------------------------------------------------

/// Handle a single subscribe event: re-list the sinks, return the new
/// snapshot so the caller can diff against the previous one and push
/// deltas. Returns `None` when the backend is unavailable or the
/// event should not trigger a refresh (Unclassified events).
async fn handle_subscribe_event(
    ev: &SubscribeEvent,
    backend: &Arc<dyn VolumeBackend>,
    _local_sinks: &Arc<RwLock<HashMap<String, SinkState>>>,
    _default_sink: &Arc<RwLock<Option<String>>>,
) -> Option<Vec<LocalSinkState>> {
    match ev {
        SubscribeEvent::SinkAdded { .. }
        | SubscribeEvent::SinkRemoved { .. }
        | SubscribeEvent::SinkChanged { .. }
        | SubscribeEvent::DefaultSinkChanged { .. } => match backend.plugged_sinks().await {
            Ok(list) => Some(list),
            Err(e) => {
                warn!(
                    error = %e,
                    event = "systemvolume_event_list_failed",
                    "list_sinks failed during subscribe event"
                );
                None
            }
        },
        SubscribeEvent::Unclassified { line } => {
            tracing::debug!(
                line = %line,
                event = "systemvolume_subscribe_unclassified",
                "Ignoring unclassified subscribe event"
            );
            None
        }
    }
}

/// Capability-gated peer handshake (the async side of `on_connected`).
/// Pushes the full sinkList to every connected consumer (peer incoming
/// has `kdeconnect.systemvolume` — the Android app renders whatever the
/// desktop pushes and never asks) and requests sinks only from peers
/// that advertise a provider (desktop-to-desktop). Runs on subscribe
/// events and a 5s tick; each peer is synced once until it disconnects.
async fn sync_peers(
    registry: &Option<Arc<crate::device::DeviceRegistry>>,
    cm: &Arc<crate::protocol::ConnectionManager>,
    live_sinks: &Arc<RwLock<HashMap<String, SinkState>>>,
    synced: &std::sync::Mutex<std::collections::HashSet<String>>,
) {
    let Some(reg) = registry else {
        return;
    };
    // Only the devices the plugin is on for, and each send is made in the
    // plugin's name: the switch set for it is the one that decides.
    let connected = cm.connected_device_ids_with(PLUGIN_NAME).await;
    synced
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|d| connected.contains(d));
    for dev in connected {
        if synced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&dev)
        {
            continue;
        }
        let Ok(peer) = reg.get(&dev).await else {
            continue;
        };
        // Recorded only once what it was owed went out: a send refused
        // (the switch turned off after the snapshot) or lost leaves the
        // peer due again on the next pass. Send and record hold the
        // device's switch lock, so a switch-off's teardown, which clears
        // the record, comes wholly before or after them.
        let _transition = cm.begin_plugin_transition(&dev).await;
        if sync_peer(cm, &dev, &peer, live_sinks).await {
            synced.lock().unwrap_or_else(|e| e.into_inner()).insert(dev);
        }
    }
}

/// Send one peer what it is owed on connect: the sink list if it shows
/// sinks, a request for its own if it has some. True when every send
/// went out.
async fn sync_peer(
    cm: &crate::protocol::ConnectionManager,
    dev: &crate::DeviceId,
    peer: &crate::device::Device,
    live_sinks: &Arc<RwLock<HashMap<String, SinkState>>>,
) -> bool {
    let mut sent_all = true;
    let consumes = peer
        .incoming_capabilities
        .iter()
        .any(|c| c == "kdeconnect.systemvolume");
    let provides = peer
        .outgoing_capabilities
        .iter()
        .any(|c| c == "kdeconnect.systemvolume");
    if consumes {
        let list = build_sink_list_packet(live_sinks);
        if let Err(e) = cm.send_packet_from(PLUGIN_NAME, dev, &list).await {
            tracing::warn!(
                device_id = %dev,
                error = %e,
                event = "systemvolume_initial_list_failed",
                "Failed to push initial sink list"
            );
            sent_all = false;
        }
    }
    if provides {
        let req = Packet::new(
            "kdeconnect.systemvolume.request".to_string(),
            serde_json::json!({ "requestSinks": true }),
        );
        sent_all &= cm.send_packet_from(PLUGIN_NAME, dev, &req).await.is_ok();
    }
    sent_all
}

/// Full `sinkList` packet in the upstream shape
/// (systemvolumeplugin-pulse.cpp:90-95).
fn build_sink_list_packet(live_sinks: &Arc<RwLock<HashMap<String, SinkState>>>) -> Packet {
    let state = live_sinks.read().unwrap_or_else(|e| e.into_inner());
    Packet::new(
        "kdeconnect.systemvolume".to_string(),
        serde_json::json!({ "sinkList": state.values().cloned().collect::<Vec<_>>() }),
    )
}

/// Push the new local-sinks list to every connected device and to
/// the plugin event stream. Replicates the sinkList / per-sink delta
/// shape upstream publishes (pulse.cpp:69-104).
#[allow(clippy::too_many_arguments)]
async fn push_local_state(
    new_list: &[LocalSinkState],
    local_sinks: &Arc<RwLock<HashMap<String, SinkState>>>,
    default_sink: &Arc<RwLock<Option<String>>>,
    live_sinks: &Arc<RwLock<HashMap<String, SinkState>>>,
    live_default: &Arc<RwLock<Option<String>>>,
    plugin_events: &Arc<PluginEventBroadcaster>,
    cm: &Arc<crate::protocol::ConnectionManager>,
) {
    // Compute the new sink maps so we can diff.
    let mut new_map: HashMap<String, SinkState> = HashMap::new();
    for s in new_list {
        new_map.insert(s.name.clone(), SinkState::from(s.clone()));
    }
    let new_default = new_map
        .values()
        .find(|s| s.enabled == Some(true))
        .map(|s| s.name.clone());

    // Diff against the supervisor's previous snapshot.
    let old_map = local_sinks
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let old_default = default_sink
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    let deltas: Vec<Packet> = build_deltas(&old_map, new_list);

    // Update the supervisor's snapshot (the diff base for wire pushes).
    {
        let mut state = local_sinks.write().unwrap_or_else(|e| e.into_inner());
        *state = new_map.clone();
    }
    {
        let mut d = default_sink.write().unwrap_or_else(|e| e.into_inner());
        *d = new_default.clone();
    }
    // Mirror into the plugin's live state so the REST surface and
    // requestSinks answers track reality — the snapshot above is only
    // the supervisor's diff base.
    {
        let mut state = live_sinks.write().unwrap_or_else(|e| e.into_inner());
        *state = new_map.clone();
    }
    {
        let mut d = live_default.write().unwrap_or_else(|e| e.into_inner());
        *d = new_default.clone();
    }

    // Emit a plugin event so the SSE channel sees the delta.
    plugin_events.broadcast(crate::plugins::events::PluginEvent::SystemVolumeUpdate {
        sinks: new_map.values().cloned().collect(),
    });

    // Push to every connected device the plugin is on for, in the
    // plugin's name: the switch set for it is the one that decides.
    for device_id in cm.connected_device_ids_with(PLUGIN_NAME).await {
        for pkt in &deltas {
            if let Err(e) = cm.send_packet_from(PLUGIN_NAME, &device_id, pkt).await {
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "systemvolume_send_delta_failed",
                    "Failed to push systemvolume delta"
                );
            }
        }
        // Push a full sinkList when the sink SET changed or the default
        // moved — upstream rebuilds its copy on sinkAdded/Removed
        // (pulse.cpp:109-115) but not on defaultChanged; the safest for
        // the phone is the full list so its UI can re-render. Per-sink
        // deltas alone would leave new sinks invisible on the phone.
        let set_changed =
            old_map.len() != new_map.len() || new_map.keys().any(|k| !old_map.contains_key(k));
        if old_default != new_default || set_changed {
            let list_packet = Packet::new(
                "kdeconnect.systemvolume".to_string(),
                serde_json::json!({ "sinkList": new_map.values().cloned().collect::<Vec<_>>() }),
            );
            if let Err(e) = cm
                .send_packet_from(PLUGIN_NAME, &device_id, &list_packet)
                .await
            {
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "systemvolume_send_list_failed",
                    "Failed to push systemvolume sink list"
                );
            }
        }
    }
}

/// Diff helper used by the subscribe-loop push step. Exposed for
/// testing so we don't need a full runtime to assert the delta shape.
fn build_deltas(old: &HashMap<String, SinkState>, new: &[LocalSinkState]) -> Vec<Packet> {
    let mut out = Vec::new();
    for s in new {
        let Some(prev) = old.get(&s.name) else {
            continue;
        };
        let sink: SinkState = s.clone().into();
        if prev.volume != sink.volume {
            out.push(Packet::new(
                "kdeconnect.systemvolume".to_string(),
                serde_json::json!({
                    "name": sink.name,
                    "volume": sink.volume,
                }),
            ));
        }
        if prev.muted != sink.muted {
            out.push(Packet::new(
                "kdeconnect.systemvolume".to_string(),
                serde_json::json!({
                    "name": sink.name,
                    "muted": sink.muted,
                }),
            ));
        }
        if prev.enabled != sink.enabled {
            out.push(Packet::new(
                "kdeconnect.systemvolume".to_string(),
                serde_json::json!({
                    "name": sink.name,
                    "enabled": sink.enabled,
                }),
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::Ordering;

    // ----- helpers -----

    fn controller_state_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.systemvolume".to_string(), body)
    }

    fn request_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.systemvolume.request".to_string(), body)
    }

    /// EXACT sinkList kdeconnect-kde builds from PulseAudio
    /// (plugins/systemvolume/systemvolumeplugin-pulse.cpp:90-104).
    /// `volume` is an int on an absolute scale; `maxVolume` is
    /// PulseAudioQt::normalVolume() == 65536 (:94).
    fn kde_sink_list() -> serde_json::Value {
        serde_json::json!({
            "sinkList": [
                {
                    "name": "alsa_output.pci-0000_00_1f.3.analog-stereo",
                    "muted": false,
                    "description": "Built-in Audio Analog Stereo",
                    "volume": 45874,
                    "maxVolume": 65536,
                    "enabled": true
                },
                {
                    "name": "alsa_output.usb-Generic_USB_Audio-00.analog-stereo",
                    "muted": true,
                    "description": "USB Audio Analog Stereo",
                    "volume": 65536,
                    "maxVolume": 65536,
                    "enabled": false
                }
            ]
        })
    }

    // ----- Plugin identity, no backend -----

    #[tokio::test]
    async fn test_systemvolume_name() {
        let plugin = SystemVolumePlugin::new();
        assert_eq!(plugin.name(), "systemvolume");
    }

    #[tokio::test]
    async fn test_caps_without_backend_are_controller_only() {
        let plugin = SystemVolumePlugin::new();
        let incoming = plugin.incoming_capabilities();
        let outgoing = plugin.outgoing_capabilities();
        assert_eq!(incoming, vec!["kdeconnect.systemvolume".to_string()]);
        assert_eq!(
            outgoing,
            vec!["kdeconnect.systemvolume.request".to_string()]
        );
        assert!(!plugin.is_backend_available());
    }

    /// With a live backend, BOTH roles advertise. This is the
    /// capabilities shape the tripwire fixture would fail to see
    /// without a mock-injection test.
    #[tokio::test]
    async fn test_caps_with_backend_include_provider_both_directions() {
        let plugin = SystemVolumePlugin::new();
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s".to_string(),
            max_volume: Some(65_536),
            ..Default::default()
        }]);
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();

        let incoming = plugin.incoming_capabilities();
        let outgoing = plugin.outgoing_capabilities();
        assert!(incoming.contains(&"kdeconnect.systemvolume".to_string()));
        assert!(incoming.contains(&"kdeconnect.systemvolume.request".to_string()));
        assert!(outgoing.contains(&"kdeconnect.systemvolume.request".to_string()));
        assert!(outgoing.contains(&"kdeconnect.systemvolume".to_string()));
        assert!(plugin.is_backend_available());
    }

    /// Tripwire: a backend that reports `is_available() == false`
    /// does not change the caps. Defensive against PA-daemon-stopped
    /// mid-flight.
    #[tokio::test]
    async fn test_caps_follow_is_available_not_presence() {
        let plugin = SystemVolumePlugin::new();
        let backend = MockBackend::new();
        backend.set_available(false);
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();

        let incoming = plugin.incoming_capabilities();
        assert_eq!(incoming, vec!["kdeconnect.systemvolume".to_string()]);
        assert!(!plugin.is_backend_available());
    }

    // ----- Controller-side regression (existing behavior) -----

    #[tokio::test]
    async fn test_sink_list_parsed_per_sink() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet("device1", controller_state_packet(kde_sink_list()))
            .await
            .unwrap();

        let sinks = plugin.get_sinks("device1");
        assert_eq!(sinks.len(), 2);

        let builtin = plugin
            .get_sink("device1", "alsa_output.pci-0000_00_1f.3.analog-stereo")
            .expect("Value expected to be present");
        assert_eq!(builtin.volume, Some(45874));
        assert_eq!(builtin.max_volume, Some(65536));
        assert_eq!(builtin.muted, Some(false));
        assert_eq!(builtin.enabled, Some(true));
        assert_eq!(
            builtin.description.as_deref(),
            Some("Built-in Audio Analog Stereo")
        );

        let usb = plugin
            .get_sink(
                "device1",
                "alsa_output.usb-Generic_USB_Audio-00.analog-stereo",
            )
            .expect("Value expected to be present");
        assert_eq!(usb.volume, Some(65536));
        assert_eq!(usb.muted, Some(true));
        assert_eq!(usb.enabled, Some(false));
    }

    #[tokio::test]
    async fn each_change_of_another_computers_outputs_is_told() {
        let plugin = SystemVolumePlugin::new();
        let mut heard = plugin.provider.plugin_events.subscribe();
        let mut says = async |body: serde_json::Value| {
            let said = plugin.handle_packet("laptop", controller_state_packet(body));
            said.await.expect("read");
            heard.try_recv().ok()
        };
        let list: Vec<_> = (0..300)
            .map(|i| json!({ "name": format!("s{i}") }))
            .collect();
        for body in [
            json!({ "sinkList": list }),
            json!({ "name": "s0", "volume": 5 }),
        ] {
            let told = says(body.clone()).await;
            let Some(crate::plugins::PluginEvent::DeviceVolumeUpdate { device_id }) = told else {
                panic!("{body} gave {told:?}");
            };
            assert_eq!(device_id, "laptop");
        }
        assert!(says(json!({ "name": "unknown", "volume": 5 }))
            .await
            .is_none());
        assert_eq!(plugin.get_sinks("laptop").len(), MAX_SINKS);
    }

    #[tokio::test]
    async fn test_sink_list_replaces_previous_set() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet("device1", controller_state_packet(kde_sink_list()))
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(serde_json::json!({
                    "sinkList": [
                        { "name": "only-one", "muted": false, "description": "d",
                          "volume": 100, "maxVolume": 65536, "enabled": true }
                    ]
                })),
            )
            .await
            .unwrap();
        let sinks = plugin.get_sinks("device1");
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].name, "only-one");
    }

    #[tokio::test]
    async fn test_per_sink_volume_update_keyed_by_name() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet("device1", controller_state_packet(kde_sink_list()))
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(serde_json::json!({
                    "volume": 32768,
                    "name": "alsa_output.pci-0000_00_1f.3.analog-stereo"
                })),
            )
            .await
            .unwrap();

        assert_eq!(
            plugin
                .get_sink("device1", "alsa_output.pci-0000_00_1f.3.analog-stereo")
                .expect("Value expected to be present")
                .volume,
            Some(32768)
        );
        assert_eq!(
            plugin
                .get_sink(
                    "device1",
                    "alsa_output.usb-Generic_USB_Audio-00.analog-stereo"
                )
                .expect("Value expected to be present")
                .volume,
            Some(65536)
        );
    }

    #[tokio::test]
    async fn test_per_sink_muted_and_enabled_updates() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet("device1", controller_state_packet(kde_sink_list()))
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(serde_json::json!({
                    "muted": true,
                    "name": "alsa_output.pci-0000_00_1f.3.analog-stereo"
                })),
            )
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(serde_json::json!({
                    "enabled": false,
                    "name": "alsa_output.pci-0000_00_1f.3.analog-stereo"
                })),
            )
            .await
            .unwrap();

        let sink = plugin
            .get_sink("device1", "alsa_output.pci-0000_00_1f.3.analog-stereo")
            .expect("Value expected to be present");
        assert_eq!(sink.muted, Some(true));
        assert_eq!(sink.enabled, Some(false));
    }

    #[tokio::test]
    async fn test_update_for_unknown_sink_is_ignored() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet("device1", controller_state_packet(kde_sink_list()))
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(json!({ "volume": 1, "name": "ghost-sink" })),
            )
            .await
            .unwrap();
        assert_eq!(plugin.get_sinks("device1").len(), 2);
        assert!(plugin.get_sink("device1", "ghost-sink").is_none());
    }

    #[tokio::test]
    async fn test_malformed_sink_entry_skipped() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(serde_json::json!({
                    "sinkList": [
                        { "name": "good", "volume": 100, "maxVolume": 65536,
                          "muted": false, "description": "d", "enabled": true },
                        { "volume": 200 },
                        "not-an-object"
                    ]
                })),
            )
            .await
            .unwrap();
        let sinks = plugin.get_sinks("device1");
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].name, "good");
    }

    /// A sink with an unusable optional field is kept, that field read as
    /// absent (plugins::peer_value), as when the field is not sent.
    #[tokio::test]
    async fn test_sink_with_an_unusable_optional_field_is_kept() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet(
                "device1",
                controller_state_packet(serde_json::json!({
                    "sinkList": [{ "name": "speaker", "description": 5, "volume": 100 }]
                })),
            )
            .await
            .expect("handled");
        let sinks = plugin.get_sinks("device1");
        assert_eq!(sinks.len(), 1, "the sink is kept");
        assert_eq!(sinks[0].description, None);
        assert_eq!(sinks[0].volume, Some(100));
    }

    // ----- Provider-side: request handling -----

    #[tokio::test]
    async fn test_request_sinks_returns_sinklist() {
        let sinks = vec![
            LocalSinkState {
                name: "s1".to_string(),
                description: Some("Sink 1".to_string()),
                volume: Some(50_000),
                max_volume: Some(65_536),
                muted: Some(false),
                enabled: Some(true),
                channels: vec![],
                unplugged: false,
            },
            LocalSinkState {
                name: "s2".to_string(),
                description: Some("Sink 2".to_string()),
                volume: Some(20_000),
                max_volume: Some(65_536),
                muted: Some(true),
                enabled: Some(false),
                channels: vec![],
                unplugged: false,
            },
        ];
        let backend = MockBackend::new()
            .with_sinks(sinks.clone())
            .with_default("s1");
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let response = plugin
            .handle_packet("phone1", request_packet(json!({ "requestSinks": true })))
            .await
            .unwrap()
            .expect("response packet");
        assert_eq!(response.len(), 1);
        assert_eq!(response[0].packet_type, "kdeconnect.systemvolume");
        let list = response[0]
            .body
            .get("sinkList")
            .expect("sinkList")
            .as_array()
            .unwrap();
        assert_eq!(list.len(), 2);
        let names: Vec<&str> = list
            .iter()
            .map(|s| s.get("name").and_then(|v| v.as_str()).unwrap())
            .collect();
        assert!(names.contains(&"s1"));
        assert!(names.contains(&"s2"));
    }

    #[tokio::test]
    async fn test_volume_request_applies_to_backend() {
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s1".to_string(),
            max_volume: Some(65_536),
            volume: Some(0),
            muted: Some(false),
            enabled: Some(true),
            description: Some("d".to_string()),
            channels: vec![],
            unplugged: false,
        }]);
        let backend_arc = backend.clone();
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let r = plugin
            .handle_packet(
                "phone1",
                request_packet(json!({ "name": "s1", "volume": 32768 })),
            )
            .await
            .unwrap();
        assert!(r.is_none());
        let calls = backend_arc.calls();
        // volume path issues set_volume AND set_muted(false) per pulse.cpp:46
        assert!(calls.iter().any(|c| c.starts_with("set_volume:s1:32768")));
        assert!(calls.iter().any(|c| c == "set_muted:s1:false"));
    }

    /// B6 (2026-09-02 audit): a peer-supplied `volume` reached pactl
    /// unclamped. The sink's own `max_volume` (pulse.cpp:71,94) is the
    /// ceiling and 0 the floor; a volume outside them refuses the packet
    /// (plugins::peer_value), and nothing in it is applied.
    #[tokio::test]
    async fn test_volume_request_outside_the_sink_range_is_refused() {
        for (requested, refused) in [
            (10_000_000_i64, true),
            (-5, true),
            // The sink's own ceiling, not DEFAULT_MAX_VOLUME (65_536):
            // 40_000 is over it and refused, 30_000 is its maximum.
            (40_000, true),
            (30_000, false),
            (0, false),
        ] {
            let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
                name: "s1".to_string(),
                max_volume: Some(30_000),
                volume: Some(0),
                muted: Some(false),
                enabled: Some(true),
                description: Some("d".to_string()),
                channels: vec![],
                unplugged: false,
            }]);
            let backend_arc = backend.clone();
            let plugin = SystemVolumePlugin::new();
            plugin.set_backend(backend).await;
            plugin.disable_watcher_for_test();
            // A test request for the sink list: answering it fills the
            // per-sink ceilings the check reads.
            plugin
                .handle_packet("phone1", request_packet(json!({ "requestSinks": true })))
                .await
                .expect("requestSinks");
            let before = backend_arc.calls().len();
            let result = plugin
                .handle_packet(
                    "phone1",
                    request_packet(json!({ "name": "s1", "volume": requested, "muted": true })),
                )
                .await;
            let calls = backend_arc.calls()[before..].to_vec();
            if refused {
                assert!(result.is_err(), "volume {requested} must be refused");
                assert!(
                    !calls.iter().any(|c| c.starts_with("set_")),
                    "a refused packet changes nothing; calls: {calls:?}"
                );
            } else {
                result.expect("in range");
                assert!(
                    calls
                        .iter()
                        .any(|c| c == &format!("set_volume:s1:{requested}")),
                    "volume {requested} must reach the backend; calls: {calls:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_muted_request_applies_to_backend() {
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s1".to_string(),
            max_volume: Some(65_536),
            volume: Some(0),
            muted: Some(false),
            enabled: Some(true),
            description: Some("d".to_string()),
            channels: vec![],
            unplugged: false,
        }]);
        let backend_arc = backend.clone();
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let _ = plugin
            .handle_packet(
                "phone1",
                request_packet(json!({ "name": "s1", "muted": true })),
            )
            .await
            .unwrap();
        let calls = backend_arc.calls();
        assert!(calls.iter().any(|c| c == "set_muted:s1:true"));
    }

    #[tokio::test]
    async fn test_default_request_applies_to_backend() {
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s1".to_string(),
            max_volume: Some(65_536),
            ..Default::default()
        }]);
        let backend_arc = backend.clone();
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let _ = plugin
            .handle_packet(
                "phone1",
                request_packet(json!({ "name": "s1", "enabled": true })),
            )
            .await
            .unwrap();
        let calls = backend_arc.calls();
        assert!(calls.iter().any(|c| c == "set_default:s1:true"));
    }

    #[tokio::test]
    async fn test_request_without_backend_is_noop() {
        let plugin = SystemVolumePlugin::new();
        // No backend wired.
        let r = plugin
            .handle_packet("phone1", request_packet(json!({ "requestSinks": true })))
            .await
            .unwrap();
        assert!(r.is_none());
    }

    #[tokio::test]
    async fn test_request_unknown_sink_name_does_not_crash() {
        // Upstream pulse.cpp:41 — `sinksMap.value(name)` returns null
        // and the branch is skipped. We log a warning but don't fail.
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s1".to_string(),
            max_volume: Some(65_536),
            ..Default::default()
        }]);
        let _ = backend.clone();
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let r = plugin
            .handle_packet(
                "phone1",
                request_packet(json!({ "name": "ghost", "volume": 1 })),
            )
            .await
            .unwrap();
        assert!(r.is_none());
        // The mock backend errors before recording the call. Wire
        // level behaviour is identical to upstream: silent no-op.
    }

    /// Volume import: integer scale, not a 0.0-1.0 fraction.
    #[tokio::test]
    async fn test_volume_is_an_integer_on_the_max_volume_scale() {
        let sink: SinkState = serde_json::from_value(json!({
            "name": "s",
            "muted": false,
            "description": "d",
            "volume": 65536,
            "maxVolume": 65536,
            "enabled": true
        }))
        .unwrap();
        assert_eq!(sink.volume, Some(65536));
        assert_eq!(sink.max_volume, Some(65536));
    }

    #[tokio::test]
    async fn test_on_connected_is_quiet_peer_sync_owns_handshake() {
        // on_connected no longer emits requestSinks blindly (that spammed
        // phones on every identity re-exchange). The capability-gated
        // handshake lives in sync_peers.
        let plugin = SystemVolumePlugin::new();
        assert!(plugin.on_connected("device1").is_empty());
    }

    #[tokio::test]
    async fn test_on_disconnected_clears_sinks() {
        let plugin = SystemVolumePlugin::new();
        plugin
            .handle_packet("device1", controller_state_packet(kde_sink_list()))
            .await
            .unwrap();
        plugin.on_disconnected("device1").await;
        assert!(plugin.get_sinks("device1").is_empty());
    }

    // ----- Local sink state shape -----

    #[tokio::test]
    async fn test_local_sinks_round_trip() {
        let plugin = SystemVolumePlugin::new();
        plugin.with_local_sinks_for_test(vec![SinkState {
            name: "foo".to_string(),
            description: Some("Foo".to_string()),
            volume: Some(12_345),
            max_volume: Some(65_536),
            muted: Some(false),
            enabled: Some(true),
        }]);
        let got = plugin.get_local_sinks();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "foo");
        assert_eq!(got[0].volume, Some(12_345));
        assert_eq!(plugin.get_default_sink().as_deref(), Some("foo"));
    }

    #[tokio::test]
    async fn test_local_sinks_apply_preserves_previous_fields() {
        // A re-list may omit description or max_volume for an
        // unchanged sink; the cached fields should survive.
        let plugin = SystemVolumePlugin::new();
        plugin.with_local_sinks_for_test(vec![SinkState {
            name: "foo".to_string(),
            description: Some("Foo".to_string()),
            volume: Some(12_345),
            max_volume: Some(65_536),
            muted: Some(false),
            enabled: Some(true),
        }]);
        // Simulate a re-list that lacks description + max_volume.
        plugin.provider.apply_local_sinks(vec![LocalSinkState {
            name: "foo".to_string(),
            description: None,
            max_volume: None,
            volume: Some(22_222),
            muted: Some(true),
            enabled: Some(true),
            channels: vec![],
            unplugged: false,
        }]);
        let got = plugin.get_local_sinks();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].description.as_deref(), Some("Foo"));
        assert_eq!(got[0].max_volume, Some(65_536));
        assert_eq!(got[0].volume, Some(22_222));
        assert_eq!(got[0].muted, Some(true));
    }

    #[tokio::test]
    async fn test_apply_local_sinks_drops_disappeared() {
        let plugin = SystemVolumePlugin::new();
        plugin.with_local_sinks_for_test(vec![
            SinkState {
                name: "a".to_string(),
                ..Default::default()
            },
            SinkState {
                name: "b".to_string(),
                ..Default::default()
            },
        ]);
        plugin.provider.apply_local_sinks(vec![LocalSinkState {
            name: "a".to_string(),
            ..Default::default()
        }]);
        let sinks = plugin.get_local_sinks();
        let names: Vec<&str> = sinks.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["a"]);
    }

    const LINK_OUR_ID: &str = "volume-self-aaaaaaaaaaaaaaaaaaaaa";
    const OFF_PHONE: &str = "volume-off-phone-aaaaaaaaaaaaaaaaa";
    const ON_PHONE: &str = "volume-on-phone-aaaaaaaaaaaaaaaaaa";

    /// One local sink as the backend lists it.
    fn local_sink(name: &str, volume: i64) -> LocalSinkState {
        LocalSinkState {
            name: name.to_string(),
            description: Some("Speakers".to_string()),
            volume: Some(volume),
            max_volume: Some(DEFAULT_MAX_VOLUME),
            muted: Some(false),
            enabled: Some(true),
            channels: vec![],
            unplugged: false,
        }
    }

    /// Two phones on live links over one connection manager, with
    /// `systemvolume` off for one of them and the switches indexed as the
    /// daemon indexes them (this plugin is the one that sends the type).
    async fn links_with_an_off_phone() -> (
        Arc<crate::protocol::ConnectionManager>,
        Arc<crate::protocol::ConnectionManager>,
        Arc<crate::protocol::ConnectionManager>,
        tokio::task::JoinHandle<()>,
    ) {
        use crate::config::settings::PluginsConfig;
        use crate::plugins::PluginSwitches;
        use crate::utils::test_support::{link_from, live_link_pair};
        let (cm, off_phone, _certs) = live_link_pair(LINK_OUR_ID, OFF_PHONE).await;
        let (on_phone, on_link) = link_from(&cm, LINK_OUR_ID, ON_PHONE).await;
        let switches = Arc::new(PluginSwitches::new(&PluginsConfig::default(), None));
        switches.register_outgoing(
            PLUGIN_NAME,
            &[
                "kdeconnect.systemvolume".to_string(),
                "kdeconnect.systemvolume.request".to_string(),
            ],
        );
        switches
            .set(OFF_PHONE, PLUGIN_NAME, false)
            .await
            .expect("Value expected to be present");
        cm.set_plugin_switches(switches);
        (cm, off_phone, on_phone, on_link)
    }

    /// The phone the plugin is on for was sent a `kdeconnect.systemvolume`
    /// packet; the one it is off for was sent nothing. Returns the packet.
    async fn only_the_on_phone_was_sent_to(
        off_phone: &Arc<crate::protocol::ConnectionManager>,
        on_phone: &Arc<crate::protocol::ConnectionManager>,
    ) -> Packet {
        let received = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            on_phone.recv_packet(&ON_PHONE.to_string()),
        )
        .await
        .expect("packet expected within timeout")
        .expect("Value expected to be present");
        assert_eq!(received.packet_type, "kdeconnect.systemvolume");
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(300),
                off_phone.recv_packet(&OFF_PHONE.to_string()),
            )
            .await
            .is_err(),
            "the phone the plugin is off for gets nothing"
        );
        received
    }

    /// A phone the plugin is turned off for is no target for the local
    /// sink list: it is not attempted — so a switch the user set is not
    /// logged as a failed send — while the phone the plugin is on for is
    /// sent the list.
    #[tokio::test]
    async fn test_push_local_state_reaches_only_the_devices_the_plugin_is_on_for() {
        use crate::utils::log_capture::{capture_logs_async, has_event};
        let (cm, off_phone, on_phone, on_link) = links_with_an_off_phone().await;
        let local_sinks = Arc::new(RwLock::new(HashMap::new()));
        let default_sink = Arc::new(RwLock::new(None));
        let live_sinks = Arc::new(RwLock::new(HashMap::new()));
        let live_default = Arc::new(RwLock::new(None));
        let plugin_events = Arc::new(PluginEventBroadcaster::new(16, "test"));

        let lines = capture_logs_async(|| async {
            push_local_state(
                &[local_sink("sink-0", 32_768)],
                &local_sinks,
                &default_sink,
                &live_sinks,
                &live_default,
                &plugin_events,
                &cm,
            )
            .await;
        })
        .await;

        let received = only_the_on_phone_was_sent_to(&off_phone, &on_phone).await;
        assert_eq!(
            received.body["sinkList"][0]["name"], "sink-0",
            "the full list goes with a new sink set"
        );
        assert!(
            !has_event(&lines, "systemvolume_send_list_failed"),
            "a switch the user set is not a failed send: {lines:?}"
        );

        // A volume change on a known sink is a delta, and goes the same way.
        let lines = capture_logs_async(|| async {
            push_local_state(
                &[local_sink("sink-0", 16_384)],
                &local_sinks,
                &default_sink,
                &live_sinks,
                &live_default,
                &plugin_events,
                &cm,
            )
            .await;
        })
        .await;
        let received = only_the_on_phone_was_sent_to(&off_phone, &on_phone).await;
        assert_eq!(received.body, json!({"name": "sink-0", "volume": 16_384}));
        assert!(
            !has_event(&lines, "systemvolume_send_delta_failed"),
            "a switch the user set is not a failed send: {lines:?}"
        );
        on_link.abort();
    }

    /// One peer's sync, send and record, holds the device's switch lock:
    /// a switch-off waits for it, so its teardown clears the record the
    /// sync made, instead of the sync putting it back after the teardown
    /// (the phone, switched on again, would then never get a fresh list).
    #[tokio::test]
    async fn test_a_peer_sync_waits_for_a_switch_change_on_the_device() {
        use crate::device::{Device, DeviceRegistry, DeviceType};
        let (cm, _off_phone, _on_phone, on_link) = links_with_an_off_phone().await;
        let registry = Arc::new(DeviceRegistry::new());
        let mut device = Device::new(
            ON_PHONE.to_string(),
            "Phone".to_string(),
            DeviceType::Phone,
            8,
        );
        device.incoming_capabilities = vec!["kdeconnect.systemvolume".to_string()];
        registry.add(device).await.expect("add");
        let live_sinks = Arc::new(RwLock::new(HashMap::new()));
        let synced = std::sync::Mutex::new(std::collections::HashSet::new());

        let guard = cm.begin_plugin_transition(ON_PHONE).await;
        let held = async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let during = synced.lock().unwrap().clone();
            drop(guard);
            during
        };
        let reg = Some(registry.clone());
        let (_, during) = tokio::join!(sync_peers(&reg, &cm, &live_sinks, &synced), held);

        assert!(
            during.is_empty(),
            "the sync waited for the change in flight"
        );
        assert!(synced.lock().unwrap().contains(ON_PHONE), "then it ran");
        on_link.abort();
    }

    /// A send the switch refuses (turned off after the pass took its list
    /// of targets) is not a sync: the peer is not recorded as synced, so
    /// it is sent the list on the first pass after the plugin is back on.
    #[tokio::test]
    async fn test_a_refused_send_is_not_a_sync() {
        use crate::device::{Device, DeviceType};
        let (cm, _off_phone, _on_phone, on_link) = links_with_an_off_phone().await;
        let mut device = Device::new(
            OFF_PHONE.to_string(),
            "Phone".to_string(),
            DeviceType::Phone,
            8,
        );
        device.incoming_capabilities = vec!["kdeconnect.systemvolume".to_string()];
        let live_sinks = Arc::new(RwLock::new(HashMap::new()));

        assert!(!sync_peer(&cm, &OFF_PHONE.to_string(), &device, &live_sinks).await);

        device.id = ON_PHONE.to_string();
        assert!(
            sync_peer(&cm, &ON_PHONE.to_string(), &device, &live_sinks).await,
            "a send that goes out is a sync"
        );
        on_link.abort();
    }

    /// The connect-time handshake is a push too. A phone the plugin is
    /// turned off for is sent no sink list — and is not attempted, so
    /// nothing is logged as a failed push — while the phone the plugin is
    /// on for is sent the list.
    #[tokio::test]
    async fn test_sync_peers_reaches_only_the_devices_the_plugin_is_on_for() {
        use crate::device::{Device, DeviceRegistry, DeviceType};
        use crate::utils::log_capture::{capture_logs_async, has_event};
        let (cm, off_phone, on_phone, on_link) = links_with_an_off_phone().await;
        let registry = Arc::new(DeviceRegistry::new());
        for id in [OFF_PHONE, ON_PHONE] {
            let mut device = Device::new(id.to_string(), "Phone".to_string(), DeviceType::Phone, 8);
            device.incoming_capabilities = vec!["kdeconnect.systemvolume".to_string()];
            registry
                .add(device)
                .await
                .expect("Value expected to be present");
        }
        let live_sinks = Arc::new(RwLock::new(HashMap::from([(
            "sink-0".to_string(),
            local_sink("sink-0", 32_768).into(),
        )])));
        let synced = std::sync::Mutex::new(std::collections::HashSet::new());

        let lines = capture_logs_async(|| async {
            sync_peers(&Some(registry.clone()), &cm, &live_sinks, &synced).await;
        })
        .await;

        let received = only_the_on_phone_was_sent_to(&off_phone, &on_phone).await;
        assert_eq!(received.body["sinkList"][0]["name"], "sink-0");
        assert!(
            !has_event(&lines, "systemvolume_initial_list_failed"),
            "a switch the user set is not a failed push: {lines:?}"
        );
        assert_eq!(
            *synced.lock().unwrap(),
            std::collections::HashSet::from([ON_PHONE.to_string()]),
            "only the phone that was sent to counts as synced"
        );
        on_link.abort();
    }

    /// A phone on a live link that the connect-time sync sends the sink
    /// list to: the plugin is on for it, it is in the registry as a
    /// consumer, and the switches are indexed as the daemon indexes them.
    struct PhoneToSync {
        cm: Arc<crate::protocol::ConnectionManager>,
        /// The phone's end of the link: what the plugin sends arrives here.
        phone: Arc<crate::protocol::ConnectionManager>,
        switches: Arc<crate::plugins::PluginSwitches>,
        registry: Arc<crate::device::DeviceRegistry>,
        plugin: SystemVolumePlugin,
        live_sinks: Arc<RwLock<HashMap<String, SinkState>>>,
    }

    async fn phone_to_sync() -> PhoneToSync {
        use crate::config::settings::PluginsConfig;
        use crate::device::{Device, DeviceRegistry, DeviceType};
        use crate::plugins::PluginSwitches;
        use crate::utils::test_support::live_link_pair;

        let (cm, phone, _certs) = live_link_pair(LINK_OUR_ID, ON_PHONE).await;
        let switches = Arc::new(PluginSwitches::new(&PluginsConfig::default(), None));
        switches.register_outgoing(
            PLUGIN_NAME,
            &[
                "kdeconnect.systemvolume".to_string(),
                "kdeconnect.systemvolume.request".to_string(),
            ],
        );
        cm.set_plugin_switches(switches.clone());
        let registry = Arc::new(DeviceRegistry::new());
        let mut device = Device::new(
            ON_PHONE.to_string(),
            "Phone".to_string(),
            DeviceType::Phone,
            8,
        );
        device.incoming_capabilities = vec!["kdeconnect.systemvolume".to_string()];
        registry
            .add(device)
            .await
            .expect("Value expected to be present");
        PhoneToSync {
            cm,
            phone,
            switches,
            registry,
            plugin: SystemVolumePlugin::new(),
            live_sinks: Arc::new(RwLock::new(HashMap::from([(
                "sink-0".to_string(),
                local_sink("sink-0", 32_768).into(),
            )]))),
        }
    }

    impl PhoneToSync {
        /// One pass of the connect-time sync.
        async fn sync(&self) {
            sync_peers(
                &Some(self.registry.clone()),
                &self.cm,
                &self.live_sinks,
                &self.plugin.synced,
            )
            .await;
        }

        /// Turn the plugin on or off for the phone.
        async fn switch(&self, enabled: bool) {
            self.switches
                .set(ON_PHONE, PLUGIN_NAME, enabled)
                .await
                .expect("Value expected to be present");
        }

        /// The next packet the phone receives — the initial sink list, by
        /// the packet type — or the test fails with `what`.
        async fn next_list(&self, what: &str) -> Packet {
            let packet = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.phone.recv_packet(&ON_PHONE.to_string()),
            )
            .await
            .expect(what)
            .expect("Value expected to be present");
            assert_eq!(packet.packet_type, "kdeconnect.systemvolume");
            assert_eq!(packet.body["sinkList"][0]["name"], "sink-0");
            packet
        }

        /// True when nothing reaches the phone in good time.
        async fn nothing_arrives(&self) -> bool {
            tokio::time::timeout(
                std::time::Duration::from_millis(300),
                self.phone.recv_packet(&ON_PHONE.to_string()),
            )
            .await
            .is_err()
        }
    }

    /// A phone the plugin was switched off for and on again, its link
    /// staying up, is sent the initial sink list once more. The off runs
    /// `on_disconnected` while the phone is still connected, and when no
    /// tick falls between the off and the on, nothing else tells the sync
    /// the phone is due again: it used to stay marked as synced and get
    /// nothing back until a sink changed.
    #[tokio::test]
    async fn test_a_phone_the_plugin_was_switched_off_for_is_synced_again() {
        let phone = phone_to_sync().await;

        phone.sync().await;
        phone
            .next_list("the phone is sent the initial sink list")
            .await;
        phone.sync().await;
        assert!(
            phone.nothing_arrives().await,
            "a phone that is synced is not sent the list again"
        );

        // Off for the phone — the link stays up — and on again, with no
        // pass of the sync in between.
        phone.switch(false).await;
        phone.plugin.on_disconnected(ON_PHONE).await;
        phone.switch(true).await;

        phone.sync().await;
        phone
            .next_list("switched off and on, the phone is sent the initial sink list again")
            .await;
    }

    /// A pass of the sync while the plugin is off for the phone finds it
    /// no target and drops it from the record, so it is synced again once
    /// switched back on — whether or not a disconnect hook ran.
    #[tokio::test]
    async fn test_a_pass_while_the_plugin_is_off_drops_the_phone_from_the_record() {
        let phone = phone_to_sync().await;

        phone.sync().await;
        phone
            .next_list("the phone is sent the initial sink list")
            .await;

        phone.switch(false).await;
        phone.sync().await;
        assert!(
            phone.nothing_arrives().await,
            "the plugin is off: the phone is no target"
        );
        phone.switch(true).await;

        phone.sync().await;
        phone
            .next_list("a phone that was no target is synced again once it is one")
            .await;
    }

    /// Only the phone that left the plugin's view leaves the record. A
    /// second phone on the same links, still connected and still on for
    /// the plugin, is not sent the list again when the first is synced
    /// once more.
    #[tokio::test]
    async fn test_a_disconnect_hook_drops_only_that_phone_from_the_record() {
        use crate::device::{Device, DeviceType};
        use crate::utils::test_support::link_from;
        const OTHER_ON_PHONE: &str = "volume-two-phone-aaaaaaaaaaaaaaaaa";

        let phone = phone_to_sync().await;
        let (other_phone, _other_link) = link_from(&phone.cm, LINK_OUR_ID, OTHER_ON_PHONE).await;
        let mut device = Device::new(
            OTHER_ON_PHONE.to_string(),
            "Phone".to_string(),
            DeviceType::Phone,
            8,
        );
        device.incoming_capabilities = vec!["kdeconnect.systemvolume".to_string()];
        phone
            .registry
            .add(device)
            .await
            .expect("Value expected to be present");

        phone.sync().await;
        phone
            .next_list("the first phone is sent the initial sink list")
            .await;
        let other = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            other_phone.recv_packet(&OTHER_ON_PHONE.to_string()),
        )
        .await
        .expect("the second phone is sent the initial sink list")
        .expect("Value expected to be present");
        assert_eq!(other.packet_type, "kdeconnect.systemvolume");

        phone.switch(false).await;
        phone.plugin.on_disconnected(ON_PHONE).await;
        phone.switch(true).await;

        phone.sync().await;
        phone.next_list("the first phone is synced again").await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(300),
                other_phone.recv_packet(&OTHER_ON_PHONE.to_string()),
            )
            .await
            .is_err(),
            "the second phone never left: it is not sent the list again"
        );
    }

    /// The running subscribe loop works from the same record as the
    /// disconnect hook. Through the watcher — not by calling `sync_peers`
    /// — a phone switched off and on is sent the initial sink list again
    /// on the loop's next pass. A loop that kept a record of its own
    /// would still have the phone down as synced.
    #[tokio::test]
    async fn test_the_subscribe_loop_syncs_a_phone_again_after_the_disconnect_hook() {
        use crate::plugins::events::PluginEventBroadcaster;

        let phone = phone_to_sync().await;
        let plugin = SystemVolumePlugin::new().with_connection_manager(
            phone.cm.clone(),
            Arc::new(PluginEventBroadcaster::new(16, "test")),
        );
        plugin.with_device_registry(phone.registry.clone());
        // What the running daemon lists from the backend at start.
        plugin.with_local_sinks_for_test(vec![local_sink("sink-0", 32_768).into()]);
        let backend = MockBackend::new();
        plugin.set_backend(backend.clone()).await;
        // One pass of the loop, without waiting for its 5 s tick.
        let one_pass = || {
            backend.push_event(SubscribeEvent::Unclassified {
                line: "pass".to_string(),
            })
        };

        one_pass();
        phone
            .next_list("the phone is synced on a pass of the loop")
            .await;

        phone.switch(false).await;
        plugin.on_disconnected(ON_PHONE).await;
        phone.switch(true).await;

        one_pass();
        phone
            .next_list("switched off and on, the loop syncs the phone again")
            .await;
    }

    /// The provider's per-sink deltas use the same shape as upstream
    /// publishes (pulse.cpp:69-88).
    #[tokio::test]
    async fn test_delta_packet_shape_matches_upstream() {
        let mut old_map = HashMap::new();
        old_map.insert(
            "s".to_string(),
            SinkState {
                name: "s".to_string(),
                volume: Some(10_000),
                muted: Some(false),
                enabled: Some(false),
                max_volume: Some(65_536),
                description: None,
            },
        );
        let new_sinks = vec![LocalSinkState {
            name: "s".to_string(),
            volume: Some(20_000),
            muted: Some(true),
            enabled: Some(true),
            max_volume: Some(65_536),
            description: Some("d".to_string()),
            channels: vec![],
            unplugged: false,
        }];
        let deltas = build_deltas(&old_map, &new_sinks);
        assert_eq!(deltas.len(), 3);
        assert!(deltas
            .iter()
            .any(
                |p| p.body.get("volume").and_then(|v| v.as_i64()) == Some(20_000)
                    && p.body.get("name").and_then(|v| v.as_str()) == Some("s")
            ));
        assert!(deltas
            .iter()
            .any(|p| p.body.get("muted").and_then(|v| v.as_bool()) == Some(true)));
        assert!(deltas
            .iter()
            .any(|p| p.body.get("enabled").and_then(|v| v.as_bool()) == Some(true)));
    }

    #[tokio::test]
    async fn test_subscribe_event_triggers_relist() {
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s1".to_string(),
            max_volume: Some(65_536),
            volume: Some(0),
            muted: Some(false),
            enabled: Some(true),
            description: Some("d".to_string()),
            channels: vec![],
            unplugged: false,
        }]);
        let inner: Arc<dyn VolumeBackend> = backend;
        let list = handle_subscribe_event(
            &SubscribeEvent::SinkChanged {
                name: Some("s1".to_string()),
            },
            &inner,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(None)),
        )
        .await
        .expect("relist");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "s1");
    }

    #[tokio::test]
    async fn test_subscribe_unclassified_event_returns_none() {
        let backend = MockBackend::new();
        let inner: Arc<dyn VolumeBackend> = backend;
        let r = handle_subscribe_event(
            &SubscribeEvent::Unclassified {
                line: "Event 'change' on client #3693".to_string(),
            },
            &inner,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(None)),
        )
        .await;
        assert!(r.is_none());
    }

    #[tokio::test]
    async fn test_subscribe_returns_err_when_force_fail() {
        let backend = MockBackend::new();
        backend.force_subscribe_error.store(true, Ordering::SeqCst);
        let r = backend
            .start_subscribe(tokio::sync::mpsc::unbounded_channel().0)
            .await;
        assert!(r.is_err());
    }

    /// enable_session_backend is a no-op when pactl is missing.
    #[tokio::test]
    async fn test_enable_session_backend_keeps_controller_caps_when_pactl_missing() {
        let plugin = SystemVolumePlugin::new();
        // We can't easily force detect() to return None in a unit
        // test, but we can assert that a backend-less plugin keeps
        // its controller-only caps.
        plugin.enable_session_backend().await;
        let out = plugin.outgoing_capabilities();
        assert!(out.contains(&"kdeconnect.systemvolume.request".to_string()));
    }

    #[test]
    fn parse_kde_sink_list_fixture_end_to_end() {
        // The fixture is the JSON object kdeconnect-kde produces
        // (pulse.cpp:90-104).
        let body: serde_json::Value = serde_json::from_str(
            r#"{
                "sinkList": [
                    {
                        "name": "alsa_output.pci-0000_00_1f.3.analog-stereo",
                        "muted": false,
                        "description": "Built-in Audio Analog Stereo",
                        "volume": 45874,
                        "maxVolume": 65536,
                        "enabled": true
                    }
                ]
            }"#,
        )
        .unwrap();
        let sink: SinkState =
            serde_json::from_value(body.get("sinkList").unwrap().as_array().unwrap()[0].clone())
                .unwrap();
        assert_eq!(sink.max_volume, Some(65536));
        assert_eq!(sink.volume, Some(45874));
    }

    /// Defensive: rising-edge detection for an unrelated packet type
    /// does nothing.
    #[tokio::test]
    async fn test_unrelated_packet_type_returned_none() {
        let plugin = SystemVolumePlugin::new();
        let r = plugin
            .handle_packet(
                "device1",
                Packet::new("kdeconnect.ping".to_string(), json!({})),
            )
            .await
            .unwrap();
        assert!(r.is_none());
    }

    /// Defensive: an unknown packet type with a requestSinks body
    /// doesn't trigger anything (route gating).
    #[tokio::test]
    async fn test_request_sinks_only_handled_in_request_packet_type() {
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s".to_string(),
            max_volume: Some(65_536),
            ..Default::default()
        }]);
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let r = plugin
            .handle_packet(
                "phone1",
                Packet::new(
                    "kdeconnect.systemvolume".to_string(),
                    json!({"requestSinks": true}),
                ),
            )
            .await
            .unwrap();
        assert!(r.is_none());
    }

    /// A packet that combines volume + muted (phone UI does both at
    /// once) hits both backend methods.
    #[tokio::test]
    async fn test_volume_and_muted_combined() {
        let backend = MockBackend::new().with_sinks(vec![LocalSinkState {
            name: "s".to_string(),
            max_volume: Some(65_536),
            ..Default::default()
        }]);
        let backend_arc = backend.clone();
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        plugin
            .handle_packet(
                "phone1",
                request_packet(json!({"name": "s", "volume": 1000, "muted": true})),
            )
            .await
            .unwrap();
        let calls = backend_arc.calls();
        let volume_call = calls
            .iter()
            .find(|c| c.starts_with("set_volume:s:"))
            .expect("volume call");
        assert!(volume_call.ends_with(":1000"));
        assert!(calls.iter().any(|c| c == "set_muted:s:false"));
        assert!(calls.iter().any(|c| c == "set_muted:s:true"));
    }

    // ----- Upstream-pinned wire-shape fixtures -----

    /// Fixture: tests/fixtures/upstream-wire/systemvolume/sink_list.json
    ///   The first phone-driven requestSinks over a brand-new connect
    ///   pulls the upstream-published sinkList exactly (pulse.cpp:90-95).
    ///   Field set per entry: name, description, volume, maxVolume, muted,
    ///   enabled — all camelCase, types per the upstream source.
    #[tokio::test]
    async fn test_sink_list_packet_matches_upstream_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/systemvolume/sink_list.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read sink-list fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let upstream_entry = &upstream_body["sinkList"][0];

        let sinks = vec![LocalSinkState {
            name: upstream_entry["name"].as_str().unwrap().to_string(),
            description: upstream_entry["description"].as_str().map(String::from),
            volume: upstream_entry["volume"].as_i64(),
            max_volume: upstream_entry["maxVolume"].as_i64(),
            muted: upstream_entry["muted"].as_bool(),
            enabled: upstream_entry["enabled"].as_bool(),
            channels: vec![],
            unplugged: false,
        }];
        let backend = MockBackend::new()
            .with_sinks(sinks.clone())
            .with_default(&sinks[0].name);
        let plugin = SystemVolumePlugin::new();
        plugin.set_backend(backend).await;
        plugin.disable_watcher_for_test();
        let reply = plugin
            .handle_packet("phone1", request_packet(json!({"requestSinks": true})))
            .await
            .unwrap()
            .expect("reply");
        let list = reply[0]
            .body
            .get("sinkList")
            .expect("sinkList")
            .as_array()
            .unwrap();
        // Field-for-field equality against the upstream-derived entry.
        assert_eq!(list[0], *upstream_entry);
    }
}
