//! Remote Commands plugin
//!
//! Single Responsibility: know the commands a device offers, also while it
//! is away. Running one is a request to the device (the API's).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tracing::{info, warn};

use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
use crate::plugins::plugin::Plugin;
use crate::plugins::tool::{Tool, ToolParameter};
use crate::protocol::types::Packet;
use crate::utils::errors::Result;
use crate::utils::kept_files::KeptFiles;

/// What is kept of a device, for when it is away.
const FILE: &str = "commands.json";

#[derive(Serialize, Deserialize)]
struct Kept {
    commands: HashMap<String, RemoteCommand>,
    can_add_command: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RemoteCommand {
    pub name: String,
    pub command: String,
}

const REQUEST: &str = "kdeconnect.runcommand.request";

pub struct RemoteCommandsPlugin {
    plugin_events: Arc<PluginEventBroadcaster>,
    commands: RwLock<HashMap<String, HashMap<String, RemoteCommand>>>,
    /// Whether the peer will accept a request to ADD a command. Sent
    /// alongside every command list (kdeconnect-kde
    /// plugins/runcommand/runcommandplugin.cpp:164-165) and read before the
    /// list by kde's own consumer
    /// (plugins/remotecommands/remotecommandsplugin.cpp:29-32).
    can_add_command: RwLock<HashMap<String, bool>>,
    kept: Option<KeptFiles>,
}

impl RemoteCommandsPlugin {
    pub fn new(plugin_events: Arc<PluginEventBroadcaster>) -> Self {
        Self {
            plugin_events,
            commands: RwLock::new(HashMap::new()),
            can_add_command: RwLock::new(HashMap::new()),
            kept: None,
        }
    }

    /// Keep the lists below `folder`, and start with those of the last run.
    pub fn with_folder(mut self, folder: std::path::PathBuf) -> Self {
        let kept = KeptFiles::new(folder);
        let mut commands = HashMap::new();
        let mut can_add = HashMap::new();
        for (device_id, _, content) in kept.load() {
            // Without it the device is asked again anyway.
            if let Ok(last) = serde_json::from_slice::<Kept>(&content) {
                commands.insert(device_id.clone(), last.commands);
                can_add.insert(device_id, last.can_add_command);
            }
        }
        self.commands = RwLock::new(commands);
        self.can_add_command = RwLock::new(can_add);
        self.kept = Some(kept);
        self
    }

    pub fn get_commands(&self, device_id: &str) -> Option<HashMap<String, RemoteCommand>> {
        let commands = match self.commands.read() {
            Ok(commands) => commands,
            Err(_) => {
                // A poisoned lock means a writer panicked; the state is
                // not trustworthy, but "no commands" is the same answer
                // as "no list yet", so say which one this is.
                warn!(
                    device_id = %device_id,
                    event = "remotecommands_lock_poisoned",
                    "Remote commands state lock is poisoned; answering as empty"
                );
                return None;
            }
        };
        commands.get(device_id).cloned()
    }

    /// Asks the device to run its command `key`.
    pub fn run_request(&self, key: &str) -> Packet {
        Packet::new(REQUEST.to_string(), serde_json::json!({ "key": key }))
    }

    /// Asks it to open its list of commands on its own screen
    /// (kdeconnect-kde remotecommandsplugin.cpp:60-64).
    pub fn edit_request(&self) -> Packet {
        Packet::new(REQUEST.to_string(), serde_json::json!({ "setup": true }))
    }

