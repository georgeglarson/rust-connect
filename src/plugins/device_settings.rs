//! Per-device settings beyond a plugin's on/off switch.
//!
//! Single Responsibility: hold what can be set for a device, and keep it on
//! disk.
//!
//! They have their own file: `plugin-settings.json` holds only on/off
//! values, and a release that knows no others would set it aside.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::utils::errors::{Error, Result};

/// What a change answers while the file cannot be used: it would be
/// written over, and it is someone's settings.
const SAVE_REFUSED: &str =
    "device-settings.json could not be read; fix or remove it, then restart the daemon";

// No doc comments: the type is part of the OpenAPI spec, and a doc comment
// would become its schema description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct DeviceSettings {
    // Where the device's files go; none is the Downloads folder.
    pub receive_folder: Option<String>,
    // Whether they are taken at all. Sending to the device goes on.
    pub receive_files: bool,
    // Which links from the device open by themselves.
    pub open_links: OpenLinks,
    // Mount the device's own files whenever it connects.
    pub mount_files: bool,
    // Whose contacts name the people in its messages.
    pub contacts_from: ContactsFrom,
    // Whether what the device copies is put on the clipboard here.
    pub clipboard_receive: bool,
    // Copied files and pictures larger than this stay where they are.
    #[schema(minimum = 1, maximum = 100000)]
    pub clipboard_max_mb: u32,
    // Whether what is copied here is sent to the device.
    pub clipboard_send: bool,
    // Whether that includes what a password manager marked as secret.
    pub clipboard_send_passwords: bool,
    // A popup for a call on the device, and for a missed one.
    pub call_popup: bool,
    // While the device rings: pause what plays here, and the outputs.
    pub call_ringing_pause: bool,
    pub call_ringing_volume: CallVolume,
    // The same once the call is answered, and the microphone muted.
    pub call_talking_pause: bool,
    pub call_talking_volume: CallVolume,
    pub call_talking_microphone: bool,
    // Put it all back when the call ends.
    pub call_resume: bool,
    // Popups about the device's battery: when it says it is low, when it is
    // full, and when it has charged to this many percent (0 for none).
    pub battery_low: bool,
    pub battery_full: bool,
    #[schema(minimum = 0, maximum = 99)]
    pub battery_at: u8,
    // The sound file for "find this computer"; none is KDE Connect's own.
    pub ring_sound: Option<String>,
    // Ring until somebody is there, not once.
    pub ring_until_found: bool,
    // What plays on the device is a player of this desktop.
    pub show_players: bool,
    // The device sees and controls what plays on this computer.
    pub share_players: bool,
    // Desktop notifications sent to the device: with their picture.
    pub notify_icon: bool,
    // With their text, or the title alone.
    pub notify_text: bool,
    // None less urgent than this.
    pub notify_min_urgency: Urgency,
    // None that go away after a time they set themselves.
    pub notify_lasting_only: bool,
    // Only while nobody is at this computer.
    pub notify_away_only: bool,
    // Applications that are treated differently, by name.
    pub notify_apps: BTreeMap<String, NotifyApp>,
    // What the device may run here, by the key it sends back.
    pub commands: BTreeMap<String, CommandEntry>,
    // Whether the device may unlock this computer. It may always lock it.
    pub unlock_computer: bool,
    // Where the pointer leaves this screen for the device.
    pub screen_edge: ScreenEdge,
    // What the device moves when it presents.
    pub presenter_pointer: PresenterPointer,
}

// None, what was shared as a link, or also one that a shared text ends with.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum OpenLinks {
    Never,
    #[default]
    Links,
    Text,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum ContactsFrom {
    #[default]
    Phone,
    Computer,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Urgency {
    #[default]
    Low,
    Normal,
    Critical,
}

// What a call does to this computer's outputs.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum CallVolume {
    #[default]
    Keep,
    Lower,
    Mute,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum ScreenEdge {
    Top,
    #[default]
    Left,
    Right,
    Bottom,
}

// KDE Connect's two pointers, and the mouse, which GSConnect moves.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum PresenterPointer {
    #[default]
    RedDot,
    Electric,
    Mouse,
}

