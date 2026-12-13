//! Runcommand plugin
//!
//! Single Responsibility: Advertise this machine's command list to paired
//! devices and execute allowlisted commands they request.
//!
//! Wire shapes (upstream-verified):
//! - Outgoing `kdeconnect.runcommand` — the command-list advertisement. Body:
//!   `commandList`, a JSON-ENCODED STRING of `{key: {"name": ..., "command": ...}}`
//!   (kdeconnect-kde plugins/runcommand/runcommandplugin.cpp:161-168 sends the
//!   config string verbatim; kdeconnect-android
//!   src/main/java/org/kde/kdeconnect/plugins/runcommand/RunCommandPlugin.java:155
//!   parses it with `new JSONObject(np.getString("commandList"))`), plus
//!   `canAddCommand` boolean (runcommandplugin.cpp:165; RunCommandPlugin.java:197).
//!   kdeconnect-kde sends it on connect (runcommandplugin.cpp:156-159).
//! - Incoming `kdeconnect.runcommand.request` — body is EITHER
//!   `{"requestCommandList": true}` (RunCommandPlugin.java:250-254; answered
//!   with the advertisement, runcommandplugin.cpp:52-55) OR `{"key": "<key>"}`
//!   (RunCommandPlugin.java:242-248; executed if configured,
//!   runcommandplugin.cpp:57-58, 70-103), OR `{"stop": true}`, which ends
//!   the commands this device started (upstream ends everyone's), OR
//!   `{"setup": true}` (RunCommandPlugin.java:260-270), the phone's "add a
//!   command" button, which opens the editor here: the web page at the
//!   device's commands. Without the web page `canAddCommand` is false and the
//!   phone shows no such button.
//! - Outgoing `kdeconnect.runcommand.output` — how a run goes, each packet
//!   with the run's `id`: `commandStarted` + `command`, then
//!   `commandOutput` + `stdout`/`stderr` (lists of lines), then
//!   `commandFinished` + `success`/`exitCode` (runcommandplugin.cpp:105-154;
//!   RunCommandPlugin.kt `onPacketReceived` shows them under the commands).
//! - Execution runs the configured command via `/bin/sh -c <command>` exactly
//!   like upstream (runcommandplugin.cpp:34-37, 102).
//!
//! The commands are defined on this computer, as in kdeconnect-kde; the phone
//! only starts them. Those of one device are kept with its settings
//! (src/plugins/device_settings.rs) and can be changed at any time; the
//! device is sent the new list. `[[runcommand.commands]]` entries in the
//! config file are for every device and are read at boot. A device with
//! neither has every request refused.
//!
//! A command finds the device that started it in `RUST_CONNECT_DEVICE_ID`,
//! `RUST_CONNECT_DEVICE_NAME` and `RUST_CONNECT_DEVICE_TYPE`, and is ended
//! when that device is unpaired, both as in GSConnect
//! (src/service/device.js `launchProcess`, `_setPaired`).
//!
//! Module layout:
//! - `mod.rs` (this file): the command-list advertisement and the
//!   allowlist it advertises from.
//! - `executor.rs`: running an allowlisted command and recording what it
//!   did.

mod executor;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock as StdRwLock};

use tracing::{debug, info, warn};

use crate::config::settings::RuncommandConfig;
use crate::protocol::types::Packet;
use crate::services::web_page::WebPage;
use crate::utils::errors::Result;

use super::device_settings::{CommandEntry, DeviceSettingsStore};
use super::plugin::Plugin;
use super::share::{UrlOpener, XdgOpenUrlOpener};

use executor::{CommandExecutor, Progress, Run, StartedBy};

/// A command a device may run here.
#[derive(Debug, Clone, PartialEq)]
pub struct Offered {
    pub entry: CommandEntry,
    /// From the config file, for every device.
    pub shared: bool,
}

