//! Provider side of the systemvolume plugin: this desktop's audio sinks.
//!
//! Single Responsibility: expose THIS desktop's sinks (from a
//! PulseAudio/PipeWire backend) to a paired phone, and push the deltas
//! when they change. This state belongs to the provider role only; the
//! controller side (the peer desktop's sinks) stays in mod.rs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use tracing::{info, warn};

use crate::plugins::events::PluginEventBroadcaster;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::backend::{detect as detect_pactl, LocalSinkState, SubscribeEvent, VolumeBackend};
use super::{handle_subscribe_event, push_local_state, sync_peers};
use super::{SinkState, DEFAULT_MAX_VOLUME};

/// The provider role's state: this desktop's sinks and the backend seam.
pub(super) struct SystemVolumeProvider {
    /// Provider-side snapshot of THIS desktop's sinks. Single source of
    /// truth for /api/v1/systemvolume/sinks and for the wire payload
    /// when the phone asks. Refreshed on subscribe events and on
    /// requestSinks. Shared with the supervisor task, which mirrors
    /// every pushed state into it.
    pub(super) local_sinks: Arc<RwLock<HashMap<String, SinkState>>>,
    /// Provider default sink name (the one currently marked enabled).
    pub(super) default_sink: Arc<RwLock<Option<String>>>,
    /// Backend seam; `None` until `enable_session_backend()` succeeds.
    /// All provider behavior is gated on this being set.
    pub(super) backend: RwLock<Option<Arc<dyn VolumeBackend>>>,
    /// Connection manager — the fan-out path for pushes to paired
    /// devices on local sink changes (clipboard/mpris pattern).
    pub(super) connection_manager: RwLock<Option<Arc<crate::protocol::ConnectionManager>>>,
    /// Device registry — the supervisor's peer sync reads peer
    /// capabilities from it to decide which side we play per peer:
    /// push sinkList to consumers (peer incoming has
    /// `kdeconnect.systemvolume`), request sinks only from providers
    /// (peer outgoing has it).
    pub(super) device_registry: RwLock<Option<Arc<crate::device::DeviceRegistry>>>,
    /// Plugin event broadcaster — surface local sink changes on the
    /// SSE event stream so the UI/CLI can react.
    pub(super) plugin_events: Arc<PluginEventBroadcaster>,
    /// Subscribe started flag. Idempotent across rewire calls
    /// (clipboard.rs pattern).
    pub(super) watcher_started: AtomicBool,
    /// Cached result of the latest backend availability check; the
    /// tripwire compares this against the committed fixture.
    pub(super) backend_available: AtomicBool,
    /// The devices the subscribe loop has synced on their current
    /// connection, shared with the plugin so its disconnect hook can
    /// hand a device back to be synced again.
    pub(super) synced: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl SystemVolumeProvider {
    /// Wire the connection manager + plugin events broadcaster. Called
    /// from `loader.rs` for the production path.
    pub(super) fn set_connection_manager(
        &mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
        plugin_events: Arc<PluginEventBroadcaster>,
    ) {
        *self
            .connection_manager
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(connection_manager);
        self.plugin_events = plugin_events;
    }

    /// Wire the device registry for the capability-gated peer sync.
    /// Called from bootstrap after the plugin is Arc'd (the loader's
    /// builder chain does not have the registry).
    pub(super) fn set_device_registry(&self, registry: Arc<crate::device::DeviceRegistry>) {
        *self
            .device_registry
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(registry);
    }

    /// Inject a backend (tests use a recording mock; production uses
    /// the pactl detect path).
    pub(super) async fn set_backend(&self, backend: Arc<dyn VolumeBackend>) {
        let available = backend.is_available();
        *self.backend.write().unwrap_or_else(|e| e.into_inner()) = Some(backend);
        self.backend_available.store(available, Ordering::SeqCst);
        self.try_start_watcher().await;
    }

    /// Connect the real local pactl backend. Called ONLY from the
    /// production entry point (bootstrap.rs create_state) — never from
    /// AppState::new, which the test suite exercises against the
    /// developer's live session. Degrades with a log event when pactl
    /// is missing or the PA daemon is unreachable.
    pub(super) async fn enable_session_backend(&self) {
        match detect_pactl() {
            Some(backend) => {
                let name = backend.name().to_string();
                let initial = backend.plugged_sinks().await;
                match initial {
                    Ok(initial) => {
                        let count = initial.len();
                        info!(
                            event = "systemvolume_backend_ready",
                            backend = %name,
                            sinks = count,
                            "Local system-volume backend enabled"
                        );
                        self.apply_local_sinks(initial);
                        self.recompute_default();
                        self.set_backend(Arc::new(backend)).await;
                    }
                    Err(e) => {
                        warn!(
                            backend = %name,
                            error = %e,
                            event = "systemvolume_backend_no_sinks",
                            "pactl backend detected but list_sinks failed; degraded"
                        );
                    }
                }
            }
            None => {
                warn!(
                    event = "systemvolume_backend_unavailable",
                    "No usable PulseAudio/PipeWire backend (pactl missing or daemon unreachable). \
                     Provider side of systemvolume will not advertise."
                );
            }
        }
    }

    pub(super) fn backend(&self) -> Option<Arc<dyn VolumeBackend>> {
        self.backend
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Start the subscribe watcher once both backend and connection
    /// manager are present. Idempotent (clipboard.rs pattern).
    async fn try_start_watcher(&self) {
        if self.watcher_started.load(Ordering::SeqCst) {
            return;
        }
        let (Some(cm), Some(backend)) = (
            self.connection_manager
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            self.backend(),
        ) else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<SubscribeEvent>();
        if let Err(e) = backend.start_subscribe(tx).await {
            warn!(
                error = %e,
                event = "systemvolume_subscribe_unavailable",
                "Could not start pactl subscribe"
            );
            return;
        }
        self.watcher_started.store(true, Ordering::SeqCst);

        let local_sinks = self.local_sinks_handle();
        let default_sink = self.default_sink_handle();
        let live_sinks = self.local_sinks.clone();
        let live_default = self.default_sink.clone();
        let registry_for_loop = self
            .device_registry
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let backend_for_loop = backend.clone();
        let plugin_events = self.plugin_events.clone();
        let cm_for_loop = cm.clone();
        let synced_for_loop = self.synced.clone();

        // Supervised subscribe loop. Exponential backoff on unexpected
        // exit (clipboard.rs WATCHER_INITIAL_BACKOFF / MAX_BACKOFF /
        // HEALTHY_AFTER pattern). A 5s tick drives the capability-gated
        // peer sync so newly connected consumers get their sinkList
        // without waiting for a sink event.
        tokio::spawn(async move {
            const INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_millis(500);
            const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
            const HEALTHY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
            let mut backoff = INITIAL_BACKOFF;
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let started = std::time::Instant::now();
                let exited = loop {
                    tokio::select! {
                        ev = rx.recv() => {
                            match ev {
                                Some(ev) => {
                                    if let Some(new_list) = handle_subscribe_event(
                                        &ev,
                                        &backend_for_loop,
                                        &local_sinks,
                                        &default_sink,
                                    )
                                    .await
                                    {
                                        push_local_state(
                                            &new_list,
                                            &local_sinks,
                                            &default_sink,
                                            &live_sinks,
                                            &live_default,
                                            &plugin_events,
                                            &cm_for_loop,
                                        )
                                        .await;
                                    }
                                }
                                None => break true,
                            }
                        }
                        _ = tick.tick() => {}
                    }
                    sync_peers(
                        &registry_for_loop,
                        &cm_for_loop,
                        &live_sinks,
                        &synced_for_loop,
                    )
                    .await;
                };
                let _ = exited;
                if started.elapsed() >= HEALTHY_AFTER {
                    backoff = INITIAL_BACKOFF;
                }
                tracing::warn!(
                    backoff_ms = backoff.as_millis() as u64,
                    event = "systemvolume_subscribe_restart",
                    "pactl subscribe exited; restarting after backoff"
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                // Re-arm the subscription. The previous sender is
                // gone; we build a fresh channel and pass a new
                // sender in.
                let (new_tx, new_rx) = tokio::sync::mpsc::unbounded_channel::<SubscribeEvent>();
                if let Err(e) = backend_for_loop.start_subscribe(new_tx).await {
                    tracing::warn!(
                        error = %e,
                        event = "systemvolume_subscribe_respawn_failed",
                        "could not respawn pactl subscribe"
                    );
                }
                rx = new_rx;
            }
        });
    }

    /// Test-visible handle to the local-sinks map. Returns a clone of
    /// the sink state for `name`.
    pub(super) fn get_local_sink(&self, name: &str) -> Option<SinkState> {
        self.local_sinks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    /// All known local sinks, sorted by name so callers get a stable
    /// order out of the map.
    pub(super) fn get_local_sinks(&self) -> Vec<SinkState> {
        let guard = self.local_sinks.read().unwrap_or_else(|e| e.into_inner());
        let mut sinks: Vec<SinkState> = guard.values().cloned().collect();
        sinks.sort_by(|a, b| a.name.cmp(&b.name));
        sinks
    }

    /// Default sink name, if any.
    pub(super) fn get_default_sink(&self) -> Option<String> {
        self.default_sink
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Apply a fresh local-sinks list to the cached state. Preserves
    /// `description`/`max_volume` for sinks we already know about
    /// (pactl sometimes returns them empty for entries that survived
    /// a refresh).
    pub(super) fn apply_local_sinks(&self, sinks: Vec<LocalSinkState>) {
        let mut state = self.local_sinks.write().unwrap_or_else(|e| e.into_inner());
        let new_names: std::collections::HashSet<String> =
            sinks.iter().map(|s| s.name.clone()).collect();
        // Drop sinks that disappeared.
        state.retain(|name, _| new_names.contains(name));
        for s in sinks {
            let mut existing = state.get(&s.name).cloned().unwrap_or_default();
            if s.description.is_some() {
                existing.description = s.description.clone();
            }
            if s.max_volume.is_some() {
                existing.max_volume = s.max_volume;
            }
            if s.volume.is_some() {
                existing.volume = s.volume;
            }
            if s.muted.is_some() {
                existing.muted = s.muted;
            }
            // enabled carries the default-sink flag from mark_default;
            // recompute_default reads it back from this state, so it must
            // be merged here or the default is never discovered.
            if s.enabled.is_some() {
                existing.enabled = s.enabled;
            }
            existing.name = s.name.clone();
            state.insert(s.name.clone(), existing);
        }
    }

    /// Update the default-sink marker after a fresh list.
    fn recompute_default(&self) {
        let state = self.local_sinks.read().unwrap_or_else(|e| e.into_inner());
        let mut default = self.default_sink.write().unwrap_or_else(|e| e.into_inner());
        let new_default = state
            .values()
            .find(|s| s.enabled == Some(true))
            .map(|s| s.name.clone());
        *default = new_default;
    }

    /// Snapshot-based handles for the supervisor task. The supervisor
    /// holds its own copy so a refresh on the wire doesn't poison its
    /// diff.
    fn local_sinks_handle(&self) -> Arc<RwLock<HashMap<String, SinkState>>> {
        let snapshot = self
            .local_sinks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Arc::new(RwLock::new(snapshot))
    }

    fn default_sink_handle(&self) -> Arc<RwLock<Option<String>>> {
        Arc::new(RwLock::new(
            self.default_sink
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        ))
    }

    /// Test-visible: simulate a backend-availability flip.
    pub(super) fn set_backend_available_for_test(&self, available: bool) {
        self.backend_available.store(available, Ordering::SeqCst);
    }

    /// Test-visible: force the watcher to never start (so tests can
    /// exercise the request path without a real subscribe process).
    pub(super) fn disable_watcher_for_test(&self) {
        self.watcher_started.store(false, Ordering::SeqCst);
    }

    /// Test-visible: bootstrap local sinks for tests.
    pub(super) fn with_local_sinks_for_test(&self, sinks: Vec<SinkState>) {
        {
            let mut state = self.local_sinks.write().unwrap_or_else(|e| e.into_inner());
            for s in sinks {
                state.insert(s.name.clone(), s);
            }
        }
        self.recompute_default();
    }

    /// Handle an incoming `kdeconnect.systemvolume.request` from a paired
    /// phone. Two shapes, both upstream-defined:
    ///
    /// 1. `{"requestSinks": true}` — phone wants the full sink list.
    ///    We refresh from the backend and reply with a `sinkList`
    ///    packet (systemvolumeplugin-pulse.cpp:36-37).
    /// 2. `{"name": "...", "volume": N | "muted": bool | "enabled":
    ///    bool}` — phone wants to control one of our sinks. We apply
    ///    the change via the backend (pulse.cpp:41-54). Note: when
    ///    the backend doesn't have the sink, we log and return
    ///    without error (matches upstream, which silently no-ops via
    ///    the same `sinksMap.value(name)` lookup at pulse.cpp:41).
    pub(super) async fn handle_provider_request(
        &self,
        device_id: &str,
        packet: Packet,
    ) -> Result<Option<Vec<Packet>>> {
        let Some(backend) = self.backend() else {
            warn!(
                device_id = %device_id,
                event = "systemvolume_request_no_backend",
                "systemvolume.request received but no backend wired"
            );
            return Ok(None);
        };

        let body = &packet.body;

        // Every value here changes this machine's audio (or asks for a
        // reply): read them all first, so an unusable one refuses the
        // whole packet (plugins::peer_value).
        use crate::plugins::peer_value::action as read;
        use serde_json::Value;
        let request_sinks = read(device_id, body, "requestSinks", Value::as_bool)?;
        let name = read(device_id, body, "name", Value::as_str)?;
        // B6 (2026-09-02 audit): a volume is good only between 0 and the
        // sink's own ceiling (pulse.cpp:71,94 — `max_volume`); outside it
        // the packet is refused rather than clamped, like any unusable
        // value that drives an action.
        let max_volume = name
            .and_then(|name| {
                self.local_sinks_handle()
                    .read()
                    .ok()
                    .and_then(|sinks| sinks.get(name).and_then(|s| s.max_volume))
            })
            .unwrap_or(DEFAULT_MAX_VOLUME)
            .max(0);
        let volume = read(device_id, body, "volume", |v| {
            v.as_i64().filter(|v| (0..=max_volume).contains(v))
        })?;
        let muted = read(device_id, body, "muted", Value::as_bool)?;
        let enabled = read(device_id, body, "enabled", Value::as_bool)?;

        // requestSinks path
        if request_sinks == Some(true) {
            let sinks = match backend.plugged_sinks().await {
                Ok(sinks) => sinks,
                Err(e) => {
                    warn!(
                        device_id = %device_id,
                        error = %e,
                        event = "systemvolume_list_failed",
                        "list_sinks failed during requestSinks"
                    );
                    return Ok(None);
                }
            };
            self.apply_local_sinks(sinks.clone());
            self.recompute_default();
            info!(
                device_id = %device_id,
                sinks = sinks.len(),
                event = "systemvolume_request_sinks",
                "Answering requestSinks with sinkList"
            );
            return Ok(Some(vec![self.sink_list_packet(&sinks)]));
        }

        // Per-sink control path. Pulse.cpp:43-54: `volume` ALSO
        // clears mute (setMuted(false)), and `enabled` is a
        // default-sink bit.
        let Some(name) = name else {
            warn!(
                device_id = %device_id,
                event = "systemvolume_request_unkeyed",
                "systemvolume.request packet has no `name`, ignoring"
            );
            return Ok(None);
        };

        // Upstream applies volume FIRST (pulse.cpp:43-46), then
        // muted (49), then enabled (51). We mirror.
        if let Some(volume) = volume {
            if let Err(e) = backend.set_volume(name, volume).await {
                warn!(
                    device_id = %device_id,
                    sink = ?name,
                    error = %e,
                    event = "systemvolume_set_volume_failed",
                    "set_volume on backend failed"
                );
                return Ok(None);
            }
            // Pulse.cpp:46 also un-mutes: plugin.cpp:43-46 sets
            // volume AND calls setMuted(false).
            if let Err(e) = backend.set_muted(name, false).await {
                warn!(
                    device_id = %device_id,
                    sink = ?name,
                    error = %e,
                    event = "systemvolume_unmute_failed",
                    "set_muted(false) on backend failed"
                );
            }
        }
        if let Some(muted) = muted {
            if let Err(e) = backend.set_muted(name, muted).await {
                warn!(
                    device_id = %device_id,
                    sink = ?name,
                    error = %e,
                    event = "systemvolume_set_muted_failed",
                    "set_muted on backend failed"
                );
                return Ok(None);
            }
        }
        if let Some(enabled) = enabled {
            if let Err(e) = backend.set_default(name, enabled).await {
                warn!(
                    device_id = %device_id,
                    sink = ?name,
                    error = %e,
                    event = "systemvolume_set_default_failed",
                    "set_default on backend failed"
                );
                return Ok(None);
            }
        }

        Ok(None)
    }

    /// Build the upstream-shape sinkList packet.
    /// (`kdeconnect.systemvolume`, body = `{ "sinkList": [ ... ] }`)
    fn sink_list_packet(&self, sinks: &[LocalSinkState]) -> Packet {
        let list: Vec<SinkState> = sinks.iter().cloned().map(SinkState::from).collect();
        Packet::new(
            "kdeconnect.systemvolume".to_string(),
            serde_json::json!({ "sinkList": list }),
        )
    }

    /// Whether a local audio backend is wired and reported available.
    pub(super) fn is_available(&self) -> bool {
        self.backend_available.load(Ordering::SeqCst)
    }
}
