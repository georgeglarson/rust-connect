//! The sounds that tell of events
//!
//! Single Responsibility: play the sound of one kind of event, unless one
//! was heard just now.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tracing::warn;

use super::findthisdevice::{data_dirs, play_one};
use crate::config::alerts::Occasion;

/// The same device with the same kind of event is heard once in this time:
/// a phone says twice that it rings, and a chat can be quick.
const HEARD_FOR: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct AlertSounds {
    heard: Mutex<HashMap<(Occasion, String), Instant>>,
    /// What test builds play.
    #[cfg(any(test, feature = "test-helpers"))]
    pub(super) played: Mutex<Vec<(Occasion, String)>>,
}

impl AlertSounds {
    /// Whether it is time for a sound, which is then taken as heard.
    pub(super) fn is_due(&self, occasion: Occasion, device_id: &str) -> bool {
        let mut heard = self.heard.lock().unwrap_or_else(|e| e.into_inner());
        heard.retain(|_, at| at.elapsed() < HEARD_FOR);
        let this = (occasion, device_id.to_string());
        let is_due = !heard.contains_key(&this);
        if is_due {
            heard.insert(this, Instant::now());
        }
        is_due
    }

    /// Play `file`, or the desktop's own sound if it is empty.
    pub(super) fn play(&self, occasion: Occasion, file: String) {
        // Never to whoever runs the tests.
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let mut played = self.played.lock().unwrap_or_else(|e| e.into_inner());
            played.push((occasion, file.clone()));
        }
        if cfg!(any(test, feature = "test-helpers")) {
            return;
        }
        tokio::spawn(async move {
            let sounds = sounds(occasion, &file, &data_dirs());
            if !play_one(sounds).await {
                warn!(
                    ?occasion,
                    event = "alert_sound_failed",
                    "Could not play a sound: no sound theme, or no player for it"
                );
            }
        });
    }
}

/// What to play, best first. The names are those of the freedesktop sound
/// theme.
fn sounds(occasion: Occasion, file: &str, data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let names: &[&str] = match occasion {
        Occasion::Pairing => &["window-question", "device-added"],
        Occasion::Call => &["phone-incoming-call"],
        Occasion::MissedCall => &["message"],
        Occasion::Battery => &["battery-low", "dialog-warning"],
        Occasion::Ping => &["bell"],
        Occasion::Notification | Occasion::Text => &["message-new-instant"],
        Occasion::Files | Occasion::Lock => &["complete"],
        Occasion::Problem => &["dialog-error"],
    };
    let of_theme = names.iter().chain(&["bell"]).flat_map(|name| {
        data_dirs.iter().flat_map(move |dir| {
            ["oga", "ogg", "wav"]
                .map(|end| dir.join(format!("sounds/freedesktop/stereo/{name}.{end}")))
        })
    });
    let set = (!file.is_empty()).then(|| PathBuf::from(file));
    set.into_iter()
        .chain(of_theme.filter(|file| file.is_file()).take(1))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_sound_that_was_set_goes_before_the_desktops() {
        let data = tempfile::tempdir().unwrap();
        let theme = data.path().join("sounds/freedesktop/stereo");
        std::fs::create_dir_all(&theme).unwrap();
        let dirs = [PathBuf::from("/no/such"), data.path().to_path_buf()];
        assert!(sounds(Occasion::Battery, "", &dirs).is_empty());
        let there = |name: &str| {
            std::fs::write(theme.join(name), "").unwrap();
            theme.join(name)
        };
        let bell = there("bell.oga");
        assert_eq!(sounds(Occasion::Battery, "", &dirs), [bell]);
        let warning = there("dialog-warning.ogg");
        assert_eq!(
            sounds(Occasion::Battery, "", &dirs),
            std::slice::from_ref(&warning)
        );
        let set = PathBuf::from("/my/own.wav");
        assert_eq!(
            sounds(Occasion::Battery, "/my/own.wav", &dirs),
            [set, warning]
        );
    }

    #[test]
    fn one_event_is_heard_once() {
        let sounds = AlertSounds::default();
        assert!(sounds.is_due(Occasion::Call, "a"));
        assert!(!sounds.is_due(Occasion::Call, "a"));
        assert!(sounds.is_due(Occasion::Call, "b"));
        assert!(sounds.is_due(Occasion::Ping, "a"));
    }
}