#[derive(Clone)]
pub struct RuncommandPlugin {
    /// Where the commands of one device are.
    device_settings: Arc<DeviceSettingsStore>,
    /// key -> entry, for every device: `AppSettings.runcommand.commands`,
    /// set at boot via `register_from_config`.
    global_commands: Arc<StdRwLock<BTreeMap<String, CommandEntry>>>,
    /// Runs the commands and keeps their outcomes.
    executor: CommandExecutor,
    /// Where a run's output goes back to the phone.
    connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    /// Who the device is, for the commands it starts.
    registry: Option<Arc<crate::device::DeviceRegistry>>,
    /// The web page, unless it is turned off.
    editor: Option<Arc<WebPage>>,
    opener: Arc<dyn UrlOpener>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ExecutedCommand {
    pub device_id: String,
    pub key: String,
    pub command: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Default for RuncommandPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl RuncommandPlugin {
    pub fn new() -> Self {
        Self {
            device_settings: Arc::default(),
            global_commands: Arc::default(),
            executor: CommandExecutor::default(),
            connection_manager: None,
            registry: None,
            editor: None,
            opener: Arc::new(XdgOpenUrlOpener),
        }
    }

    pub fn with_connection_manager(
        mut self,
        connection_manager: Arc<crate::protocol::ConnectionManager>,
    ) -> Self {
        self.connection_manager = Some(connection_manager);
        self
    }

    pub fn with_device_settings(mut self, device_settings: Arc<DeviceSettingsStore>) -> Self {
        self.device_settings = device_settings;
        self
    }

    pub fn with_registry(mut self, registry: Arc<crate::device::DeviceRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// `page`: the web page, or `None` when there is none.
    pub fn with_editor(mut self, page: Option<Arc<WebPage>>) -> Self {
        self.editor = page;
        self
    }

    #[cfg(test)]
    fn with_opener(mut self, opener: Arc<dyn UrlOpener>) -> Self {
        self.opener = opener;
        self
    }

    async fn started_by(&self, device_id: &str) -> StartedBy {
        let device = match &self.registry {
            Some(registry) => registry.get(&device_id.to_string()).await.ok(),
            None => None,
        };
        StartedBy {
            id: device_id.to_string(),
            name: device.as_ref().map(|d| d.name.clone()),
            device_type: device.map(|d| d.device_type.as_str().to_string()),
        }
    }

    /// Run a command and tell the phone how it goes.
    async fn run(self, run: Run, device_id: String, key: String, command: String) {
        let (report, mut progress) = tokio::sync::mpsc::unbounded_channel();
        let send = async {
            while let Some((id, progress)) = progress.recv().await {
                let Some(cm) = &self.connection_manager else {
                    continue;
                };
                let packet = output_packet(id, progress);
                if let Err(e) = cm.send_packet_from(PLUGIN_NAME, &device_id, &packet).await {
                    debug!(
                        device_id = %device_id,
                        error = %e,
                        event = "runcommand_output_not_sent",
                        "Could not tell the phone how its command goes"
                    );
                }
            }
        };
        // The run keeps its place until the phone has been told everything,
        // so a slow phone cannot pile up reports either.
        let device = self.started_by(&device_id).await;
        let execute = self.executor.execute(&run, &device, &key, &command, report);
        tokio::join!(execute, send);
    }

    #[cfg(test)]
    async fn allow_command(&self, device_id: &str, key: &str, name: &str, command: &str) {
        let entry = CommandEntry {
            name: name.to_string(),
            command: command.to_string(),
        };
        self.device_settings
            .change(device_id, |settings| {
                settings.commands.insert(key.to_string(), entry);
            })
            .await
            .expect("saved");
    }

    /// Populate the desktop-global allowlist from `RuncommandConfig`
    /// (deserialized from `[[runcommand.commands]]` entries in the config
    /// file). Called once at boot. It REPLACES the global set atomically.
    ///
    /// Validation: entries with empty `key`, `name`, or `command` are
    /// skipped and `warn!`-ed (daemon boot must not fail on a bad row);
    /// the first entry for any given key wins, later duplicates of the
    /// same key are skipped and `warn!`-ed so the advertised JSON object
    /// never carries duplicate-key entries that phones parse.
    /// A command of the device's own with the same key takes precedence.
    pub fn register_from_config(&self, cfg: &RuncommandConfig) {
        // Poison-tolerant like lookup/command_list_json: a poisoned lock
        // must not silently skip registration (sourcery, PR #23).
        let mut global = self
            .global_commands
            .write()
            .unwrap_or_else(|e| e.into_inner());
        global.clear();
        for entry in &cfg.commands {
            if entry.key.is_empty() || entry.name.is_empty() || entry.command.is_empty() {
                warn!(
                    key = %entry.key,
                    name = %entry.name,
                    event = "runcommand_config_invalid_entry",
                    "Skipping runcommand config entry with empty key/name/command"
                );
                continue;
            }
            if global.contains_key(&entry.key) {
                warn!(
                    key = %entry.key,
                    event = "runcommand_config_duplicate_key",
                    "Skipping duplicate runcommand config entry; first wins"
                );
                continue;
            }
            global.insert(
                entry.key.clone(),
                CommandEntry {
                    name: entry.name.clone(),
                    command: entry.command.clone(),
                },
            );
        }
    }

    pub fn executed_commands(&self) -> Vec<ExecutedCommand> {
        self.executor.executed_commands()
    }

    #[cfg(test)]
    pub async fn wait_for_commands(&self, expected_count: usize, timeout_ms: u64) {
        self.executor
            .wait_for_commands(expected_count, timeout_ms)
            .await;
    }

    /// What the device may run here, by key: its own commands, and those for
    /// every device. Every key the device is told of is one it can run.
    /// None at all while the device's settings cannot be read: one of its own
    /// may stand in the place of one for every device.
    pub fn commands_for(&self, device_id: &str) -> BTreeMap<String, Offered> {
        let Some(settings) = self.device_settings.known(device_id) else {
            return BTreeMap::new();
        };
        let global = self
            .global_commands
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let offer =
            |shared| move |(key, entry): (String, CommandEntry)| (key, Offered { entry, shared });
        let mut commands: BTreeMap<_, _> = global.into_iter().map(offer(true)).collect();
        commands.extend(settings.commands.into_iter().map(offer(false)));
        commands
    }

    /// The one of [`Self::commands_for`] with this key.
    fn command_for(&self, device_id: &str, key: &str) -> Option<CommandEntry> {
        let mut settings = self.device_settings.known(device_id)?;
        let global = self
            .global_commands
            .read()
            .unwrap_or_else(|e| e.into_inner());
        settings
            .commands
            .remove(key)
            .or_else(|| global.get(key).cloned())
    }

    /// Build the command-list advertisement packet for a device.
    ///
    /// `commandList` is a JSON-ENCODED STRING of `{key: {"name": ...,
    /// "command": ...}}` (kdeconnect-kde runcommandplugin.cpp:163-164 sends
    /// the config string; Android parses it as a string,
    /// RunCommandPlugin.java:155).
    pub fn command_list_packet(&self, device_id: &str) -> Packet {
        let commands: BTreeMap<_, _> = self
            .commands_for(device_id)
            .into_iter()
            .map(|(key, offered)| (key, offered.entry))
            .collect();
        Packet::new(
            "kdeconnect.runcommand".to_string(),
            serde_json::json!({
                "commandList": serde_json::to_string(&commands).unwrap_or_else(|_| "{}".to_string()),
                "canAddCommand": self.editor.is_some(),
            }),
        )
    }

    /// Tell a device that is connected what it may run now.
    pub async fn send_command_list(&self, device_id: &str) {
        let Some(cm) = &self.connection_manager else {
            return;
        };
        let id = device_id.to_string();
        let packet = self.command_list_packet(device_id);
        if let Err(e) = cm.send_packet_from(PLUGIN_NAME, &id, &packet).await {
            debug!(
                device_id = %device_id,
                error = %e,
                event = "runcommand_list_not_sent",
                "The device gets its new command list when it connects"
            );
        }
    }

    /// End what a device started that was unpaired. It may be paired again
    /// by now.
    pub fn end_for(&self, device_id: &str) {
        if self.executor.devices().contains(device_id) {
            info!(
                device_id = %device_id,
                event = "runcommand_ended_unpaired",
                "Ending the commands of a device that was unpaired"
            );
            self.executor.end_all(device_id);
        }
    }

    /// [`Self::end_for`] each device that is not paired.
    pub async fn end_for_unpaired(&self, pairing: &crate::protocol::pairing::PairingHandler) {
        for device_id in self.executor.devices() {
            if !pairing.is_paired(&device_id).await {
                self.end_for(&device_id);
            }
        }
    }

    async fn open_editor(&self, device_id: &str) {
        let Some(page) = &self.editor else {
            return;
        };
        // An id is letters, digits, `-` and `_`: nothing to escape.
        let address = page.address(&format!("commands={device_id}"));
        self.opener.open(&address).await;
    }
}

/// What GSConnect has on its list from the start
/// (org.gnome.Shell.Extensions.GSConnect.gschema.xml, `command-list`), for
/// any desktop. Here they are offered, and none is there unasked.
pub fn ready_made() -> Vec<CommandEntry> {
    [
        // The session is named: the daemon is in none.
        (
            "Lock",
            "loginctl lock-session \"$(loginctl show-user \"$(id -u)\" --value -p Display)\"",
        ),
        ("Restart", "systemctl reboot"),
        // GNOME, then Plasma, then any other: that one ends at once, with
        // nothing to save asked for.
        (
            "Log Out",
            "gnome-session-quit --logout --no-prompt \
             || busctl --user call org.kde.Shutdown /Shutdown org.kde.Shutdown logout \
             || loginctl terminate-session \"$(loginctl show-user \"$(id -u)\" --value -p Display)\"",
        ),
        ("Power Off", "systemctl poweroff"),
        ("Suspend", "systemctl suspend"),
    ]
    .map(|(name, command)| CommandEntry {
        name: name.to_string(),
        command: command.to_string(),
    })
    .into()
}

const PLUGIN_NAME: &str = "runcommand";

fn output_packet(id: u32, progress: Progress) -> Packet {
    let mut body = match progress {
        Progress::Started { command } => {
            serde_json::json!({ "commandStarted": true, "command": command })
        }
        Progress::Output { lines, is_error } => {
            let (stdout, stderr) = if is_error {
                (vec![], lines)
            } else {
                (lines, vec![])
            };
            serde_json::json!({ "commandOutput": true, "stdout": stdout, "stderr": stderr })
        }
        Progress::Finished { success, exit_code } => {
            serde_json::json!({ "commandFinished": true, "success": success, "exitCode": exit_code })
        }
    };
    body["id"] = id.into();
    Packet::new("kdeconnect.runcommand.output".to_string(), body)
}

#[async_trait::async_trait]
impl Plugin for RuncommandPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        // kdeconnect-kde kdeconnect_runcommand.json X-KdeConnect-SupportedPacketType
        vec!["kdeconnect.runcommand.request".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // kdeconnect-kde kdeconnect_runcommand.json X-KdeConnect-OutgoingPacketType
        vec![
            "kdeconnect.runcommand".to_string(),
            "kdeconnect.runcommand.output".to_string(),
        ]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        // kdeconnect-kde sends the command list on connect
        // (runcommandplugin.cpp:156-159 connected() -> sendConfig()).
        vec![self.command_list_packet(device_id)]
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        let body = &packet.body;

        // Flow 1: phone asks for our command list (RunCommandPlugin.java:250-254;
        // kdeconnect-kde answers with sendConfig, runcommandplugin.cpp:52-55).
        // Both drive an action (a reply, a command run): an unusable one
        // refuses the packet (plugins::peer_value).
        use super::peer_value::action as read;
        let request_list = read(
            device_id,
            body,
            "requestCommandList",
            serde_json::Value::as_bool,
        )?
        .unwrap_or(false);
        let key = read(device_id, body, "key", serde_json::Value::as_str)?;
        if request_list {
            debug!(
                device_id = %device_id,
                event = "runcommand_list_requested",
                "Device requested the command list"
            );
            return Ok(Some(vec![self.command_list_packet(device_id)]));
        }

        // Flow 2: phone asks to run a command by key (RunCommandPlugin.java:242-248).
        if let Some(key) = key {
            let entry = match self.command_for(device_id, key) {
                Some(entry) => entry,
                None => {
                    // Default posture: nothing is allowlisted, so every
                    // request lands here (runcommandplugin.cpp:82-84 logs the
                    // same "not a configured command" case upstream).
                    warn!(
                        device_id = %device_id,
                        key = ?key,
                        event = "runcommand_blocked",
                        "Command key is not in the allowlist"
                    );
                    return Ok(None);
                }
            };

            let Some(run) = self.executor.admit(device_id) else {
                warn!(
                    device_id = %device_id,
                    key = ?key,
                    event = "runcommand_too_many",
                    "Too many commands are running already; not starting another"
                );
                return Ok(None);
            };
            // It may have been unpaired since it asked. Looked at with the
            // run let in: unpaired after this, the run is ended.
            if let Some(cm) = &self.connection_manager {
                if !cm.is_paired(device_id).await {
                    warn!(
                        device_id = %device_id,
                        key = ?key,
                        event = "runcommand_unpaired",
                        "Not starting a command for a device that was unpaired"
                    );
                    return Ok(None);
                }
            }
            tokio::spawn(self.clone().run(
                run,
                device_id.to_string(),
                key.to_string(),
                entry.command,
            ));
            return Ok(None);
        }

        if read(device_id, body, "stop", serde_json::Value::as_bool)?.unwrap_or(false) {
            self.executor.stop_all(device_id);
            return Ok(None);
        }

        if read(device_id, body, "setup", serde_json::Value::as_bool)?.unwrap_or(false) {
            self.open_editor(device_id).await;
            return Ok(None);
        }

        debug!(
            device_id = %device_id,
            event = "runcommand_request_ignored",
            "runcommand.request without a key, a list request, a stop or a setup ignored"
        );
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::executor::{MAX_EXECUTED_RECORDS, MAX_OUTPUT_SIZE};
    use super::*;
    use crate::config::settings::{RuncommandCommand, RuncommandConfig};

    fn request_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.runcommand.request".to_string(), body)
    }

    #[tokio::test]
    async fn test_runcommand_plugin_name() {
        let plugin = RuncommandPlugin::new();
        assert_eq!(plugin.name(), "runcommand");
    }

    #[tokio::test]
    async fn test_runcommand_capabilities() {
        // Matches kdeconnect-kde kdeconnect_runcommand.json.
        let plugin = RuncommandPlugin::new();
        assert_eq!(
            plugin.incoming_capabilities(),
            vec!["kdeconnect.runcommand.request".to_string()]
        );
        assert_eq!(
            plugin.outgoing_capabilities(),
            ["kdeconnect.runcommand", "kdeconnect.runcommand.output"]
        );
    }

    /// Fixture: tests/fixtures/upstream-wire/runcommand/command_list_empty.json
    ///   kdeconnect-kde@f5ed3ed8 plugins/runcommand/runcommandplugin.cpp:188-195
    #[tokio::test]
    async fn test_advertisement_wire_shape_empty_allowlist() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/runcommand/command_list_empty.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read runcommand empty fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = RuncommandPlugin::new();
        let packet = plugin.command_list_packet("device1");
        assert_eq!(packet.packet_type, "kdeconnect.runcommand");
        assert_eq!(packet.body["commandList"], upstream_body["commandList"]);
        // Without the web page there is no editor for the phone to open.
        assert_eq!(packet.body["canAddCommand"], false);
        let plugin = plugin.with_editor(Some(crate::services::web_page::for_tests()));
        assert_eq!(plugin.command_list_packet("device1").body, upstream_body);
    }

    /// Fixture: tests/fixtures/upstream-wire/runcommand/command_list_populated.json
    ///   The commandList string is JSON; Android parses via
    ///   RunCommandPlugin.java:140 (`new JSONObject(np.getString("commandList"))`).
    #[tokio::test]
    async fn test_advertisement_wire_shape_populated() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/runcommand/command_list_populated.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read runcommand populated fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = RuncommandPlugin::new();
        plugin
            .allow_command("device1", "suspend", "Suspend", "systemctl suspend")
            .await;
        let packet = plugin.command_list_packet("device1");
        // The wire-level outer shape matches the upstream-derived fixture.
        assert_eq!(packet.packet_type, "kdeconnect.runcommand");
        assert_eq!(packet.body["commandList"], upstream_body["commandList"]);
        // The commandList string is itself JSON; verify its parsed shape.
        let list_str = packet.body["commandList"].as_str().unwrap();
        let list: serde_json::Value = serde_json::from_str(list_str).unwrap();
        assert_eq!(
            list,
            serde_json::json!({
                "suspend": { "name": "Suspend", "command": "systemctl suspend" }
            })
        );
    }

