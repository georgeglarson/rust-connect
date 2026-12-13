//! The desktop's own dialog for choosing a folder or files
//!
//! Single Responsibility: show it, through the desktop portal, and hear
//! what was chosen.

use std::collections::HashMap;
use std::path::PathBuf;

use futures::StreamExt;
use zbus::wire::{OwnedObjectPath, OwnedVariant, Variant};

use crate::utils::errors::{Error, Result};
use crate::utils::file_url;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// The folder the user chose, or `None` when they closed the dialog.
pub async fn choose_folder() -> Result<Option<PathBuf>> {
    let chosen = choose("Folder for received files", "directory").await?;
    Ok(chosen.into_iter().next())
}

/// The files the user chose, none when they closed the dialog.
pub(crate) async fn choose_files() -> Result<Vec<PathBuf>> {
    choose("Files to send", "multiple").await
}

async fn choose(title: &str, how: &str) -> Result<Vec<PathBuf>> {
    // Never the desktop of whoever runs the tests.
    if cfg!(any(test, feature = "test-helpers")) {
        return Err(unavailable(&"a test"));
    }
    let bus = zbus::Connection::session().await;
    choose_on(bus.map_err(|e| unavailable(&e))?, title, how).await
}

fn unavailable(why: &dyn std::fmt::Display) -> Error {
    Error::ServiceUnavailable(format!(
        "this desktop shows no dialog for choosing files or a folder ({why})"
    ))
}

/// The answer of a dialog that the user closed.
const CANCELLED: u32 = 1;

async fn choose_on(bus: zbus::Connection, title: &str, how: &str) -> Result<Vec<PathBuf>> {
    ask(bus, title, how).await.map_err(|e| unavailable(&e))
}

async fn ask(bus: zbus::Connection, title: &str, how: &str) -> zbus::Result<Vec<PathBuf>> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL)
        .interface(REQUEST)
        .member("Response")
        .build()?;
    // Before there is anything to answer.
    let answers = zbus::MessageStream::for_match_rule(rule, &bus, None).await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .arg(0, PORTAL)
        .build()?;
    let owners = zbus::MessageStream::for_match_rule(rule, &bus, None).await?;
    let mut heard = futures::stream::select(answers, owners);
    let options = HashMap::from([(how, Variant::Bool(true))]);
    let reply = bus
        .call_method(
            Some(PORTAL),
            PATH,
            Some(CHOOSER),
            "OpenFile",
            &("", title, options),
        )
        .await?;
    let portal = reply.header().sender().map(|name| name.to_owned());
    let mut dialog = Dialog {
        request: reply.body().deserialize()?,
        bus,
        is_open: true,
    };
    while let Some(answer) = heard.next().await {
        let answer = answer?;
        let header = answer.header();
        if header.member().is_some_and(|m| m == "NameOwnerChanged") {
            let (_, old, _): (String, String, String) = answer.body().deserialize()?;
            if portal.as_ref().is_some_and(|name| name.as_str() == old) {
                break;
            }
            continue;
        }
        // Any program can send one.
        if header.sender() != portal.as_ref() || header.path() != Some(&*dialog.request) {
            continue;
        }
        dialog.is_open = false;
        let body = answer.body();
        let (code, mut chosen): (u32, HashMap<String, OwnedVariant>) = body.deserialize()?;
        match code {
            0 => {}
            CANCELLED => return Ok(Vec::new()),
            _ => {
                let why = "the dialog did not work".to_string();
                return Err(zbus::Error::Failure(why));
            }
        }
        let uris = chosen.remove("uris").map(Vec::<String>::try_from);
        let uris = uris.transpose()?.unwrap_or_default();
        let paths = uris.iter().map(|uri| file_url::path(uri.as_bytes()));
        let paths: Option<Vec<PathBuf>> = paths.collect();
        let elsewhere = || zbus::Error::Failure("what was chosen is not on this computer".into());
        return paths
            .filter(|paths| !paths.is_empty())
            .ok_or_else(elsewhere);
    }
    Err(zbus::Error::Failure("the dialog is gone".to_string()))
}