// A command as the device lists it and as the shell gets it, the two fields
// KDE Connect sends (kdeconnect-kde runcommandplugin.cpp:78-87).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CommandEntry {
    pub name: String,
    pub command: String,
}

// What an application's notifications do: go to the device, except those
// whose title or text matches a regular expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct NotifyApp {
    pub send: bool,
    pub except: Option<String>,
}

impl Default for NotifyApp {
    fn default() -> Self {
        Self {
            send: true,
            except: None,
        }
    }
}

/// What KDE Connect does out of the box.
impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            receive_folder: None,
            receive_files: true,
            open_links: OpenLinks::Links,
            mount_files: false,
            contacts_from: ContactsFrom::Phone,
            clipboard_receive: true,
            clipboard_max_mb: 50,
            clipboard_send: true,
            clipboard_send_passwords: true,
            call_popup: true,
            call_ringing_pause: true,
            call_ringing_volume: CallVolume::Keep,
            call_talking_pause: true,
            call_talking_volume: CallVolume::Keep,
            call_talking_microphone: false,
            call_resume: true,
            battery_low: true,
            battery_full: false,
            battery_at: 0,
            ring_sound: None,
            ring_until_found: true,
            show_players: true,
            share_players: true,
            notify_icon: true,
            notify_text: true,
            notify_min_urgency: Urgency::Low,
            notify_lasting_only: false,
            notify_away_only: false,
            notify_apps: BTreeMap::new(),
            commands: BTreeMap::new(),
            unlock_computer: false,
            screen_edge: ScreenEdge::Left,
            presenter_pointer: PresenterPointer::RedDot,
        }
    }
}

/// A change to a device's settings, as the API takes it and the command
/// line sends it: what is `None` stays as it is. `""` sets a path back to
/// its default.
// No doc comments on the fields, as above; `help` is for the command line.
#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema, clap::Args)]
#[schema(as = DeviceSettingsRequest, description = "")]
#[serde(deny_unknown_fields)]
pub struct DeviceSettingsChange {
    #[arg(
        long,
        value_name = "PATH",
        help = "Folder for what the device sends, with %1 for the device's name; \"\" for the Downloads folder"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receive_folder: Option<String>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Take files from the device")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receive_files: Option<bool>,
    #[arg(
        long,
        value_enum,
        help = "Open links from the device by themselves: never, those shared as links, or also one at the end of a text"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_links: Option<OpenLinks>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Mount the device's files whenever it connects")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_files: Option<bool>,
    #[arg(
        long,
        value_enum,
        help = "Whose contacts name the people in the device's messages"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contacts_from: Option<ContactsFrom>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Put what the device copies on the clipboard here")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipboard_receive: Option<bool>,
    #[arg(
        long,
        value_name = "MB",
        help = "Largest copied file or picture to send or take"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(minimum = 1, maximum = 100000)]
    pub clipboard_max_mb: Option<u32>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Send what is copied here to the device")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipboard_send: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Send copies a password manager marked as secret, too")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipboard_send_passwords: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Show a popup for a call on the device")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_popup: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Pause what plays here while the device rings")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_ringing_pause: Option<bool>,
    #[arg(
        long,
        value_enum,
        help = "This computer's outputs while the device rings"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_ringing_volume: Option<CallVolume>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Pause what plays here once the call is answered")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_talking_pause: Option<bool>,
    #[arg(
        long,
        value_enum,
        help = "This computer's outputs once the call is answered"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_talking_volume: Option<CallVolume>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Mute this computer's microphone once the call is answered")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_talking_microphone: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Put it all back when the call ends")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_resume: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Show a popup when the device's battery is low")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_low: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Show a popup when the device is fully charged")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_full: Option<bool>,
    #[arg(
        long,
        value_name = "PERCENT",
        value_parser = clap::value_parser!(u8).range(0..100),
        help = "Show a popup when the device has charged to this much; 0 for none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(minimum = 0, maximum = 99)]
    pub battery_at: Option<u8>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Sound this computer makes when the device looks for it; \"\" for the default"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring_sound: Option<String>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Ring until somebody is at this computer, not once")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring_until_found: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Show what plays on the device as a player of this desktop")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_players: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Let the device see and control what plays on this computer")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_players: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Send a notification's picture with it")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_icon: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Send a notification's text, not only its title")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_text: Option<bool>,
    #[arg(long, value_enum, help = "Send no notification less urgent than this")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_min_urgency: Option<Urgency>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Send no notification that goes away after a time of its own")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_lasting_only: Option<bool>,
    #[arg(long, value_name = "on|off", value_parser = on_off(), help = "Send notifications only while this computer is locked or has been left alone for 5 minutes")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_away_only: Option<bool>,
    // `rust-connect notify-apps` on the command line.
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notify_apps: BTreeMap<String, NotifyAppChange>,
    // `rust-connect commands` on the command line.
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schema(schema_with = commands_schema)]
    pub commands: BTreeMap<String, Option<CommandEntry>>,
    #[arg(
        long,
        value_name = "on|off",
        value_parser = on_off(),
        help = "Let the device unlock this computer, not only lock it"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlock_computer: Option<bool>,
    #[arg(
        long,
        value_enum,
        help = "Edge of the screen where the mouse and keyboard go over to the device"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_edge: Option<ScreenEdge>,
    #[arg(
        long,
        value_enum,
        help = "What the device moves when it points at slides"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presenter_pointer: Option<PresenterPointer>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema, clap::Args)]