    #[tokio::test]
    async fn test_on_connected_sends_advertisement() {
        // kdeconnect-kde: connected() -> sendConfig()
        // (runcommandplugin.cpp:183-186).
        let plugin = RuncommandPlugin::new();
        let packets = plugin.on_connected("device1");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.runcommand");
    }

    /// The page is served only with the API.
    #[tokio::test]
    async fn the_phone_can_add_a_command_only_where_the_page_is() {
        use crate::config::settings::AppSettings;
        for (api, ui) in [(true, true), (true, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = AppSettings::default().with_data_dir(dir.path().to_path_buf());
            (settings.api_enabled, settings.ui_enabled) = (api, ui);
            settings.api_keys = vec!["key".to_string()];
            let state = crate::app::AppState::new_without_input(settings).unwrap();
            let list = state.plugins.runcommand.command_list_packet("device1");
            assert_eq!(list.body["canAddCommand"], api && ui);
        }
    }

    /// A command of the device's own may have replaced one for every device.
    #[tokio::test]
    async fn nothing_runs_while_the_settings_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("device_settings.json");
        std::fs::write(&file, "{").unwrap();
        let settings = Arc::new(DeviceSettingsStore::new(file));
        assert!(settings.known("device1").is_none(), "it cannot be read");
        let plugin = RuncommandPlugin::new().with_device_settings(settings);
        plugin.register_from_config(&RuncommandConfig {
            commands: vec![RuncommandCommand {
                key: "k".to_string(),
                name: "K".to_string(),
                command: "true".to_string(),
            }],
        });
        assert!(plugin.commands_for("device1").is_empty());
        assert!(plugin.command_for("device1", "k").is_none());
    }

