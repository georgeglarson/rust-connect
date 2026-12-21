//! Lock plugin
//!
//! Single Responsibility: whether another device is locked, whether this
//! computer is, and locking one from the other. KDE Connect on a computer
//! does this; its phone application does not. Noticing that this computer
//! was locked is `services::own_lock`.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::config::alerts::Occasion;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::desktop_popup::DesktopPopups;
use super::desktop_session::{DesktopSession, Screen};
use super::device_settings::DeviceSettingsStore;
use super::events::{PluginEvent, PluginEventBroadcaster};
use super::plugin::Plugin;

pub const PLUGIN_NAME: &str = "lock";
/// What a device is told, and what it is asked.
pub const STATE: &str = "kdeconnect.lock";
pub const REQUEST: &str = "kdeconnect.lock.request";
/// KDE Connect says how it went before its screen had the time to lock, so
/// its no can be wrong (lockdeviceplugin.cpp:99-102). How long the screen gets.
const LOCKS_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);

pub struct LockPlugin {
    /// Last known lock state per device.
    states: Arc<RwLock<HashMap<String, bool>>>,
    /// This computer's. There is none until [`Self::enable_session_backend`]:
    /// no test may lock the desktop of whoever runs it.
    screen: OnceLock<Arc<dyn Screen>>,
    popups: Arc<DesktopPopups>,
    settings: Arc<DeviceSettingsStore>,
    events: Arc<PluginEventBroadcaster>,
}

impl Default for LockPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LockPlugin {
    pub fn new() -> Self {
        Self {
            states: Arc::default(),
            screen: OnceLock::new(),
            popups: Arc::default(),
            settings: Arc::default(),
            events: Arc::new(PluginEventBroadcaster::new(1, "plugin")),
        }
    }

    pub fn with_events(mut self, events: Arc<PluginEventBroadcaster>) -> Self {
        self.events = events;
        self
    }

    pub fn with_popups(mut self, popups: Arc<DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }

    pub fn with_device_settings(mut self, settings: Arc<DeviceSettingsStore>) -> Self {
        self.settings = settings;
        self
    }

    /// Called from the production entry point only.
    pub fn enable_session_backend(&self) {
        self.use_screen(Arc::new(DesktopSession::default()));
    }

    pub(crate) fn use_screen(&self, screen: Arc<dyn Screen>) {
        let _ = self.screen.set(screen);
    }

    /// Whether this computer is locked.
    pub(crate) async fn own(&self) -> bool {
        match self.screen.get() {
            Some(screen) => screen.locked().await,
            None => false,
        }
    }

    /// What tells a device whether this computer is locked
    /// (lockdeviceplugin.cpp:114-118).
    pub(crate) fn own_packet(locked: bool) -> Packet {
        let body = serde_json::json!({ "isLocked": locked });
        Packet::new(STATE.to_string(), body)
    }

    /// The PEER's last reported lock state (not ours).
    pub async fn is_locked(&self, device_id: &str) -> Option<bool> {
        self.states.read().await.get(device_id).copied()
    }

    async fn is_now(&self, device_id: &str, locked: bool) {
        let mut states = self.states.write().await;
        if states.insert(device_id.to_string(), locked) != Some(locked) {
            info!(device_id = %device_id, is_locked = locked, event = "lock_update", "A device was locked or unlocked");
            self.events.broadcast(PluginEvent::LockUpdate {
                device_id: device_id.to_string(),
                is_locked: locked,
            });
        }
    }

    /// How it went is for who asked: a popup, as upstream
    /// (lockdeviceplugin.cpp:82-95).
    async fn tell_result(popups: &Arc<DesktopPopups>, device_id: &str, locked: bool) {
        if locked {
            info!(device_id = %device_id, event = "remote_lock_result", "Remote lock succeeded");
        } else {
            warn!(device_id = %device_id, event = "remote_lock_result", "Remote lock FAILED on the peer");
        }
        let body = if locked {
            tr!("It is locked now.")
        } else {
            tr!("It could not be locked.")
        };
        let summary = |name: &str| name.to_string();
        popups.show(device_id, Occasion::Lock, summary, body).await;
    }