#[schema(as = NotifyAppRequest, description = "")]
#[serde(deny_unknown_fields)]
pub struct NotifyAppChange {
    #[arg(long, value_name = "on|off", value_parser = on_off(), requires = "app", help = "Send this application's notifications")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send: Option<bool>,
    #[arg(
        long,
        value_name = "REGEX",
        requires = "app",
        help = "Except those whose title or text matches this; \"\" for no exception"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub except: Option<String>,
}

/// The derive cannot say that an entry may be null.
fn commands_schema() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{
        AdditionalProperties, ObjectBuilder, OneOfBuilder, Schema, Type,
    };
    let entry = OneOfBuilder::new()
        .item(ObjectBuilder::new().schema_type(Type::Null))
        .item(utoipa::openapi::Ref::from_schema_name("CommandEntry"))
        .build();
    ObjectBuilder::new()
        .description(Some(
            "By key: the command it is from now on, or null to remove it.",
        ))
        .additional_properties(Some(AdditionalProperties::RefOr(
            Schema::OneOf(entry).into(),
        )))
        .build()
}

/// `on` or `off` on the command line, as a bool.
pub(crate) fn on_off() -> impl clap::builder::TypedValueParser<Value = bool> {
    clap::builder::TypedValueParser::map(
        clap::builder::PossibleValuesParser::new(["on", "off"]),
        |state| state == "on",
    )
}