    /// The phone's "add a command" opens the web page at its commands.
    #[tokio::test]
    async fn setup_opens_the_editor_for_the_device() {
        #[derive(Default)]
        struct Opened(std::sync::Mutex<Vec<String>>);
        #[async_trait::async_trait]
        impl UrlOpener for Opened {
            async fn open(&self, url: &str) -> bool {
                self.0.lock().unwrap().push(url.to_string());
                true
            }
        }
        let opened = Arc::new(Opened::default());
        let setup = |on: bool| request_packet(serde_json::json!({ "setup": on }));
        let plugin = RuncommandPlugin::new().with_opener(opened.clone());
        plugin.handle_packet("device1", setup(true)).await.unwrap();
        assert!(opened.0.lock().unwrap().is_empty(), "there is no page");

        let plugin = plugin.with_editor(Some(crate::services::web_page::for_tests()));
        plugin.handle_packet("device1", setup(false)).await.unwrap();
        plugin.handle_packet("device1", setup(true)).await.unwrap();
        let opened = opened.0.lock().unwrap();
        let [address] = &opened[..] else {
            panic!("opened {opened:?}");
        };
        let (place, _code) = address.split_once("&signin=").expect("signs in");
        assert_eq!(place, "http://127.0.0.1:9090/ui/#commands=device1");
    }