    /// The device says that it did not lock. That stands unless it says soon
    /// that it is locked.
    fn tell_failure_later(&self, device_id: &str) {
        let (states, popups) = (self.states.clone(), self.popups.clone());
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(LOCKS_WITHIN).await;
            let locked = states.read().await.get(&device_id) == Some(&true);
            Self::tell_result(&popups, &device_id, locked).await;
        });
    }

    /// The device wants this computer locked, or unlocked. Upstream locks and
    /// unlocks for any paired device; here unlocking is asked for first.
    async fn set_own(&self, device_id: &str, lock: bool) -> Vec<Packet> {
        let mut replies = Vec::new();
        if lock {
            let locked = match self.screen.get() {
                Some(screen) => screen.lock().await,
                None => false,
            };
            if locked {
                info!(device_id = %device_id, event = "locked_for_a_device", "Locked this computer for a device");
            } else {
                warn!(device_id = %device_id, event = "lock_failed", "A device asked to lock this computer, and nothing here locks it");
            }
            let result = serde_json::json!({ "lockResult": locked });
            replies.push(Packet::new(STATE.to_string(), result));
        } else if !self.settings.get(device_id).unlock_computer {
            warn!(device_id = %device_id, event = "unlock_refused", "A device asked to unlock this computer, which its settings do not allow");
        } else if let Some(screen) = self.screen.get() {
            let unlocked = screen.unlock().await;
            warn!(device_id = %device_id, unlocked, event = "unlocked_for_a_device", "A device asked to unlock this computer");
        }
        replies.push(Self::own_packet(self.own().await));
        replies
    }
}

#[async_trait::async_trait]
impl Plugin for LockPlugin {
    /// B4 (2026-09-02 audit): a device's last lock state must not outlive
    /// its connection or its pairing.
    async fn on_disconnected(&self, device_id: &str) {
        self.states.write().await.remove(device_id);
    }