impl DeviceSettingsChange {
    /// Put the change into `settings`.
    pub fn apply(self, settings: &mut DeviceSettings) {
        fn set<T>(to: &mut T, value: Option<T>) {
            if let Some(value) = value {
                *to = value;
            }
        }
        // `""` is back to the default.
        let text = |text: Option<String>| text.map(|t| Some(t).filter(|t| !t.is_empty()));
        set(&mut settings.receive_folder, text(self.receive_folder));
        set(&mut settings.receive_files, self.receive_files);
        set(&mut settings.open_links, self.open_links);
        set(&mut settings.mount_files, self.mount_files);
        set(&mut settings.contacts_from, self.contacts_from);
        set(&mut settings.clipboard_receive, self.clipboard_receive);
        set(&mut settings.clipboard_max_mb, self.clipboard_max_mb);
        set(&mut settings.clipboard_send, self.clipboard_send);
        set(
            &mut settings.clipboard_send_passwords,
            self.clipboard_send_passwords,
        );
        set(&mut settings.call_popup, self.call_popup);
        set(&mut settings.call_ringing_pause, self.call_ringing_pause);
        set(&mut settings.call_ringing_volume, self.call_ringing_volume);
        set(&mut settings.call_talking_pause, self.call_talking_pause);
        set(&mut settings.call_talking_volume, self.call_talking_volume);
        set(
            &mut settings.call_talking_microphone,
            self.call_talking_microphone,
        );
        set(&mut settings.battery_low, self.battery_low);
        set(&mut settings.battery_full, self.battery_full);
        set(&mut settings.battery_at, self.battery_at);
        set(&mut settings.call_resume, self.call_resume);
        set(&mut settings.ring_sound, text(self.ring_sound));
        set(&mut settings.ring_until_found, self.ring_until_found);
        set(&mut settings.show_players, self.show_players);
        set(&mut settings.share_players, self.share_players);
        set(&mut settings.notify_icon, self.notify_icon);
        set(&mut settings.notify_text, self.notify_text);
        set(&mut settings.notify_min_urgency, self.notify_min_urgency);
        set(&mut settings.notify_lasting_only, self.notify_lasting_only);
        set(&mut settings.notify_away_only, self.notify_away_only);
        for (name, change) in self.notify_apps {
            let app = settings.notify_apps.entry(name).or_default();
            set(&mut app.send, change.send);
            set(&mut app.except, text(change.except));
        }
        set(&mut settings.unlock_computer, self.unlock_computer);
        set(&mut settings.screen_edge, self.screen_edge);
        set(&mut settings.presenter_pointer, self.presenter_pointer);
        for (key, command) in self.commands {
            match command {
                Some(command) => settings.commands.insert(key, command),
                None => settings.commands.remove(&key),
            };
        }
        // One treated like any other needs no entry.
        settings
            .notify_apps
            .retain(|_, app| *app != NotifyApp::default());
    }
}

impl DeviceSettings {
    /// Whether a local copy goes to the device.
    pub fn sends_copy(&self, secret: bool) -> bool {
        self.clipboard_send && (!secret || self.clipboard_send_passwords)
    }

    /// In bytes.
    pub fn clipboard_limit(&self) -> u64 {
        u64::from(self.clipboard_max_mb) * 1024 * 1024
    }
}

type Devices = BTreeMap<String, DeviceSettings>;

fn read(bytes: &[u8]) -> serde_json::Result<Devices> {
    let devices: BTreeMap<String, serde_json::Value> = serde_json::from_slice(bytes)?;
    let devices = devices.into_iter().map(|(device, mut settings)| {
        translate_call_settings(&mut settings);
        Ok((device, serde_json::from_value(settings)?))
    });
    devices.collect()
}

/// Up to 0.4.0 one setting each said whether a call pauses and mutes, and a
/// third that it does so only once it is answered.
fn translate_call_settings(settings: &mut serde_json::Value) {
    let Some(settings) = settings.as_object_mut() else {
        return;
    };
    let mut old = |name: &str| settings.remove(name).and_then(|value| value.as_bool());
    let (pause, mute) = (old("call_pause_media"), old("call_mute"));
    let only_talking = old("call_only_when_answered");
    if (pause, mute, only_talking) == (None, None, None) {
        return;
    }
    let volume = |mute| {
        if mute {
            CallVolume::Mute
        } else {
            CallVolume::Keep
        }
    };
    let (pause, mute) = (pause.unwrap_or(true), mute.unwrap_or(false));
    let ringing = !only_talking.unwrap_or(false);
    for (name, value) in [
        ("call_ringing_pause", serde_json::json!(pause && ringing)),
        (
            "call_ringing_volume",
            serde_json::json!(volume(mute && ringing)),
        ),
        ("call_talking_pause", serde_json::json!(pause)),
        ("call_talking_volume", serde_json::json!(volume(mute))),
    ] {
        settings.entry(name).or_insert(value);
    }
}