    /// The device gets the new list without asking or connecting again.
    #[tokio::test]
    async fn a_changed_list_is_sent() {
        use crate::utils::test_support::live_link_pair;
        const US: &str = "desktop0aaaaaaaaaaaaaaaaaaaaaaaa";
        const PHONE: &str = "phone0aaaaaaaaaaaaaaaaaaaaaaaaaa";
        let (near, far, _certs) = live_link_pair(US, PHONE).await;
        let plugin = RuncommandPlugin::new().with_connection_manager(near);
        plugin.allow_command(PHONE, "k", "Greet", "echo hi").await;
        plugin.send_command_list(PHONE).await;
        let packet = far.recv_packet(&PHONE.to_string()).await.unwrap();
        assert_eq!(packet.packet_type, "kdeconnect.runcommand");
        let list = packet.body["commandList"].as_str().unwrap();
        assert_eq!(list, r#"{"k":{"name":"Greet","command":"echo hi"}}"#);
    }

    /// A device's own commands are its own, go over the ones for every
    /// device, and are gone as soon as they are removed.
    #[tokio::test]
    async fn a_device_has_its_own_commands_and_the_shared_ones() {
        let plugin = RuncommandPlugin::new();
        let row = |key: &str, name: &str| RuncommandCommand {
            key: key.to_string(),
            name: name.to_string(),
            command: "true".to_string(),
        };
        plugin.register_from_config(&RuncommandConfig {
            commands: vec![row("lock", "Lock"), row("off", "Off")],
        });
        plugin
            .allow_command("device1", "off", "Mine", "false")
            .await;
        let names = |device: &str| -> Vec<(String, String, bool)> {
            let commands = plugin.commands_for(device).into_iter();
            commands.map(|(k, c)| (k, c.entry.name, c.shared)).collect()
        };
        let is = |key: &str, name: &str, shared| (key.to_string(), name.to_string(), shared);
        assert_eq!(
            names("device1"),
            [is("lock", "Lock", true), is("off", "Mine", false)]
        );
        assert_eq!(
            names("device2"),
            [is("lock", "Lock", true), is("off", "Off", true)]
        );
        plugin
            .device_settings
            .change("device1", |s| s.commands.clear())
            .await
            .unwrap();
        assert_eq!(names("device1"), names("device2"));
    }

    /// A command can tell which device started it.
    #[tokio::test]
    async fn a_command_knows_its_device() {
        use crate::device::{Device, DeviceRegistry, DeviceType};
        let registry = Arc::new(DeviceRegistry::new());
        let device = Device::new("device1".into(), "My \0Phone".into(), DeviceType::Phone, 7);
        registry.add(device).await.unwrap();
        let plugin = RuncommandPlugin::new().with_registry(registry);
        let show =
            "echo \"$RUST_CONNECT_DEVICE_ID/$RUST_CONNECT_DEVICE_NAME/$RUST_CONNECT_DEVICE_TYPE\"";
        plugin.allow_command("device1", "who", "Who", show).await;
        let run = request_packet(serde_json::json!({ "key": "who" }));
        plugin.handle_packet("device1", run).await.unwrap();
        plugin.wait_for_commands(1, 5000).await;
        assert_eq!(
            plugin.executed_commands()[0].stdout.trim(),
            "device1/My Phone/phone"
        );
    }

    /// What an unpaired device started is ended, one that ignores a polite
    /// request too; what a paired one started is not.
    #[tokio::test]
    async fn the_commands_of_an_unpaired_device_end() {
        const STAYS: &str = "stays-paired-aaaaaaaaaaaaaaaaaaaaaaa";
        const GOES: &str = "is-unpaired-aaaaaaaaaaaaaaaaaaaaaaaa";
        use crate::config::settings::AppSettings;
        let dir = tempfile::tempdir().unwrap();
        let settings = AppSettings::default().with_data_dir(dir.path().to_path_buf());
        let state = Arc::new(crate::app::AppState::new_without_input(settings).unwrap());
        state.init_plugins().await;
        let plugin = state.plugins.runcommand.clone();
        let paired = state.pairing_handler.paired_handle();
        let now = jiff::Timestamp::now();
        for device in [STAYS, GOES] {
            paired.write().await.insert(device.to_string(), now);
            let stubborn = "trap '' TERM; echo on; while :; do sleep 0.1; done";
            plugin.allow_command(device, "k", "K", stubborn).await;
            let run = request_packet(serde_json::json!({ "key": "k" }));
            plugin.handle_packet(device, run).await.unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        state
            .pairing_handler
            .unpair(&GOES.to_string())
            .await
            .unwrap();
        plugin.wait_for_commands(1, 5000).await;
        let ended: Vec<_> = plugin.executed_commands();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].device_id, GOES);
        let running: Vec<_> = plugin.executor.devices().into_iter().collect();
        assert_eq!(running, [STAYS]);
        // Its request may have been on the way: nothing is started by then.
        let late = request_packet(serde_json::json!({ "key": "k" }));
        plugin.handle_packet(GOES, late).await.unwrap();
        let running: Vec<_> = plugin.executor.devices().into_iter().collect();
        assert_eq!(running, [STAYS]);
        // Unpaired and paired again: what it had started ends all the same.
        let device_id = STAYS.to_string();
        let unpaired = crate::device::types::DeviceEvent::Unpaired { device_id };
        state.broadcaster.broadcast(unpaired);
        plugin.wait_for_commands(2, 5000).await;
        assert_eq!(plugin.executed_commands().len(), 2);
    }