/// Goes away when nobody waits for its answer any more.
struct Dialog {
    request: OwnedObjectPath,
    bus: zbus::Connection,
    is_open: bool,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        if !self.is_open {
            return;
        }
        let (bus, request) = (self.bus.clone(), self.request.clone());
        tokio::spawn(async move {
            let request = request.as_str();
            let _ = bus
                .call_method(Some(PORTAL), request, Some(REQUEST), "Close", &())
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use std::sync::{Arc, Mutex};

    const DIALOG: &str = "/org/freedesktop/portal/desktop/request/1_1/t";

    /// What happens to the dialog, in order.
    #[derive(Clone, Default)]
    struct Portal(Arc<Mutex<Vec<String>>>);

    #[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
    impl Portal {
        fn open_file(
            &self,
            _parent: &str,
            _title: &str,
            options: HashMap<String, OwnedVariant>,
        ) -> OwnedObjectPath {
            let on = |(how, v): (String, OwnedVariant)| bool::try_from(v).unwrap().then_some(how);
            let how: Vec<String> = options.into_iter().filter_map(on).collect();
            self.0.lock().unwrap().push(how.join(" "));
            OwnedObjectPath::try_from(DIALOG).unwrap()
        }
    }

    struct Request(Portal);

    #[zbus::interface(name = "org.freedesktop.portal.Request")]
    impl Request {
        fn close(&self) {
            self.0 .0.lock().unwrap().push("closed".to_string());
        }
    }

    async fn portal(desktop: &Desktop) -> Portal {
        let portal = Portal::default();
        let server = desktop.server();
        let objects = server.object_server();
        objects.at(PATH, portal.clone()).await.unwrap();
        objects.at(DIALOG, Request(portal.clone())).await.unwrap();
        server.request_name(PORTAL).await.unwrap();
        portal
    }

    async fn answer(desktop: &Desktop, path: &str, code: u32, uris: &[&str]) {
        answer_from(desktop.server(), None, path, code, uris).await;
    }

    async fn answer_from(
        bus: &zbus::Connection,
        to: Option<&str>,
        path: &str,
        code: u32,
        uris: &[&str],
    ) {
        let mut results = HashMap::new();
        if !uris.is_empty() {
            results.insert("uris", Variant::from(uris.to_vec()));
        }
        bus.emit_signal(to, path, REQUEST, "Response", &(code, results))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn what_was_chosen_comes_back() {
        let desktop = Desktop::start().await;
        let portal = portal(&desktop).await;
        for (code, uris, chosen) in [
            (
                0,
                vec!["file:///data/my%20phone", "file:///b"],
                vec!["/data/my phone", "/b"],
            ),
            (1, vec![], vec![]),
            (1, vec!["file:///data"], vec![]),
        ] {
            portal.0.lock().unwrap().clear();
            let bus = desktop.connect().await;
            let us = bus.unique_name().unwrap().to_string();
            let asking = tokio::spawn(choose_on(bus, "Files", "multiple"));
            until(|| !portal.0.lock().unwrap().is_empty()).await;
            answer(&desktop, &format!("{DIALOG}2"), 0, &["file:///other"]).await;
            let other = desktop.connect().await;
            // Sent to one program, a signal needs no subscription.
            answer_from(&other, Some(&us), DIALOG, 0, &["file:///other"]).await;
            // In this order on the bus.
            other.request_name("org.example.Other").await.unwrap();
            answer(&desktop, DIALOG, code, &uris).await;
            let got = asking.await.unwrap().unwrap();
            assert_eq!(got, chosen.iter().map(PathBuf::from).collect::<Vec<_>>());
            assert_eq!(*portal.0.lock().unwrap(), ["multiple"]);
        }
    }

    /// It is not the user who chose nothing.
    #[tokio::test]
    async fn a_dialog_that_did_not_work_is_an_error() {
        let desktop = Desktop::start().await;
        let portal = portal(&desktop).await;
        let asking = tokio::spawn(choose_on(desktop.connect().await, "Files", "multiple"));
        until(|| !portal.0.lock().unwrap().is_empty()).await;
        answer(&desktop, DIALOG, 2, &["file:///data"]).await;
        let refused = asking.await.unwrap();
        assert!(matches!(refused, Err(Error::ServiceUnavailable(_))));
    }

    /// Nor is it, when what was chosen is on another computer.
    #[tokio::test]
    async fn a_folder_that_is_not_here_is_an_error() {
        let desktop = Desktop::start().await;
        let portal = portal(&desktop).await;
        let asking = tokio::spawn(choose_on(desktop.connect().await, "Files", "multiple"));
        until(|| !portal.0.lock().unwrap().is_empty()).await;
        answer(&desktop, DIALOG, 0, &["sftp://host/data"]).await;
        let refused = asking.await.unwrap();
        assert!(matches!(refused, Err(Error::ServiceUnavailable(_))));
    }

    #[tokio::test]
    async fn the_dialog_closes_with_whoever_asked() {
        let desktop = Desktop::start().await;
        let portal = portal(&desktop).await;
        let asking = tokio::spawn(choose_on(desktop.connect().await, "Files", "multiple"));
        until(|| !portal.0.lock().unwrap().is_empty()).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        asking.abort();
        until(|| portal.0.lock().unwrap().len() == 2).await;
        assert_eq!(portal.0.lock().unwrap()[1], "closed");
    }

    #[tokio::test]
    async fn a_portal_that_goes_away_ends_the_wait() {
        let desktop = Desktop::start().await;
        let portal = portal(&desktop).await;
        let asking = tokio::spawn(choose_on(desktop.connect().await, "Files", "multiple"));
        until(|| !portal.0.lock().unwrap().is_empty()).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        desktop.server().release_name(PORTAL).await.unwrap();
        let refused = asking.await.unwrap();
        assert!(matches!(refused, Err(Error::ServiceUnavailable(_))));
    }

    #[tokio::test]
    async fn without_a_portal_it_says_to_type_the_path() {
        let desktop = Desktop::start().await;
        let refused = choose_on(desktop.connect().await, "Files", "multiple").await;
        assert!(matches!(refused, Err(Error::ServiceUnavailable(_))));
    }
}
