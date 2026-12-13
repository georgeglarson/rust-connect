//! MPRIS control role (this daemon is the player host).
//!
//! Single Responsibility: publish the local session's players and honor
//! the phone's control requests against the live bus. This state belongs
//! to the control role only; the remote role lives in `remote.rs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::{debug, info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::zbus_backend;
use super::{
    build_album_art_envelope, LocalPlayerState, MprisBackend, MprisBackendEvent, MprisCore,
    ALBUM_ART_MAX_BYTES, ALLOWED_ACTIONS,
};

/// The control role's state: the local session players and the bus seam.
pub(super) struct MprisControl {
    /// Control-role core (local session players).
    pub(super) core: Arc<MprisCore>,
    pub(super) backend: StdRwLock<Option<Arc<dyn MprisBackend>>>,
    pub(super) connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    /// Whether a device may see and control this computer's players.
    pub(super) device_settings: Arc<crate::plugins::DeviceSettingsStore>,
    pub(super) watcher_started: AtomicBool,
}

impl MprisControl {
    /// Inject a session MPRIS backend (unit tests use a mock).
    pub(super) fn set_backend(&self, backend: Arc<dyn MprisBackend>) {
        {
            let mut guard = self.backend.write().unwrap_or_else(|e| e.into_inner());
            *guard = Some(backend);
        }
        self.try_start_watcher();
    }

    /// Connect the real session-bus backend. Called ONLY from the production
    /// entry point (bootstrap.rs create_state) — never from AppState::new,
    /// which the test suite exercises against the developer's live session.
    /// Degrades with a log event, mousepad/clipboard-style, when no session
    /// bus is reachable.
    pub(super) async fn enable_session_backend(&self) {
        match zbus_backend::ZbusMprisBackend::connect().await {
            Ok(backend) => {
                info!(
                    event = "mpris_backend_ready",
                    backend = backend.name(),
                    "Session MPRIS backend enabled"
                );
                self.set_backend(Arc::new(backend));
            }
            Err(e) => {
                warn!(
                    error = %e,
                    event = "mpris_backend_unavailable",
                    "No session D-Bus for MPRIS. Control role degraded to empty player list; \
                     remote (phone-as-player) role unaffected."
                );
            }
        }
    }