    /// Fixture: tests/fixtures/upstream-wire/runcommand/request_command_list.json
    ///   kdeconnect-android@a88f6fa0 RunCommandPlugin.java:258-262
    ///   `np.set("requestCommandList", true)` is the EXACT body the phone
    ///   sends to ask for the command list.
    #[tokio::test]
    async fn test_request_command_list_exact_phone_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/runcommand/request_command_list.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read request-command-list fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = RuncommandPlugin::new();
        let reply = plugin
            .handle_packet("device1", request_packet(upstream_body))
            .await
            .unwrap()
            .expect("requestCommandList must be answered");
        assert_eq!(reply.len(), 1);
        assert_eq!(reply[0].packet_type, "kdeconnect.runcommand");
        assert_eq!(reply[0].body["commandList"], serde_json::json!("{}"));
    }

    /// Fixture: tests/fixtures/upstream-wire/runcommand/request_key.json
    ///   EXACT body the phone sends when the user taps a command:
    ///   kdeconnect-android@a88f6fa0 RunCommandPlugin.java:251-256
    ///     np.set("key", cmdKey)
    /// The request is BLOCKED here because the allowlist is empty — the
    /// test's purpose is to certify the phone-shape parity while exercising
    /// the blocked-by-default path.
    #[tokio::test]
    async fn test_blocked_by_default_exact_phone_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/runcommand/request_key.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read request-key fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = RuncommandPlugin::new();
        let result = plugin
            .handle_packet("device1", request_packet(upstream_body))
            .await
            .unwrap();
        assert!(result.is_none());
        plugin.wait_for_commands(1, 200).await;
        assert!(plugin.executed_commands().is_empty());
    }

    #[tokio::test]
    async fn test_allowed_command_executed() {
        let plugin = RuncommandPlugin::new();
        plugin
            .allow_command("device1", "greet", "Greet", "echo hello")
            .await;
        let result = plugin
            .handle_packet(
                "device1",
                request_packet(serde_json::json!({ "key": "greet" })),
            )
            .await
            .unwrap();
        assert!(result.is_none());
        plugin.wait_for_commands(1, 1000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 1);
        assert_eq!(executed[0].key, "greet");
        assert_eq!(executed[0].command, "echo hello");
        assert!(executed[0].success);
        assert_eq!(executed[0].exit_code, Some(0));
        assert_eq!(executed[0].stdout.trim(), "hello");
    }

    #[tokio::test]
    async fn test_different_devices_separate_lists() {
        let plugin = RuncommandPlugin::new();
        plugin
            .allow_command("device1", "a", "A", "echo device1")
            .await;
        plugin
            .allow_command("device2", "b", "B", "echo device2")
            .await;

        // device2 asking for device1's key is refused.
        plugin
            .handle_packet("device2", request_packet(serde_json::json!({ "key": "a" })))
            .await
            .unwrap();
        plugin
            .handle_packet("device1", request_packet(serde_json::json!({ "key": "a" })))
            .await
            .unwrap();
        plugin
            .handle_packet("device2", request_packet(serde_json::json!({ "key": "b" })))
            .await
            .unwrap();

        plugin.wait_for_commands(2, 1000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 2);

        let cmd1 = executed.iter().find(|c| c.key == "a").unwrap();
        assert_eq!(cmd1.device_id, "device1");
        assert_eq!(cmd1.stdout.trim(), "device1");

        let cmd2 = executed.iter().find(|c| c.key == "b").unwrap();
        assert_eq!(cmd2.device_id, "device2");
        assert_eq!(cmd2.stdout.trim(), "device2");
    }

    #[tokio::test]
    async fn test_command_not_found() {
        // Via /bin/sh -c (upstream's executor), a missing command exits 127.
        let plugin = RuncommandPlugin::new();
        plugin
            .allow_command("device1", "bad", "Bad", "nonexistent_command_xyz")
            .await;
        plugin
            .handle_packet(
                "device1",
                request_packet(serde_json::json!({ "key": "bad" })),
            )
            .await
            .unwrap();
        plugin.wait_for_commands(1, 1000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 1);
        assert!(!executed[0].success);
        assert_eq!(executed[0].exit_code, Some(127));
    }

    #[tokio::test]
    async fn test_executed_history_is_capped() {
        // More executions than MAX_EXECUTED_RECORDS must not grow the
        // history without bound; the oldest records are dropped.
        let plugin = RuncommandPlugin::new();
        for i in 0..MAX_EXECUTED_RECORDS + 5 {
            let run = plugin.executor.admit("device1").expect("room");
            let (report, _said) = tokio::sync::mpsc::unbounded_channel();
            let key = format!("k{i}");
            plugin
                .executor
                .execute(&run, &StartedBy::default(), &key, "true", report)
                .await;
        }
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), MAX_EXECUTED_RECORDS);
        assert_eq!(executed[0].key, "k5");
    }

    #[tokio::test]
    async fn test_output_is_captured_streaming_with_cap() {
        // 1MB of stdout from a command that exits normally: the captured
        // output is exactly MAX_OUTPUT_SIZE. The capture must stream (drain
        // the pipe, keep the first 64KB) rather than buffer-everything-then-
        // truncate like `.output()` — the difference is unbounded memory on
        // a command that never stops writing.
        let plugin = RuncommandPlugin::new();
        plugin
            .allow_command(
                "device1",
                "flood",
                "Flood",
                "head -c 1000000 /dev/zero | tr '\\0' 'a'",
            )
            .await;
        plugin
            .handle_packet(
                "device1",
                request_packet(serde_json::json!({ "key": "flood" })),
            )
            .await
            .unwrap();
        plugin.wait_for_commands(1, 5000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 1);
        assert!(executed[0].success);
        assert_eq!(executed[0].stdout.len(), MAX_OUTPUT_SIZE);
        assert!(executed[0].stdout.chars().all(|c| c == 'a'));
    }

    #[tokio::test]
    async fn test_register_from_config_advertises_and_executes() {
        // Config-driven commands are desktop-global: after
        // register_from_config, the advertisement is non-empty AND the
        // request for a configured key executes the configured shell
        // command. Drives the full config -> wire path.
        let plugin = RuncommandPlugin::new();
        let cfg = RuncommandConfig {
            commands: vec![RuncommandCommand {
                key: "greet".to_string(),
                name: "Greet".to_string(),
                command: "echo hello-config".to_string(),
            }],
        };
        plugin.register_from_config(&cfg);

        // Advertisement now reflects exactly what is executable.
        let packet = plugin.command_list_packet("device1");
        let list_str = packet.body["commandList"].as_str().unwrap();
        let list: serde_json::Value = serde_json::from_str(list_str).unwrap();
        assert_eq!(
            list,
            serde_json::json!({
                "greet": { "name": "Greet", "command": "echo hello-config" }
            })
        );

        // Request for the configured key executes through the same path
        // as the per-device test API.
        plugin
            .handle_packet(
                "device1",
                request_packet(serde_json::json!({ "key": "greet" })),
            )
            .await
            .unwrap();
        plugin.wait_for_commands(1, 1000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 1);
        assert_eq!(executed[0].key, "greet");
        assert_eq!(executed[0].command, "echo hello-config");
        assert!(executed[0].success);
        assert_eq!(executed[0].stdout.trim(), "hello-config");
    }

    #[tokio::test]
    async fn test_register_from_config_is_desktop_global() {
        // Config-driven commands apply to every device the daemon pairs
        // with: device1 and device2 both see the same list and can both
        // trigger execution by key.
        let plugin = RuncommandPlugin::new();
        let cfg = RuncommandConfig {
            commands: vec![RuncommandCommand {
                key: "global".to_string(),
                name: "Global".to_string(),
                command: "echo from-config".to_string(),
            }],
        };
        plugin.register_from_config(&cfg);

        for device in ["device1", "device2"] {
            let packet = plugin.command_list_packet(device);
            let list_str = packet.body["commandList"].as_str().unwrap();
            let list: serde_json::Value = serde_json::from_str(list_str).unwrap();
            assert!(
                list.get("global").is_some(),
                "device {device} should see the global command list"
            );
        }

        plugin
            .handle_packet(
                "device2",
                request_packet(serde_json::json!({ "key": "global" })),
            )
            .await
            .unwrap();
        plugin.wait_for_commands(1, 1000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 1);
        assert_eq!(executed[0].device_id, "device2");
        assert_eq!(executed[0].stdout.trim(), "from-config");
    }

    #[tokio::test]
    async fn test_register_from_config_skips_malformed_entries() {
        // Entries with empty key / name / command must be skipped (warned)
        // and must NOT prevent valid siblings from loading. A bad entry in
        // the middle of a list still leaves the surrounding valid ones
        // registered.
        let plugin = RuncommandPlugin::new();
        let cfg = RuncommandConfig {
            commands: vec![
                RuncommandCommand {
                    key: "".to_string(),
                    name: "Empty key".to_string(),
                    command: "echo nothing".to_string(),
                },
                RuncommandCommand {
                    key: "good".to_string(),
                    name: "".to_string(),
                    command: "echo hi".to_string(),
                },
                RuncommandCommand {
                    key: "bad".to_string(),
                    name: "Bad command".to_string(),
                    command: "".to_string(),
                },
                RuncommandCommand {
                    key: "ok".to_string(),
                    name: "OK".to_string(),
                    command: "echo fine".to_string(),
                },
            ],
        };
        plugin.register_from_config(&cfg);

        // Only the valid entry survives; the three malformed ones are
        // skipped.
        let packet = plugin.command_list_packet("device1");
        let list_str = packet.body["commandList"].as_str().unwrap();
        let list: serde_json::Value = serde_json::from_str(list_str).unwrap();
        assert_eq!(list.as_object().unwrap().len(), 1);
        assert!(list.get("ok").is_some());
    }

    #[tokio::test]
    async fn test_register_from_config_skips_duplicate_keys() {
        // The first entry with a given key wins; later entries with the
        // same key are skipped (warned). Prevents the advertisement from
        // carrying duplicate keys, which would corrupt the JSON object
        // shape phones parse.
        let plugin = RuncommandPlugin::new();
        let cfg = RuncommandConfig {
            commands: vec![
                RuncommandCommand {
                    key: "shared".to_string(),
                    name: "First".to_string(),
                    command: "echo first".to_string(),
                },
                RuncommandCommand {
                    key: "shared".to_string(),
                    name: "Second".to_string(),
                    command: "echo second".to_string(),
                },
                RuncommandCommand {
                    key: "unique".to_string(),
                    name: "Unique".to_string(),
                    command: "echo unique".to_string(),
                },
            ],
        };
        plugin.register_from_config(&cfg);

        let packet = plugin.command_list_packet("device1");
        let list_str = packet.body["commandList"].as_str().unwrap();
        let list: serde_json::Value = serde_json::from_str(list_str).unwrap();
        assert_eq!(list.as_object().unwrap().len(), 2);
        assert_eq!(
            list["shared"],
            serde_json::json!({ "name": "First", "command": "echo first" })
        );
        assert!(list.get("unique").is_some());
    }

    #[tokio::test]
    async fn test_register_from_config_empty_config_preserves_blocked_by_default() {
        // An empty config (or absent section) keeps the production
        // posture: advertisement is the JSON string "{}", every key
        // request is refused.
        let plugin = RuncommandPlugin::new();
        plugin.register_from_config(&RuncommandConfig::default());

        let packet = plugin.command_list_packet("device1");
        assert_eq!(packet.body["commandList"], serde_json::json!("{}"));

        plugin
            .handle_packet(
                "device1",
                request_packet(serde_json::json!({ "key": "anything" })),
            )
            .await
            .unwrap();
        plugin.wait_for_commands(1, 200).await;
        assert!(plugin.executed_commands().is_empty());
    }

    /// A command that writes forever, with a program of its own in the
    /// background: the phone's stop button ends both, and only what this
    /// phone started. Until then it runs, and what is kept stays small.
    #[tokio::test]
    async fn test_stop_ends_everything_the_command_started() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        let plugin = RuncommandPlugin::new();
        let command = format!("(sleep 1.5; touch '{}') & yes", mark.display());
        for device in ["device1", "device2"] {
            plugin.allow_command(device, "yes", "Yes", &command).await;
            let run = request_packet(serde_json::json!({ "key": "yes" }));
            plugin.handle_packet(device, run).await.unwrap();
        }
        plugin.wait_for_commands(1, 300).await;
        assert!(plugin.executed_commands().is_empty(), "still running");

        let stop = || request_packet(serde_json::json!({ "stop": true }));
        plugin.handle_packet("device1", stop()).await.unwrap();
        plugin.wait_for_commands(1, 5000).await;
        let executed = plugin.executed_commands();
        assert_eq!(executed.len(), 1, "the other phone's goes on");
        assert_eq!(executed[0].device_id, "device1");
        assert!(!executed[0].success);
        assert_eq!(executed[0].stdout.len(), MAX_OUTPUT_SIZE);
        plugin.handle_packet("device2", stop()).await.unwrap();
        plugin.wait_for_commands(2, 5000).await;
        assert_eq!(plugin.executed_commands().len(), 2);
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert!(!mark.exists(), "the background program was left running");
    }

    #[tokio::test]
    async fn test_the_daemons_plugin_can_reach_the_phone() {
        let temp = tempfile::tempdir().unwrap();
        let settings = crate::config::settings::AppSettings::new_with_data_dir(temp.path().into());
        let state = crate::app::AppState::new_without_input(settings).unwrap();
        assert!(state.plugins.runcommand.connection_manager.is_some());
    }

    /// The packets the Android app reads (RunCommandPlugin.kt
    /// `onPacketReceived`), over a real link.
    #[tokio::test]
    async fn test_the_phone_sees_how_its_command_goes() {
        use crate::utils::test_support::live_link_pair;
        const US: &str = "runcommand-self-aaaaaaaaaaaaaaaaaaa";
        const PHONE: &str = "runcommand-phone-aaaaaaaaaaaaaaaaaa";
        let (near, far, _certs) = live_link_pair(US, PHONE).await;
        let plugin = RuncommandPlugin::new().with_connection_manager(near);
        plugin
            .allow_command(PHONE, "k", "Name", "echo hello; echo oops >&2; exit 2")
            .await;
        let run = request_packet(serde_json::json!({ "key": "k" }));
        plugin.handle_packet(PHONE, run).await.unwrap();

        let mut bodies = Vec::new();
        for _ in 0..4 {
            let packet = far.recv_packet(&PHONE.to_string()).await.unwrap();
            assert_eq!(packet.packet_type, "kdeconnect.runcommand.output");
            assert_eq!(packet.body["id"], 0);
            bodies.push(packet.body);
        }
        assert_eq!(bodies[0]["commandStarted"], true);
        assert_eq!(bodies[0]["command"], "echo hello; echo oops >&2; exit 2");
        let of = |field: &str| {
            let mut lines = bodies[1..3].iter().filter_map(|b| b[field].get(0));
            lines.next().cloned()
        };
        assert!(bodies[1..3].iter().all(|b| b["commandOutput"] == true));
        assert_eq!(of("stdout"), Some("hello".into()));
        assert_eq!(of("stderr"), Some("oops".into()));
        assert_eq!(bodies[3]["commandFinished"], true);
        assert_eq!(bodies[3]["success"], false);
        assert_eq!(bodies[3]["exitCode"], 2);
    }

    #[tokio::test]
    async fn test_setup_and_an_idle_stop_do_nothing() {
        // Upstream defines these (RunCommandPlugin.java:260-270); we have no
        // config UI, and nothing is running.
        let plugin = RuncommandPlugin::new();
        for body in [
            serde_json::json!({ "setup": true }),
            serde_json::json!({ "stop": true }),
        ] {
            let result = plugin
                .handle_packet("device1", request_packet(body))
                .await
                .unwrap();
            assert!(result.is_none());
        }
        assert!(plugin.executed_commands().is_empty());
    }

    /// Panel NIT (review-20260820T235242Z, codex): re-registration must
    /// REPLACE the global set — keys absent from the new config stop
    /// being executable, and changed keys take the new definition.
    #[tokio::test]
    async fn test_register_from_config_re_registration_replaces_global_set() {
        let plugin = RuncommandPlugin::new();
        let cfg_a = RuncommandConfig {
            commands: vec![
                RuncommandCommand {
                    key: "a".to_string(),
                    name: "A".to_string(),
                    command: "echo a".to_string(),
                },
                RuncommandCommand {
                    key: "b".to_string(),
                    name: "B".to_string(),
                    command: "echo b".to_string(),
                },
            ],
        };
        plugin.register_from_config(&cfg_a);
        assert!(plugin.commands_for("any-device").remove("a").is_some());
        assert!(plugin.commands_for("any-device").remove("b").is_some());

        let cfg_b = RuncommandConfig {
            commands: vec![RuncommandCommand {
                key: "b".to_string(),
                name: "B2".to_string(),
                command: "echo b2".to_string(),
            }],
        };
        plugin.register_from_config(&cfg_b);

        assert!(
            plugin.commands_for("any-device").remove("a").is_none(),
            "a key absent from the new config must stop being executable"
        );
        assert_eq!(
            plugin
                .commands_for("any-device")
                .remove("b")
                .expect("b should still be registered")
                .entry
                .command,
            "echo b2"
        );
    }
}