    pub fn can_add_command(&self, device_id: &str) -> bool {
        let flags = match self.can_add_command.read() {
            Ok(flags) => flags,
            Err(_) => {
                warn!(
                    device_id = %device_id,
                    event = "remotecommands_lock_poisoned",
                    "Remote commands state lock is poisoned; answering as empty"
                );
                return false;
            }
        };
        flags.get(device_id).copied().unwrap_or(false)
    }
}

#[async_trait::async_trait]
impl Plugin for RemoteCommandsPlugin {
    fn name(&self) -> &str {
        "remotecommands"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.runcommand".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![REQUEST.to_string()]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![Tool {
            name: "get_remotecommands".to_string(),
            description: "Get remote commands from a connected device".to_string(),
            capability: "kdeconnect.runcommand".to_string(),
            endpoint: "/api/v1/devices/{device_id}/remotecommands".to_string(),
            method: "GET".to_string(),
            parameters: vec![ToolParameter {
                name: "device_id".to_string(),
                param_type: "string".to_string(),
                required: true,
                description: "Target device ID".to_string(),
            }],
            available: true,
        }]
    }

    fn on_connected(&self, _device_id: &str) -> Vec<Packet> {
        // Request the command list from the device when connected.
        let payload = serde_json::json!({
            "requestCommandList": true,
        });
        vec![Packet::new(REQUEST.to_string(), payload)]
    }

    async fn forget(&self, device_id: &str) {
        if let Some(kept) = &self.kept {
            kept.forget(device_id);
        }
        match self.commands.write() {
            Ok(mut commands) => {
                commands.remove(device_id);
            }
            Err(_) => report_poisoned_write(device_id, "commands"),
        }
        match self.can_add_command.write() {
            Ok(mut flags) => {
                flags.remove(device_id);
            }
            Err(_) => report_poisoned_write(device_id, "can_add_command"),
        }
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type != "kdeconnect.runcommand" {
            return Ok(None);
        }
        // The phone's command list is only shown here (running one is a
        // request back to the phone): an unusable value is replaced by the
        // default, with a warning (plugins::peer_value).
        use super::peer_value::display;
        let Some(command_list_str) = display(
            device_id,
            &packet.body,
            "commandList",
            serde_json::Value::as_str,
        ) else {
            return Ok(None);
        };

        // Rides along with every list (runcommandplugin.cpp:164-165); kde
        // reads it first (remotecommandsplugin.cpp:29-32).
        let can_add = display(
            device_id,
            &packet.body,
            "canAddCommand",
            serde_json::Value::as_bool,
        )
        .unwrap_or(false);

        // Parse ENTRY BY ENTRY. A whole-map deserialize meant one malformed
        // entry silently dropped every command the peer offered.
        let entries: serde_json::Map<String, serde_json::Value> =
            match serde_json::from_str(command_list_str) {
                Ok(map) => map,
                Err(_) => {
                    // Display-only: reported like any unusable display value
                    // (plugins::peer_value), without serde's text, which
                    // quotes what the peer sent.
                    warn!(
                        device_id = %device_id,
                        key = "commandList",
                        value = "not a JSON object",
                        event = "peer_value_defaulted",
                        "commandList is not a JSON object, keeping the previous list"
                    );
                    return Ok(None);
                }
            };

        let mut commands: HashMap<String, RemoteCommand> = HashMap::new();
        for (key, value) in entries {
            if let Some(command) =
                super::peer_value::display_entry::<RemoteCommand>(device_id, &key, &value)
            {
                commands.insert(key, command);
            }
        }

        info!(
            device_id = %device_id,
            commands = commands.len(),
            can_add_command = can_add,
            event = "remotecommands_list",
            "Received remote command list"
        );

        if let Some(kept) = &self.kept {
            let last = Kept {
                commands: commands.clone(),
                can_add_command: can_add,
            };
            kept.set(device_id, FILE, serde_json::to_vec(&last).ok());
        }
        match self.commands.write() {
            Ok(mut cmds) => {
                cmds.insert(device_id.to_string(), commands.clone());
            }
            Err(_) => report_poisoned_write(device_id, "commands"),
        }
        match self.can_add_command.write() {
            Ok(mut flags) => {
                flags.insert(device_id.to_string(), can_add);
            }
            Err(_) => report_poisoned_write(device_id, "can_add_command"),
        }

        self.plugin_events
            .broadcast(PluginEvent::RemoteCommandsUpdate {
                device_id: device_id.to_string(),
                commands,
            });

        Ok(None)
    }
}