    pub(super) fn backend(&self) -> Option<Arc<dyn MprisBackend>> {
        self.backend
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Start the backend event fan-out task once both the backend and the
    /// connection manager are present. Idempotent (clipboard.rs pattern).
    pub(super) fn try_start_watcher(&self) {
        if self.watcher_started.load(Ordering::SeqCst) {
            return;
        }
        let (Some(cm), Some(backend)) = (self.connection_manager.clone(), self.backend()) else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_err() {
            warn!(
                event = "mpris_watcher_no_runtime",
                "No tokio runtime in scope; MPRIS watcher not started"
            );
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<MprisBackendEvent>();
        if let Err(e) = backend.start_watching(tx) {
            // Do NOT mark started: a failed start must stay retryable (the
            // next set_backend/with_connection_manager tries again).
            warn!(error = %e, event = "mpris_watcher_unavailable", "Could not start MPRIS watcher");
            return;
        }
        self.watcher_started.store(true, Ordering::SeqCst);

        let core = self.core.clone();
        let settings = self.device_settings.clone();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let packet = match event {
                    MprisBackendEvent::PlayerAdded(state) => {
                        info!(
                            player = %state.name,
                            service = %state.service,
                            event = "mpris_player_added",
                            "Local MPRIS player appeared"
                        );
                        Some(core.apply_player_added(state))
                    }
                    MprisBackendEvent::PlayerRemoved { service } => {
                        info!(
                            service = %service,
                            event = "mpris_player_removed",
                            "Local MPRIS player vanished"
                        );
                        core.apply_player_removed(&service)
                    }
                    MprisBackendEvent::PropertiesChanged { state, changed } => {
                        core.apply_props_changed(state, &changed)
                    }
                    MprisBackendEvent::Seeked {
                        service,
                        position_us,
                    } => core.apply_seeked(&service, position_us),
                    MprisBackendEvent::BackendLost => {
                        warn!(
                            event = "mpris_backend_lost",
                            "Session MPRIS backend lost — clearing cache for recovery"
                        );
                        Some(core.apply_backend_lost())
                    }
                };
                let Some(packet) = packet else { continue };
                // Fan out to every connected device the plugin is on for,
                // in the plugin's name: the switch set for it is the one
                // that decides, not who else sends the packet type.
                for device_id in cm.connected_device_ids_with(super::PLUGIN_NAME).await {
                    if !settings.get(&device_id).share_players {
                        continue;
                    }
                    if let Err(e) = cm
                        .send_packet_from(super::PLUGIN_NAME, &device_id, &packet)
                        .await
                    {
                        warn!(
                            device_id = %device_id,
                            error = %e,
                            event = "mpris_send_failed",
                            "Failed to send MPRIS packet"
                        );
                    }
                }
            }
        });
    }

    pub(super) fn player_list_for(&self, device_id: &str) -> Packet {
        if self.device_settings.get(device_id).share_players {
            self.core.player_list_packet()
        } else {
            MprisCore::no_players_packet()
        }
    }

    pub(super) async fn send_player_list(&self, device_id: &str) {
        let (Some(cm), Some(_)) = (&self.connection_manager, self.backend()) else {
            return;
        };
        let (device_id, list) = (device_id.to_string(), self.player_list_for(device_id));
        let sent = cm.send_packet_from(super::PLUGIN_NAME, &device_id, &list);
        if let Err(e) = sent.await {
            debug!(device_id = %device_id, error = %e, event = "mpris_list_not_sent", "Could not tell a device which players there are");
        }
    }

    /// Local (control-role) players by display name — for the REST API.
    pub(super) fn local_players(&self) -> Vec<LocalPlayerState> {
        self.core.read_players().values().cloned().collect()
    }

    // -----------------------------------------------------------------
    // Control role: honor kdeconnect.mpris.request against the live bus.
    // Branch-for-branch oracle: kdeconnect-kde mpriscontrolplugin.cpp:255-358.
    // -----------------------------------------------------------------

    /// Album-art payload request handler (mpriscontrolplugin.cpp:217-253).
    ///
    /// The phone asks with `{"player": ..., "albumArtUrl": ...}` (kdeconnect-
    /// android MprisReceiverPlugin.java:123-132). We honor the request only
    /// when the backend resolves it to a local file — that resolution is
    /// the staleness check at mpriscontrolplugin.cpp:231-235 (the daemon
    /// re-fetches the current `mpris:artUrl` and refuses if the phone's URL
    /// doesn't match), plus the file://-only guard at :238-240. None ↔
    /// upstream `sendAlbumArt` returning false, mirrored at KDE side
    /// (placeholder cover retained upstream too).
    ///
    /// The wire shape is byte-for-byte upstream on the body; the envelope
    /// (payloadSize + payloadTransferInfo) is the daemon's standard
    /// payload-transfer machinery, the same wire path the share plugin
    /// uses — see `src/protocol/payload_transfer.rs` and the share
    /// handler at `src/api/handlers/share.rs`.
    async fn handle_album_art_request(
        &self,
        device_id: &str,
        player: &str,
        requested_url: &str,
    ) -> Option<Vec<Packet>> {
        let backend = self.backend()?;
        let source = match backend.album_art(player, requested_url).await {
            Some(src) => src,
            None => {
                debug!(
                    device_id = %device_id,
                    player = ?player,
                    event = "mpris_album_art_unavailable",
                    "Album art request declined (player unknown, stale URL, or non-file scheme)"
                );
                return None;
            }
        };

        // Daemon-side resource bound. The backend's mpris:artUrl match is
        // upstream-correctness; this cap is the daemon's own ceiling on
        // listener lifetime vs file size.
        if source.size > ALBUM_ART_MAX_BYTES {
            warn!(
                device_id = %device_id,
                player = ?player,
                size = source.size,
                max = ALBUM_ART_MAX_BYTES,
                event = "mpris_album_art_too_large",
                "Album art exceeds the daemon-side size cap; refusing payload transfer"
            );
            return None;
        }

        let cm = self.connection_manager.clone()?;
        let transfer = crate::protocol::payload_transfer::PayloadTransfer::new(
            cm.cert_manager.clone(),
            device_id.to_string(),
        );
        let local_ip = cm.get_local_addr(&device_id.to_string()).await?.ip();
        let (transfer_info, handle) = match transfer.send_file(&source.path, local_ip).await {
            Ok(result) => result,
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    player = ?player,
                    error = %e,
                    event = "mpris_album_art_transfer_init_failed",
                    "Failed to initiate album-art payload transfer"
                );
                return None;
            }
        };

        // Body shape: mpriscontrolplugin.cpp:246-251 (sender) +
        // MprisReceiverPlugin.java:254-259 (receiver expects the same body
        // keys). payloadSize / payloadTransferInfo are top-level
        // (NetworkPacket.kt).
        let packet = build_album_art_envelope(player, &source, &transfer_info);

        if let Err(e) = cm.send_packet(&device_id.to_string(), &packet).await {
            handle.abort();
            warn!(
                device_id = %device_id,
                player = ?player,
                error = %e,
                event = "mpris_album_art_send_failed",
                "Failed to send album-art envelope packet"
            );
            return None;
        }

        // The transfer runs concurrently with the rest of the daemon;
        // on failure we log but don't retry — the phone's placeholder
        // cover is the fallback. Mirrors the share path's handle.await
        // semantics in non-blocking form.
        let device_id_for_log = device_id.to_string();
        let player_for_log = player.to_string();
        tokio::spawn(async move {
            match handle.await {
                Ok(Ok(())) => {
                    debug!(
                        device_id = %device_id_for_log,
                        player = ?player_for_log,
                        event = "mpris_album_art_sent",
                        "Album art payload transferred"
                    );
                }
                Ok(Err(e)) => {
                    warn!(
                        device_id = %device_id_for_log,
                        player = ?player_for_log,
                        error = %e,
                        event = "mpris_album_art_transfer_failed",
                        "Album art payload transfer failed"
                    );
                }
                Err(e) => {
                    warn!(
                        device_id = %device_id_for_log,
                        player = ?player_for_log,
                        error = %e,
                        event = "mpris_album_art_transfer_join_failed",
                        "Album art payload transfer task join failed"
                    );
                }
            }
        });

        Some(vec![packet])
    }

    pub(super) async fn handle_control_request(
        &self,
        device_id: &str,
        packet: Packet,
    ) -> Result<Option<Vec<Packet>>> {
        let body = &packet.body;

        // A packet carrying playerList is an mpris CLIENT talking, not a
        // control peer (mpriscontrolplugin.cpp:257-259).
        if body.get("playerList").is_some() {
            return Ok(None);
        }

        // Every value here drives an action (a command, a file send, a
        // reply): read them all before acting on any, so an unusable one
        // refuses the whole packet (plugins::peer_value).
        use crate::plugins::peer_value::action as read;
        use serde_json::Value;
        let player = read(device_id, body, "player", Value::as_str)?.unwrap_or("");
        let album_art_url = read(device_id, body, "albumArtUrl", Value::as_str)?;
        let wants_player_list =
            read(device_id, body, "requestPlayerList", Value::as_bool)?.unwrap_or(false);
        // An action outside the allowed set, a volume outside 0-100 and a
        // position that is negative or overflows µs are unusable: refused
        // with the rest of the packet, before any command runs.
        let action = read(device_id, body, "action", |v| {
            v.as_str().filter(|a| ALLOWED_ACTIONS.contains(a))
        })?;
        let loop_status = read(device_id, body, "setLoopStatus", |v| {
            v.as_str()
                .filter(|s| matches!(*s, "None" | "Track" | "Playlist"))
        })?;
        let shuffle = read(device_id, body, "setShuffle", Value::as_bool)?;
        let volume = read(device_id, body, "setVolume", |v| {
            v.as_i64().filter(|v| (0..=100).contains(v))
        })?;
        let seek_offset = read(device_id, body, "Seek", Value::as_i64)?;
        let set_position = read(device_id, body, "SetPosition", |v| {
            v.as_i64()
                .filter(|p| *p >= 0 && p.checked_mul(1000).is_some())
        })?;
        let want_now_playing =
            read(device_id, body, "requestNowPlaying", Value::as_bool)?.unwrap_or(false);
        let want_volume = read(device_id, body, "requestVolume", Value::as_bool)?.unwrap_or(false);

        // Not shared: there are no players, whatever it asks of them.
        if !self.device_settings.get(device_id).share_players {
            return Ok(Some(vec![MprisCore::no_players_packet()]));
        }

        // Album-art payload requests: phone asks with `{"player": ...,
        // "albumArtUrl": ...}` (kdeconnect-android MprisReceiverPlugin.java:
        // 123-132). We honor the request only when the player is known AND
        // the backend resolves the request to a local file (mpriscontrolplugin.
        // cpp:217-253 sendAlbumArt — the staleness check at :233-235 is what
        // prevents arbitrary file reads). Upstream returns silently on
        // failure (mpriscontrolplugin.cpp:222,234,239 — the phone's UI keeps
        // its placeholder); we do the same. See module docs for the wire shape.
        if let Some(album_art_url) = album_art_url {
            return Ok(self
                .handle_album_art_request(device_id, player, album_art_url)
                .await);
        }

        let known_player = !player.is_empty() && self.core.has_player(player);

        let mut responses = Vec::new();

        // Send the player list when asked or when the named player is unknown
        // (mpriscontrolplugin.cpp:266-275).
        if !known_player || wants_player_list {
            responses.push(self.core.player_list_packet());
            if !known_player {
                return Ok(Some(responses));
            }
        }

        // Commands against the live bus.
        if let Some(backend) = self.backend() {
            if let Some(action) = action {
                if let Err(e) = backend.transport(player, action).await {
                    warn!(error = %e, player = ?player, action = %action, event = "mpris_action_failed", "MPRIS action failed");
                }
            }
            if let Some(loop_status) = loop_status {
                if let Err(e) = backend.set_loop_status(player, loop_status).await {
                    warn!(error = %e, player = ?player, event = "mpris_set_loop_failed", "setLoopStatus failed");
                }
            }
            if let Some(shuffle) = shuffle {
                if let Err(e) = backend.set_shuffle(player, shuffle).await {
                    warn!(error = %e, player = ?player, event = "mpris_set_shuffle_failed", "setShuffle failed");
                }
            }
            if let Some(volume) = volume {
                // 0-100 wire int; backend scales to 0.0-1.0
                // (mpriscontrolplugin.cpp:298-301).
                if let Err(e) = backend.set_volume(player, volume).await {
                    warn!(error = %e, player = ?player, event = "mpris_set_volume_failed", "setVolume failed");
                }
            }
            if let Some(offset) = seek_offset {
                // MICROSECONDS, passed through unchanged
                // (mpriscontrolplugin.cpp:303-307).
                if let Err(e) = backend.seek(player, offset).await {
                    warn!(error = %e, player = ?player, event = "mpris_seek_failed", "Seek failed");
                }
            }
            if let Some(position) = set_position {
                // Absolute position in ms (mpriscontrolplugin.cpp:309-314).
                if let Err(e) = backend.set_position(player, position).await {
                    warn!(error = %e, player = ?player, event = "mpris_set_position_failed", "SetPosition failed");
                }
            }
        } else if action.is_some()
            || seek_offset.is_some()
            || set_position.is_some()
            || volume.is_some()
            || loop_status.is_some()
            || shuffle.is_some()
        {
            debug!(
                device_id = %device_id,
                event = "mpris_no_backend",
                "No session MPRIS backend; control command dropped"
            );
        }

        // Information requests (mpriscontrolplugin.cpp:316-358).
        if want_now_playing || want_volume {
            // Fresh state from the bus, falling back to the event-fed cache.
            let state = match self.backend() {
                Some(backend) => backend
                    .player_state(player)
                    .await
                    .or_else(|| self.core.cached_state(player)),
                None => self.core.cached_state(player),
            };
            if let Some(state) = state {
                responses.push(self.core.now_playing_answer(&state, want_volume));
            }
        }

        if responses.is_empty() {
            Ok(None)
        } else {
            Ok(Some(responses))
        }
    }

    /// Whether a session MPRIS backend is wired (control role).
    pub(super) fn is_available(&self) -> bool {
        self.backend.read().map(|b| b.is_some()).unwrap_or(false)
    }
}
