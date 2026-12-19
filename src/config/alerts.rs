//! What tells the user of each kind of event
//!
//! Single Responsibility: say, for each kind of event, whether there is a
//! popup and a sound. KDE Connect leaves this to Plasma's notification
//! settings (plugins/kdeconnect.notifyrc).

use std::collections::BTreeMap;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// A kind of event the user is told of.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    ValueEnum,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum Occasion {
    /// A device wants to pair, or could not.
    Pairing,
    /// The phone rings.
    Call,
    MissedCall,
    /// A device's battery is low, full or at the chosen level.
    Battery,
    Ping,
    /// A notification from a device.
    Notification,
    /// Files on their way, and how that ended.
    Files,
    /// A text or a link from a device.
    Text,
    /// Whether a device was locked from here.
    Lock,
    /// Something did not work.
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Alert {
    pub popup: bool,
    pub sound: bool,
    /// The sound to play; `""` is the desktop's own for such an event.
    pub sound_file: String,
}

impl Default for Alert {
    fn default() -> Self {
        Self {
            popup: true,
            sound: false,
            sound_file: String::new(),
        }
    }
}

/// A change to an alert. What is `None` stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub popup: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<bool>,
    /// The sound to play; `""` is the desktop's own for such an event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound_file: Option<String>,
}

pub type AlertChanges = BTreeMap<Occasion, AlertChange>;

impl Alert {
    pub(crate) fn change(&mut self, change: AlertChange) {
        self.popup = change.popup.unwrap_or(self.popup);
        self.sound = change.sound.unwrap_or(self.sound);
        if let Some(file) = change.sound_file {
            self.sound_file = file;
        }
    }
}

/// All of it.
impl From<Alert> for AlertChange {
    fn from(alert: Alert) -> Self {
        Self {
            popup: Some(alert.popup),
            sound: Some(alert.sound),
            sound_file: Some(alert.sound_file),
        }
    }
}

/// Those that were set.
pub type Alerts = BTreeMap<Occasion, Alert>;

/// All of them, the defaults where nothing was set.
pub fn all(set: &Alerts) -> Alerts {
    let alert = |occasion: &Occasion| set.get(occasion).cloned().unwrap_or_default();
    Occasion::value_variants()
        .iter()
        .map(|occasion| (*occasion, alert(occasion)))
        .collect()
}
