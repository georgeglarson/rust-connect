//! A log to attach to a report
//!
//! Single Responsibility: switch the recording, and write what it holds so
//! that it can be given to others.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::app::AppState;
use crate::utils::errors::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Report {
    /// Whether the detailed log is being kept.
    pub recording: bool,
    /// When it was started last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportChange {
    /// True starts a new one, false ends it.
    pub recording: bool,
}

pub(crate) fn report(state: &AppState) -> Report {
    let (recording, since) = state.recorder.status();
    Report {
        recording,
        since: since.map(|since| since.to_string()),
    }
}

pub(crate) fn change(state: &AppState, change: &ReportChange) -> Result<Report> {
    let recording = change.recording;
    if !state.recorder.record(recording) {
        return Err(Error::Internal("there is no log to record".to_string()));
    }
    info!(
        recording,
        event = "report_log_switched",
        "The log for a report was switched"
    );
    Ok(report(state))
}

/// What was recorded, after what one needs to know to read it. Without the
/// names of this computer, its user and the devices.
pub(crate) async fn log(state: &Arc<AppState>) -> String {
    let kept = state.recorder.now();
    let mut hidden = Hidden::default();
    let mut about = vec![
        format!(
            "Rust Connect {} ({})",
            env!("CARGO_PKG_VERSION"),
            crate::GIT_SHA
        ),
        system(),
    ];
    let mut devices = state.registry.list().await;
    devices.sort_by(|a, b| a.id.cmp(&b.id));
    for (number, device) in devices.iter().enumerate() {
        let name = format!("<device {}>", number + 1);
        hidden.hide(&device.id, &name);
        hidden.hide(&device.name, &name);
        let paired = state.pairing_handler.is_paired(&device.id).await;
        about.push(format!(
            "{name}: {:?}, protocol {}, {:?}, {}",
            device.device_type,
            device.protocol_version,
            device.state,
            if paired { "paired" } else { "not paired" }
        ));
    }
    let us = "<this computer>";
    hidden.hide(&state.connection_manager.our_id(), us);
    hidden.hide(&state.finding.name(), us);
    if let Ok(host) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        hidden.hide(host.trim(), us);
    }
    if let Some(home) = dirs::home_dir() {
        hidden.hide(&home.to_string_lossy(), "~");
        if let Some(user) = home.file_name() {
            hidden.hide(&user.to_string_lossy(), "<user>");
        }
    }
    // Also of those that have left, or had another name then.
    for (number, (field, said)) in kept.named.iter().enumerate() {
        let name = match hidden.behind(said) {
            Some(name) => name.to_string(),
            None if *field == "device_name" => "<another name>".to_string(),
            None => format!("<other device {}>", number + 1),
        };
        hidden.hide(said, &name);
        hidden
            .0
            .push((format!("{field}={said}"), format!("{field}={name}")));
    }
    if let Some(since) = kept.since {
        about.push(format!("Recorded since {since}"));
    }
    if kept.cut {
        about.push("The oldest lines are left out.".to_string());
    }
    let mut text = about.join("\n");
    text.push_str("\n\n");
    let lines: String = kept.lines().collect();
    text + &hidden.from(&lines)
}

fn system() -> String {
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = os
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="));
    let name = name.unwrap_or("Linux").trim_matches('"').to_string();
    let says = |name| std::env::var(name).unwrap_or_else(|_| "unknown".to_string());
    let (desktop, session) = (says("XDG_CURRENT_DESKTOP"), says("XDG_SESSION_TYPE"));
    format!("{name}, desktop {desktop}, session {session}")
}

#[derive(Default)]
struct Hidden(Vec<(String, String)>);

impl Hidden {
    fn hide(&mut self, what: &str, behind: &str) {
        if !what.is_empty() {
            self.0.push((what.to_string(), behind.to_string()));
        }
    }

    fn behind(&self, what: &str) -> Option<&str> {
        let known = self.0.iter().find(|(known, _)| known == what);
        known.map(|(_, behind)| behind.as_str())
    }

    fn from(mut self, text: &str) -> String {
        // "Phone" is in "Phone of Ann".
        self.0
            .sort_by_key(|(what, _)| std::cmp::Reverse(what.len()));
        let mut text = text.to_string();
        for (what, behind) in &self.0 {
            text = if what.chars().count() > 2 {
                text.replace(what, behind)
            } else {
                replace_word(&text, what, behind)
            };
        }
        text
    }
}

/// Only where it is a word: a short name is in half of the others.
fn replace_word(text: &str, word: &str, with: &str) -> String {
    let is_letter = |c: char| c.is_alphanumeric() || c == '_';
    let mut replaced = String::with_capacity(text.len());
    let mut from = 0;
    for (at, _) in text.match_indices(word) {
        let after = at + word.len();
        let is_word = !text[..at].ends_with(is_letter) && !text[after..].starts_with(is_letter);
        if is_word {
            replaced.push_str(&text[from..at]);
            replaced.push_str(with);
            from = after;
        }
    }
    replaced + &text[from..]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::api::handlers::device_tests::{test_state, OUR_ID, PEER_ID};
    use crate::app::AppState;
    use crate::device::{Device, DeviceType};

    #[tokio::test]
    async fn it_says_what_happened_but_not_to_whom() {
        let (state, _dir) = test_state();
        let mut state = Arc::into_inner(state).unwrap();
        let (recorder, _guard) = crate::utils::log_recorder::for_tests();
        state.recorder = recorder;
        let state: Arc<AppState> = Arc::new(state);
        state.connection_manager.set_device_identity(OUR_ID, "desk");
        let names = [(PEER_ID, "Phone"), ("b0000000000000000000", "Phone of Ann")];
        for (id, name) in names {
            let phone = Device::new(id.to_string(), name.to_string(), DeviceType::Phone, 8);
            state.registry.add(phone).await.unwrap();
        }
        assert_eq!(report(&state).since, None);
        let recording = |recording| ReportChange { recording };
        assert!(change(&state, &recording(true)).unwrap().recording);
        let home = dirs::home_dir().unwrap();
        tracing::debug!(
            "{OUR_ID} sent Phone of Ann {}/a.jpg, not {PEER_ID}",
            home.display()
        );
        let user = home.file_name().unwrap().to_str().unwrap();
        tracing::debug!("no folder /run/media/{user}/USB");
        tracing::debug!(device_id = "c0c0", device_name = %"Bo", "Bo is away with a Bobsled");
        tracing::debug!(device_id = %PEER_ID, device_name = %"Old name", "Old name is here");
        assert!(!change(&state, &recording(false)).unwrap().recording);

        let log = log(&state).await;
        let says = "<this computer> sent <device";
        let line = log.lines().find(|line| line.contains(says)).unwrap();
        assert!(line.contains("> ~/a.jpg, not <device"), "{line}");
        for hidden in [OUR_ID, PEER_ID, "Ann", "c0c0", "Bo ", "Old name"] {
            assert!(!log.contains(hidden), "{hidden} in {log}");
        }
        assert!(log.contains("a Bobsled"), "{log}");
        assert!(log.contains("/run/media/<user>/USB"), "{log}");
        assert!(log.starts_with("Rust Connect "), "{log}");
        assert!(log.contains("<device 1>: Phone, protocol 8, "), "{log}");
    }
}