/// A poisoned state lock means a writer panicked; the update the caller
/// was about to make is dropped, so say so.
fn report_poisoned_write(device_id: &str, lock: &'static str) {
    warn!(
        device_id = %device_id,
        lock = lock,
        event = "remotecommands_lock_poisoned",
        "Remote commands state lock is poisoned; this update is dropped"
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::log_capture::{capture_logs, has_event};

    fn setup() -> (RemoteCommandsPlugin, Arc<PluginEventBroadcaster>) {
        let broadcaster = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        (RemoteCommandsPlugin::new(broadcaster.clone()), broadcaster)
    }

    fn runcommand_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.runcommand".to_string(), body)
    }

    /// A poisoned state lock used to read as "this device has no commands"
    /// — the same answer as a device that has not sent a list yet. The two
    /// are not the same, and only the operator can act on it.
    #[test]
    fn test_poisoned_commands_lock_is_reported() {
        let (plugin, _events) = setup();
        let plugin = Arc::new(plugin);
        let poisoned = plugin.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.commands.write().expect("unpoisoned lock");
            panic!("poison the lock");
        })
        .join();

        let lines = capture_logs(|| {
            assert!(
                plugin.get_commands("device1").is_none(),
                "a poisoned lock answers as empty"
            );
        });
        assert!(
            has_event(&lines, "remotecommands_lock_poisoned"),
            "a poisoned lock must be reported: {lines:?}"
        );
    }

    /// The same for the can-add-command flag: a poisoned lock answers
    /// "no", which is the same answer as a device that cannot add
    /// commands.
    #[test]
    fn test_poisoned_can_add_lock_is_reported() {
        let (plugin, _events) = setup();
        let plugin = Arc::new(plugin);
        let poisoned = plugin.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.can_add_command.write().expect("unpoisoned lock");
            panic!("poison the lock");
        })
        .join();

        let lines = capture_logs(|| {
            assert!(
                !plugin.can_add_command("device1"),
                "a poisoned lock answers as empty"
            );
        });
        assert!(
            has_event(&lines, "remotecommands_lock_poisoned"),
            "a poisoned lock must be reported: {lines:?}"
        );
    }

    /// A poisoned lock on the write side used to drop the update
    /// silently: the broadcast announced a list the API never had.
    #[tokio::test]
    async fn test_poisoned_lock_on_update_is_reported() {
        let (plugin, _events) = setup();
        let plugin = Arc::new(plugin);
        let poisoned = plugin.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.commands.write().expect("unpoisoned lock");
            panic!("poison the lock");
        })
        .join();
        let body = serde_json::json!({ "commandList": "{}", "canAddCommand": false });

        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            plugin
                .handle_packet("device1", runcommand_packet(body))
                .await
                .expect("handle_packet");
        })
        .await;
        assert!(
            has_event(&lines, "remotecommands_lock_poisoned"),
            "a dropped update must be reported: {lines:?}"
        );
    }

    /// Loads the upstream-derived fixture literal at
    /// tests/fixtures/upstream-wire/remotecommands/command_list.json (cited
    /// against kdeconnect-kde plugins/runcommand/runcommandplugin.cpp:188-195).
    /// `commandList` is a JSON STRING holding a map of key -> {name, command},
    /// and `canAddCommand` rides along. The fixture is the same wire shape as
    /// runcommand/command_list_populated.json (same packet type, same source).
    #[tokio::test]
    async fn test_command_list_parsed() {
        let (plugin, _) = setup();
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/remotecommands/command_list.json"),
            )
            .expect("remotecommands/command_list.json"),
        )
        .expect("remotecommands/command_list.json parses");
        plugin
            .handle_packet("device1", runcommand_packet(body))
            .await
            .unwrap();

        let commands = plugin
            .get_commands("device1")
            .expect("Value expected to be present");
        assert_eq!(commands.len(), 1);
        assert_eq!(commands["abc"].name, "Lock");
        assert_eq!(commands["abc"].command, "loginctl lock-session");
    }

    /// One malformed entry used to fail the whole HashMap deserialize inside
    /// `if let Ok`, silently dropping every command the peer offered.
    #[tokio::test]
    async fn test_malformed_entry_does_not_drop_the_list() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                runcommand_packet(serde_json::json!({
                    "commandList": "{\"a\":{\"name\":\"Kill\",\"command\":\"pkill x\"},\"b\":{\"name\":\"NoCommandKey\"},\"c\":{\"name\":\"List\",\"command\":\"ls\"}}"
                })),
            )
            .await
            .unwrap();

        let commands = plugin
            .get_commands("device1")
            .expect("Value expected to be present");
        assert_eq!(commands.len(), 2);
        assert!(commands.contains_key("a"));
        assert!(commands.contains_key("c"));
        assert!(!commands.contains_key("b"));
    }

    /// kde reads canAddCommand before the list itself
    /// (plugins/remotecommands/remotecommandsplugin.cpp:29-32).
    #[tokio::test]
    async fn test_can_add_command_read() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                runcommand_packet(serde_json::json!({
                    "commandList": "{}",
                    "canAddCommand": true
                })),
            )
            .await
            .unwrap();
        assert!(plugin.can_add_command("device1"));
    }

    #[tokio::test]
    async fn test_can_add_command_defaults_false() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                runcommand_packet(serde_json::json!({ "commandList": "{}" })),
            )
            .await
            .unwrap();
        assert!(!plugin.can_add_command("device1"));
        assert!(!plugin.can_add_command("never-seen"));
    }

    /// A commandList that is not a JSON object at all is dropped whole,
    /// leaving the previous list alone rather than blanking it.
    #[tokio::test]
    async fn test_non_object_command_list_is_dropped() {
        let (plugin, _) = setup();
        plugin
            .handle_packet(
                "device1",
                runcommand_packet(serde_json::json!({
                    "commandList": "{\"a\":{\"name\":\"Kill\",\"command\":\"pkill x\"}}"
                })),
            )
            .await
            .unwrap();
        plugin
            .handle_packet(
                "device1",
                runcommand_packet(serde_json::json!({ "commandList": "not json at all" })),
            )
            .await
            .unwrap();

        let commands = plugin
            .get_commands("device1")
            .expect("Value expected to be present");
        assert_eq!(commands.len(), 1);
    }

    /// The rust plugin asks for the command list on connect with
    /// `requestCommandList: true` (kdeconnect-kde
    /// plugins/remotecommands/remotecommandsplugin.cpp:37 — the wire fixture
    /// is tests/fixtures/upstream-wire/remotecommands/request_command_list.json).
    #[tokio::test]
    async fn test_on_connected_requests_command_list() {
        let (plugin, _) = setup();
        let packets = plugin.on_connected("device1");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.runcommand.request");
        let expected_body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/remotecommands/request_command_list.json"),
            )
            .expect("remotecommands/request_command_list.json"),
        )
        .expect("remotecommands/request_command_list.json parses");
        assert_eq!(packets[0].body, expected_body);
    }

    #[tokio::test]
    async fn test_the_list_outlasts_the_link_and_the_run_but_not_the_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let plugin = setup().0.with_folder(dir.path().to_path_buf());
        plugin
            .handle_packet(
                "device1",
                runcommand_packet(serde_json::json!({
                    "commandList": "{\"a\":{\"name\":\"Kill\",\"command\":\"pkill x\"}}",
                    "canAddCommand": true
                })),
            )
            .await
            .unwrap();
        plugin.on_disconnected("device1").await;
        assert_eq!(plugin.get_commands("device1").unwrap()["a"].name, "Kill");

        // The files are written in the background.
        let next_run = async |there: bool| loop {
            let plugin = setup().0.with_folder(dir.path().to_path_buf());
            if plugin.get_commands("device1").is_some() == there {
                return plugin;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        let next = next_run(true).await;
        assert_eq!(next.get_commands("device1").unwrap()["a"].name, "Kill");
        assert!(next.can_add_command("device1"));

        next.forget("device1").await;
        assert!(next.get_commands("device1").is_none());
        assert!(!next.can_add_command("device1"));
        next_run(false).await;
    }
}