#[derive(Default)]
pub struct DeviceSettingsStore {
    devices: RwLock<Devices>,
    persist_path: Option<PathBuf>,
    save_lock: tokio::sync::Mutex<()>,
    /// The file is there and cannot be used. It may say that a device gets
    /// no passwords, so until it is fixed no copy and no notification is
    /// sent to any device, and no change is saved over it.
    unusable: bool,
}

impl DeviceSettingsStore {
    /// The settings kept at `persist_path`. A missing file is empty.
    pub fn new(persist_path: PathBuf) -> Self {
        let read = match std::fs::read(&persist_path) {
            Ok(bytes) => read(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Devices::default()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = &read {
            warn!(
                path = %persist_path.display(),
                error,
                event = "device_settings_unreadable",
                "Could not read the per-device settings; what is copied here and notifications are sent to no device, no files are taken, and no device sees what plays here, until the file is fixed or removed and the daemon restarted"
            );
        }
        Self {
            unusable: read.is_err(),
            devices: RwLock::new(read.unwrap_or_default()),
            persist_path: Some(persist_path),
            save_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn get(&self, device_id: &str) -> DeviceSettings {
        self.known(device_id).unwrap_or_else(|| DeviceSettings {
            clipboard_receive: false,
            clipboard_send: false,
            clipboard_send_passwords: false,
            receive_files: false,
            open_links: OpenLinks::Never,
            share_players: false,
            ..DeviceSettings::default()
        })
    }

    /// The device's settings, or `None` while the file cannot be used and
    /// what was set is not known.
    pub fn known(&self, device_id: &str) -> Option<DeviceSettings> {
        if self.unusable {
            return None;
        }
        let devices = self.devices.read().unwrap_or_else(|e| e.into_inner());
        Some(devices.get(device_id).cloned().unwrap_or_default())
    }

    /// The edge of [`Self::known`], without copying the rest: it is asked
    /// for every movement of the pointer.
    pub fn screen_edge(&self, device_id: &str) -> Option<ScreenEdge> {
        if self.unusable {
            return None;
        }
        let devices = self.devices.read().unwrap_or_else(|e| e.into_inner());
        Some(
            devices
                .get(device_id)
                .map(|s| s.screen_edge)
                .unwrap_or_default(),
        )
    }

    /// Change the device's settings and save them. A save that fails
    /// changes nothing. Run it in a task its caller cannot drop: dropped
    /// mid-save, the file and the live settings disagree.
    pub async fn change(
        &self,
        device_id: &str,
        change: impl FnOnce(&mut DeviceSettings),
    ) -> Result<DeviceSettings> {
        let mut changed = DeviceSettings::default();
        self.save_with(|devices| {
            let settings = devices.entry(device_id.to_string()).or_default();
            change(settings);
            changed = settings.clone();
        })
        .await?;
        Ok(changed)
    }

    /// Drop what a removed device had.
    pub async fn forget_device(&self, device_id: &str) -> Result<()> {
        self.save_with(|devices| {
            devices.remove(device_id);
        })
        .await
    }

    async fn save_with(&self, change: impl FnOnce(&mut Devices)) -> Result<()> {
        if self.unusable {
            return Err(Error::Internal(SAVE_REFUSED.into()));
        }
        // One writer at a time, from the snapshot to the publish.
        let _writer = self.save_lock.lock().await;
        let before = self
            .devices
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut next = before.clone();
        change(&mut next);
        // A device on the defaults needs no entry.
        next.retain(|_, settings| *settings != DeviceSettings::default());
        if next == before {
            return Ok(());
        }
        if let Some(path) = &self.persist_path {
            crate::utils::json_file::save(path, &next).await?;
        }
        *self.devices.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `settings` shows them so too.
    #[test]
    fn what_is_on_or_off_is_set_with_on_or_off() {
        use clap::Args;
        let command = DeviceSettingsChange::augment_args(clap::Command::new("settings"));
        for arg in command.get_arguments() {
            let takes = arg.get_possible_values();
            let says_true = takes.iter().any(|value| value.get_name() == "true");
            assert!(!says_true, "{}", arg.get_id());
        }
    }

    #[tokio::test]
    async fn settings_are_kept_per_device_and_survive_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        let store = DeviceSettingsStore::new(path.clone());
        store
            .change("a", |s| {
                s.receive_folder = Some("/data/a".into());
                s.clipboard_send_passwords = false;
            })
            .await
            .expect("save");

        let again = DeviceSettingsStore::new(path.clone());
        let a = again.get("a");
        assert_eq!(a.receive_folder, Some("/data/a".into()));
        assert!(a.clipboard_send && !a.clipboard_send_passwords);
        assert_eq!(again.get("b"), DeviceSettings::default());

        // Back on the defaults, nothing is left to keep.
        again
            .change("a", |s| *s = DeviceSettings::default())
            .await
            .expect("save");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{}");

        again
            .change("a", |s| s.clipboard_send = false)
            .await
            .expect("save");
        again.forget_device("a").await.expect("forget");
        assert_eq!(
            DeviceSettingsStore::new(path).get("a"),
            DeviceSettings::default()
        );
    }

    #[tokio::test]
    async fn what_a_call_did_up_to_0_4_0_it_does_still() {
        use CallVolume::{Keep, Mute};
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        for (old, ringing, talking) in [
            ((true, false, false), (true, Keep), (true, Keep)),
            ((false, true, false), (false, Mute), (false, Mute)),
            ((true, true, true), (false, Keep), (true, Mute)),
        ] {
            let file = serde_json::json!({ "a": {
                "call_pause_media": old.0, "call_mute": old.1, "call_only_when_answered": old.2,
                "call_resume": false, "clipboard_send": false,
            }});
            std::fs::write(&path, file.to_string()).expect("write");
            let store = DeviceSettingsStore::new(path.clone());
            let now = store.get("a");
            assert_eq!((now.call_ringing_pause, now.call_ringing_volume), ringing);
            assert_eq!((now.call_talking_pause, now.call_talking_volume), talking);
            assert!(!now.call_resume && !now.clipboard_send);
            // Saved as it is now, it is read as that.
            let saved = store.change("a", |s| s.call_talking_pause = false).await;
            let again = DeviceSettingsStore::new(path.clone());
            assert_eq!(again.get("a"), saved.expect("saved"));
        }
    }

    #[tokio::test]
    async fn a_failed_save_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        // A directory where the temp file goes makes the write fail.
        std::fs::create_dir(dir.path().join("device-settings.json.tmp")).expect("mkdir");
        let store = DeviceSettingsStore::new(path);
        store
            .change("a", |s| s.clipboard_send = false)
            .await
            .expect_err("the save must fail");
        assert!(store.get("a").clipboard_send);
    }

    /// A file that is there and cannot be used may hold a device's no:
    /// nothing is sent, and the file is left as it was.
    #[tokio::test]
    async fn an_unusable_file_sends_nothing_and_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device-settings.json");
        std::fs::write(&path, "{ \"a\": ").expect("write");
        let store = DeviceSettingsStore::new(path.clone());
        assert!(!store.get("a").sends_copy(false) && !store.get("a").sends_copy(true));
        assert!(!store.get("a").share_players);
        assert!(!store.get("a").receive_files);
        store
            .change("a", |s| s.clipboard_send = true)
            .await
            .expect_err("the file must not be written over");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{ \"a\": ");
        // One that cannot be read at all.
        std::fs::remove_file(&path).expect("remove");
        std::fs::create_dir(&path).expect("mkdir");
        assert!(!DeviceSettingsStore::new(path).get("a").clipboard_send);
    }

    #[test]
    fn a_secret_copy_needs_both_settings() {
        let with = |clipboard_send, clipboard_send_passwords| DeviceSettings {
            clipboard_send,
            clipboard_send_passwords,
            ..DeviceSettings::default()
        };
        assert!(with(true, true).sends_copy(true) && with(true, true).sends_copy(false));
        assert!(with(true, false).sends_copy(false) && !with(true, false).sends_copy(true));
        assert!(!with(false, true).sends_copy(false) && !with(false, true).sends_copy(true));
    }
}