    /// As upstream (lockdeviceplugin.cpp:120-124).
    fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
        let body = serde_json::json!({ "requestLocked": null });
        vec![Packet::new(REQUEST.to_string(), body)]
    }

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![STATE.to_string(), REQUEST.to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![STATE.to_string(), REQUEST.to_string()]
    }

    /// Either packet may carry any of the fields (lockdeviceplugin.cpp:65-111).
    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        // isLocked and lockResult only report the device's state, so an
        // unusable one is replaced by the default (absent), with a warning;
        // setLocked is a command, so an unusable one refuses the packet
        // (plugins::peer_value).
        use super::peer_value::{action, display};
        use serde_json::Value;
        let set_locked = action(device_id, &packet.body, "setLocked", Value::as_bool)?;
        let is_locked = display(device_id, &packet.body, "isLocked", Value::as_bool);
        let lock_result = display(device_id, &packet.body, "lockResult", Value::as_bool);

        if let Some(is_locked) = is_locked {
            self.is_now(device_id, is_locked).await;
        }
        match lock_result {
            Some(true) => Self::tell_result(&self.popups, device_id, true).await,
            Some(false) => self.tell_failure_later(device_id),
            None => {}
        }
        let mut replies = Vec::new();
        if let Some(lock) = set_locked {
            replies = self.set_own(device_id, lock).await;
        } else if packet.body.get("requestLocked").is_some() {
            replies.push(Self::own_packet(self.own().await));
        }
        Ok((!replies.is_empty()).then_some(replies))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    /// B4 (2026-09-02 audit): the plugin had no disconnect handler, so a
    /// device's last lock state outlived its connection and its pairing.
    #[tokio::test]
    async fn test_on_disconnected_forgets_the_device_state() {
        let plugin = LockPlugin::new();
        plugin
            .handle_packet(
                "phone1",
                Packet::new(
                    "kdeconnect.lock".to_string(),
                    serde_json::json!({ "isLocked": true }),
                ),
            )
            .await
            .expect("handle");
        assert_eq!(plugin.is_locked("phone1").await, Some(true));
        plugin.on_disconnected("phone1").await;
        assert_eq!(plugin.is_locked("phone1").await, None);
    }

    #[tokio::test]
    async fn test_lock_plugin_name() {
        let plugin = LockPlugin::new();
        assert_eq!(plugin.name(), "lock");
    }

    #[tokio::test]
    async fn test_lock_capabilities() {
        let plugin = LockPlugin::new();
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.lock".to_string()));
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.lock.request".to_string()));
        assert!(plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.lock".to_string()));
    }

    #[tokio::test]
    async fn test_request_answers_with_our_state_not_the_peers_echo() {
        // The subtler half of vk #1018. sendState sends m_localLocked
        // (lockdeviceplugin.cpp:116) — OUR state. The old reply used the
        // peer's last reported value, echoing their own number back at them,
        // which reads as correct in a one-device test and is wrong on the wire.
        let plugin = LockPlugin::new();
        plugin
            .handle_packet(
                "device1",
                Packet::new(
                    "kdeconnect.lock".to_string(),
                    serde_json::json!({"isLocked": true}),
                ),
            )
            .await
            .expect("handle");
        assert_eq!(
            plugin.is_locked("device1").await,
            Some(true),
            "peer state stored"
        );

        let reply = plugin
            .handle_packet(
                "device1",
                Packet::new(
                    "kdeconnect.lock.request".to_string(),
                    serde_json::json!({"requestLocked": serde_json::Value::Null}),
                ),
            )
            .await
            .expect("handle")
            .expect("a requestLocked must be answered");
        assert_eq!(
            reply[0].body["isLocked"], false,
            "must report OUR state (no lock backend => false), not the peer's true"
        );
    }

    #[tokio::test]
    async fn test_set_locked_is_answered_honestly_not_silently() {
        // We have no session-lock backend. Upstream's setLocked path expects a
        // lockResult (lockdeviceplugin.cpp:98-107); silence would leave the
        // peer waiting on a reply its own code handles.
        let plugin = LockPlugin::new();
        let reply = plugin
            .handle_packet(
                "device1",
                Packet::new(
                    "kdeconnect.lock.request".to_string(),
                    serde_json::json!({"setLocked": true}),
                ),
            )
            .await
            .expect("handle")
            .expect("setLocked must be answered");
        assert_eq!(reply[0].body["lockResult"], false, "we cannot lock; say so");
        assert_eq!(
            reply[1].body["isLocked"], false,
            "and follow with state, as kde does"
        );
    }

    #[tokio::test]
    async fn test_lock_result_from_peer_is_accepted_without_a_reply() {
        let plugin = LockPlugin::new();
        let out = plugin
            .handle_packet(
                "device1",
                Packet::new(
                    "kdeconnect.lock".to_string(),
                    serde_json::json!({"lockResult": true}),
                ),
            )
            .await
            .expect("handle");
        assert!(out.is_none(), "a result is terminal, not a question");
    }

    /// Was a DEFECT PIN (vk #1018): this plugin read a `locked` field no
    /// upstream emits, so the upstream shape parsed as `false`. Inverted on
    /// 2026-08-25 when the contract rewrite landed, exactly as the pin said to.
    #[tokio::test]
    async fn test_upstream_lock_state_shape_parses() {
        let plugin = LockPlugin::new();
        assert_eq!(plugin.is_locked("device1").await, None);

        // Upstream wire literal: tests/fixtures/upstream-wire/lock/lock_state.json
        let fixture: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/lock/lock_state.json"),
            )
            .expect("lock/lock_state.json"),
        )
        .expect("lock/lock_state.json parses");
        assert_eq!(fixture["isLocked"], true, "fixture is the upstream shape");

        let packet = Packet::new("kdeconnect.lock".to_string(), fixture);
        plugin
            .handle_packet("device1", packet)
            .await
            .expect("handle");
        // Upstream said isLocked=true, and we now read it.
        assert_eq!(plugin.is_locked("device1").await, Some(true));
    }

    /// Was a DEFECT PIN (vk #1018): the reply body field was ours (`locked`),
    /// not upstream's `isLocked`. Inverted on 2026-08-25 with the rewrite.
    #[tokio::test]
    async fn test_lock_request_reply_uses_the_upstream_field() {
        let plugin = LockPlugin::new();

        let request_body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/lock/lock_request.json"),
            )
            .expect("lock/lock_request.json"),
        )
        .expect("lock/lock_request.json parses");
        assert!(
            request_body.get("requestLocked").is_some(),
            "fixture is the upstream query shape"
        );

        let request = Packet::new("kdeconnect.lock.request".to_string(), request_body);
        let reply = plugin
            .handle_packet("device1", request)
            .await
            .expect("handle")
            .expect("a lock.request must be answered");
        assert_eq!(reply.len(), 1);
        assert_eq!(reply[0].packet_type, "kdeconnect.lock");
        let body = reply[0].body.as_object().expect("reply body is an object");
        assert!(
            body.contains_key("isLocked"),
            "reply must use upstream's field (lockdeviceplugin.cpp:116)"
        );
        assert!(!body.contains_key("locked"), "the divergent field is gone");
    }

    #[tokio::test]
    async fn test_handle_lock_missing_locked_field() {
        let plugin = LockPlugin::new();
        let packet = Packet::new(
            "kdeconnect.lock".to_string(),
            serde_json::json!({ "deviceId": "phone" }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
    }

    /// PR #40 review (coderabbit): the B4 handler used `try_write` and
    /// silently skipped the removal while a reader held `states`
    /// (`handle_packet` / `is_locked`), leaving stale lock state after
    /// disconnect. The trait is async now — await the write lock instead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_disconnected_waits_for_readers_instead_of_skipping_removal() {
        let plugin = Arc::new(LockPlugin::new());
        plugin
            .handle_packet(
                "phone1",
                Packet::new(
                    "kdeconnect.lock".to_string(),
                    serde_json::json!({ "isLocked": true }),
                ),
            )
            .await
            .expect("handle");
        assert_eq!(plugin.is_locked("phone1").await, Some(true));

        let held = plugin.states.read().await;
        let p = plugin.clone();
        let task = tokio::spawn(async move { p.on_disconnected("phone1").await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !task.is_finished(),
            "on_disconnected must wait for the reader, not skip the removal"
        );
        drop(held);
        task.await
            .expect("on_disconnected completes once the reader releases");
        assert_eq!(plugin.is_locked("phone1").await, None);
    }

    /// Locked or not, and whether it does as it is told.
    struct Fake(std::sync::atomic::AtomicBool, bool);

    #[async_trait::async_trait]
    impl Screen for Fake {
        async fn locked(&self) -> bool {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
        async fn lock(&self) -> bool {
            if self.1 {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.locked().await
        }
        async fn unlock(&self) -> bool {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    async fn with_screen(obeys: bool) -> (LockPlugin, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let settings = DeviceSettingsStore::new(dir.path().join("settings.json"));
        let plugin = LockPlugin::new().with_device_settings(Arc::new(settings));
        plugin.use_screen(Arc::new(Fake(false.into(), obeys)));
        (plugin, dir)
    }

    async fn asked(plugin: &LockPlugin, body: serde_json::Value) -> Vec<serde_json::Value> {
        let packet = Packet::new(REQUEST.to_string(), body);
        let replies = plugin.handle_packet("laptop", packet).await.unwrap();
        let replies = replies.unwrap_or_default().into_iter();
        replies
            .map(|reply| {
                assert_eq!(reply.packet_type, STATE);
                reply.body
            })
            .collect()
    }

    #[tokio::test]
    async fn a_device_locks_this_computer_and_unlocks_it_only_if_it_may() {
        use serde_json::json;
        let (plugin, _dir) = with_screen(true).await;
        let locked = |is: bool| json!({ "isLocked": is });
        let done = [json!({ "lockResult": true }), locked(true)];
        assert_eq!(asked(&plugin, json!({ "setLocked": true })).await, done);
        let unlock = || json!({ "setLocked": false });
        assert_eq!(asked(&plugin, unlock()).await, [locked(true)]);
        let ask = || json!({ "requestLocked": null });
        assert_eq!(asked(&plugin, ask()).await, [locked(true)]);

        let may = plugin
            .settings
            .change("laptop", |s| s.unlock_computer = true);
        may.await.unwrap();
        assert_eq!(asked(&plugin, unlock()).await, [locked(false)]);
        assert_eq!(asked(&plugin, ask()).await, [locked(false)]);

        let (plugin, _dir) = with_screen(false).await;
        let failed = [json!({ "lockResult": false }), locked(false)];
        assert_eq!(asked(&plugin, json!({ "setLocked": true })).await, failed);
    }

    /// What KDE Connect sends when it does lock.
    #[tokio::test(start_paused = true)]
    async fn a_no_is_not_believed_when_it_locks_after_all() {
        use crate::plugins::desktop_popup::registry_with;
        let plugin = LockPlugin::new();
        plugin
            .popups
            .enable(registry_with("laptop", "My laptop").await);
        for body in [
            serde_json::json!({ "lockResult": false }),
            serde_json::json!({ "isLocked": false }),
            serde_json::json!({ "isLocked": true }),
        ] {
            assert!(asked(&plugin, body).await.is_empty());
        }
        tokio::time::sleep(LOCKS_WITHIN * 2).await;
        let shown = plugin.popups.shown.lock().unwrap().clone();
        let says = ("My laptop".to_string(), "It is locked now.".to_string());
        assert_eq!(shown, [says]);
    }

    #[tokio::test(start_paused = true)]
    async fn how_it_went_pops_up_and_a_change_is_told_once() {
        use crate::plugins::desktop_popup::registry_with;
        let events = Arc::new(PluginEventBroadcaster::new(8, "plugin"));
        let mut told = events.subscribe();
        let plugin = LockPlugin::new().with_events(events);
        let devices = registry_with("laptop", "My laptop").await;
        plugin.popups.enable(devices);
        assert!(plugin.on_connected("laptop")[0]
            .body
            .get("requestLocked")
            .is_some());
        for body in [
            serde_json::json!({ "lockResult": true }),
            serde_json::json!({ "isLocked": true }),
            serde_json::json!({ "isLocked": true }),
            serde_json::json!({ "isLocked": false }),
            serde_json::json!({ "lockResult": false }),
        ] {
            assert!(asked(&plugin, body).await.is_empty());
        }
        tokio::time::sleep(LOCKS_WITHIN * 2).await;
        let shown = plugin.popups.shown.lock().unwrap().clone();
        let says = |body: &str| ("My laptop".to_string(), body.to_string());
        let expected = [says("It is locked now."), says("It could not be locked.")];
        assert_eq!(shown, expected);
        for expected in [true, false] {
            let Ok(PluginEvent::LockUpdate { is_locked, .. }) = told.try_recv() else {
                panic!("told");
            };
            assert_eq!(is_locked, expected);
        }
        assert!(told.try_recv().is_err());
    }
}
