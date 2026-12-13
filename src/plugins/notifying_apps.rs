//! The applications that have shown a notification on this computer.
//!
//! Single Responsibility: remember their names, so that they can be picked
//! from a list. KDE Connect collects them the same way
//! (plugins/sendnotifications/notificationslistener.cpp:56-79).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::RwLock;

use tracing::warn;

/// A program can make up a new name every time; the list is for people.
const MOST: usize = 500;
/// No program is called more than this, in bytes.
const LONGEST: usize = 200;

#[derive(Default)]
pub struct NotifyingApps {
    names: RwLock<BTreeSet<String>>,
    persist_path: Option<PathBuf>,
}

impl NotifyingApps {
    /// The names kept at `persist_path`. A file that cannot be read starts
    /// over: the names come back as the applications notify.
    pub fn new(persist_path: PathBuf) -> Self {
        let names = match std::fs::read(&persist_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = &names {
            warn!(
                path = %persist_path.display(),
                error,
                event = "notifying_apps_unreadable",
                "Could not read which applications have notified; starting a new list"
            );
        }
        Self {
            names: RwLock::new(names.unwrap_or_default()),
            persist_path: Some(persist_path),
        }
    }

    pub fn names(&self) -> BTreeSet<String> {
        self.names.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `name` has notified. Called by the notification watcher alone, one
    /// at a time.
    pub(crate) async fn add(&self, name: &str) {
        let names = {
            let mut names = self.names.write().unwrap_or_else(|e| e.into_inner());
            let usable = (1..=LONGEST).contains(&name.len()) && names.len() < MOST;
            if !usable || !names.insert(name.to_string()) {
                return;
            }
            names.clone()
        };
        let Some(path) = &self.persist_path else {
            return;
        };
        if let Err(error) = crate::utils::json_file::save(path, &names).await {
            warn!(
                error = %error,
                event = "notifying_apps_save_failed",
                "Could not save which applications have notified"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn names_are_kept_once_and_survive_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("notifying-apps.json");
        let apps = NotifyingApps::new(path.clone());
        for name in ["Signal", "Firefox", "Signal", ""] {
            apps.add(name).await;
        }
        let names: Vec<_> = NotifyingApps::new(path.clone())
            .names()
            .into_iter()
            .collect();
        assert_eq!(names, ["Firefox", "Signal"]);
        std::fs::write(&path, "[1").expect("write");
        assert!(NotifyingApps::new(path).names().is_empty());
    }

    #[tokio::test]
    async fn the_list_does_not_grow_without_end() {
        let apps = NotifyingApps::default();
        let before = apps.names();
        apps.add(&"x".repeat(LONGEST + 1)).await;
        assert_eq!(apps.names(), before);
        for n in 0..MOST + 10 {
            apps.add(&format!("app {n}")).await;
        }
        assert_eq!(apps.names().len(), MOST);
    }
}
