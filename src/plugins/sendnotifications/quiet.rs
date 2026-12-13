//! Whether this desktop keeps its notifications to itself.
//!
//! Single Responsibility: ask the desktop for its "do not disturb", and
//! GNOME also whether the application may notify. There is no common way to
//! ask: each notification server has its own. GSConnect knows GNOME's
//! (src/service/components/notification.js:248-250, 354-358).

use std::path::PathBuf;

use zbus::wire::OwnedVariant;
use zbus::Connection;

const SERVER: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// It answers within milliseconds.
const UNANSWERED: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) struct Quiet {
    bus: Connection,
    /// The program that reads the settings of GNOME and its relatives.
    gsettings: PathBuf,
}

impl Quiet {
    pub(crate) fn new(bus: Connection) -> Self {
        Self {
            bus,
            gsettings: "gsettings".into(),
        }
    }

    /// Whether a notification of the application with this id stays here.
    pub(crate) async fn keeps(&self, app_id: Option<&str>) -> bool {
        // As in the specification: name, vendor, version, its version.
        let about = self
            .ask::<(String, String, String, String)>(SERVER, PATH, SERVER, "GetServerInformation")
            .await;
        let server = about.map(|(name, vendor, ..)| format!("{name} {vendor}").to_lowercase());
        let server = server.unwrap_or_default();
        let is = |name: &str| server.contains(name);
        if is("gnome-shell") {
            const SCHEMA: &str = "org.gnome.desktop.notifications";
            let silent = |value: Option<String>| value.as_deref() == Some("false");
            if silent(self.setting(SCHEMA, "show-banners").await) {
                return true;
            }
            let Some(id) = app_id else {
                return false;
            };
            let app = format!("{SCHEMA}.application:{}", gnome_path(id));
            silent(self.setting(&app, "enable").await)
        } else if is("cinnamon") {
            let shown = self.setting(
                "org.cinnamon.desktop.notifications",
                "display-notifications",
            );
            shown.await.as_deref() == Some("false")
        } else if is("notification daemon mate") {
            let quiet = self.setting("org.mate.NotificationDaemon", "do-not-disturb");
            quiet.await.as_deref() == Some("true")
        } else if is("xfce") {
            let property = ("xfce4-notifyd", "/do-not-disturb");
            let (name, path) = ("org.xfce.Xfconf", "/org/xfce/Xfconf");
            let call = self
                .bus
                .call_method(Some(name), path, Some(name), "GetProperty", &property);
            let value = call.await.ok();
            let value = value.and_then(|v| v.body().deserialize::<OwnedVariant>().ok());
            value.is_some_and(|value| bool::try_from(value).unwrap_or(false))
        } else if is("swaynotificationcenter") {
            let (name, path) = ("org.erikreider.swaync.cc", "/org/erikreider/swaync/cc");
            let quiet = self.ask(name, path, name, "GetDnd").await;
            quiet.unwrap_or(false)
        } else if is("dunst") {
            let paused = self.property(PATH, "org.dunstproject.cmd0", "paused").await;
            paused.unwrap_or(false)
        } else if is("mako") {
            // The name its manual gives that mode.
            let modes = self.property("/fr/emersion/Mako", "fr.emersion.Mako", "Modes");
            let modes: Option<Vec<String>> = modes.await;
            modes.is_some_and(|modes| modes.iter().any(|mode| mode == "do-not-disturb"))
        } else {
            // Plasma, and who follows it.
            self.property(PATH, SERVER, "Inhibited")
                .await
                .unwrap_or(false)
        }
    }

    async fn ask<T>(&self, name: &str, path: &str, interface: &str, method: &str) -> Option<T>
    where
        T: serde::de::DeserializeOwned + zbus::wire::Type,
    {
        let call = self
            .bus
            .call_method(Some(name), path, Some(interface), method, &());
        call.await.ok()?.body().deserialize().ok()
    }

    async fn property<T>(&self, path: &str, interface: &str, name: &str) -> Option<T>
    where
        T: TryFrom<OwnedVariant>,
    {
        let body = (interface, name);
        let properties = "org.freedesktop.DBus.Properties";
        let call = self
            .bus
            .call_method(Some(SERVER), path, Some(properties), "Get", &body);
        let value: OwnedVariant = call.await.ok()?.body().deserialize().ok()?;
        T::try_from(value).ok()
    }

    async fn setting(&self, schema: &str, key: &str) -> Option<String> {
        let mut gsettings = tokio::process::Command::new(&self.gsettings);
        let output = gsettings
            .args(["get", schema, key])
            .kill_on_drop(true)
            .output();
        // One that hangs must not keep every later notification waiting.
        let output = tokio::time::timeout(UNANSWERED, output).await.ok()?.ok()?;
        let value = String::from_utf8(output.stdout).ok()?;
        output.status.success().then(|| value.trim().to_string())
    }
}

/// Where GNOME keeps what is set for an application (gnome-shell
/// js/ui/messageTray.js, `_canonicalizeId`).
fn gnome_path(app_id: &str) -> String {
    let mut id = String::new();
    for c in app_id.trim_end_matches(".desktop").chars() {
        let c = c.to_ascii_lowercase();
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if c != '-' || !id.ends_with('-') {
            id.push(c);
        }
    }
    format!("/org/gnome/desktop/notifications/application/{id}/")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::plugins::desktop_popup::fake::Desktop;
    use crate::utils::test_support::write_program;

    /// Answers for swaync, dunst, mako and xfconf.
    struct Other(bool);

    #[zbus::interface(name = "org.erikreider.swaync.cc")]
    impl Other {
        fn get_dnd(&self) -> bool {
            self.0
        }
    }

    struct Dunst(bool);

    #[zbus::interface(name = "org.dunstproject.cmd0")]
    impl Dunst {
        #[zbus(property, name = "paused")]
        fn paused(&self) -> bool {
            self.0
        }
    }

    struct Mako(Vec<String>);

    #[zbus::interface(name = "fr.emersion.Mako")]
    impl Mako {
        #[zbus(property)]
        fn modes(&self) -> Vec<String> {
            self.0.clone()
        }
    }

    struct Xfconf(bool);

    #[zbus::interface(name = "org.xfce.Xfconf")]
    impl Xfconf {
        fn get_property(&self, channel: &str, name: &str) -> zbus::wire::OwnedVariant {
            assert_eq!((channel, name), ("xfce4-notifyd", "/do-not-disturb"));
            self.0.into()
        }
    }

    /// A desktop of this name and vendor, and one to ask it.
    async fn desktop(name: &str, vendor: &str) -> (Desktop, Quiet) {
        let desktop = Desktop::start().await;
        desktop.is(name, vendor, false);
        let quiet = Quiet {
            gsettings: "/no/such/gsettings".into(),
            ..Quiet::new(desktop.connect().await)
        };
        (desktop, quiet)
    }

    #[tokio::test]
    async fn plasma_says_it_is_inhibited() {
        let (desktop, quiet) = desktop("Plasma", "KDE").await;
        assert!(!quiet.keeps(None).await);
        desktop.is("Plasma", "KDE", true);
        assert!(quiet.keeps(None).await);
    }

    #[tokio::test]
    async fn those_with_a_service_of_their_own_are_asked_there() {
        for on in [false, true] {
            let (desktop, quiet) = desktop("SwayNotificationCenter", "ErikReider").await;
            let bus = desktop.server();
            let path = "/org/erikreider/swaync/cc";
            bus.object_server().at(path, Other(on)).await.unwrap();
            bus.request_name("org.erikreider.swaync.cc").await.unwrap();
            assert_eq!(quiet.keeps(None).await, on, "swaync");

            desktop.is("dunst", "knopwob", false);
            bus.object_server().at(PATH, Dunst(on)).await.unwrap();
            assert_eq!(quiet.keeps(None).await, on, "dunst");

            desktop.is("mako", "emersion", false);
            let mode = if on { "do-not-disturb" } else { "work" };
            let modes = vec!["default".to_string(), mode.to_string()];
            let path = "/fr/emersion/Mako";
            bus.object_server().at(path, Mako(modes)).await.unwrap();
            assert_eq!(quiet.keeps(None).await, on, "mako");

            desktop.is("Xfce Notify Daemon", "Xfce", false);
            let path = "/org/xfce/Xfconf";
            bus.object_server().at(path, Xfconf(on)).await.unwrap();
            bus.request_name("org.xfce.Xfconf").await.unwrap();
            assert_eq!(quiet.keeps(None).await, on, "xfce");
        }
    }

    #[tokio::test]
    async fn gnome_and_its_relatives_have_settings() {
        let temp = tempfile::tempdir().unwrap();
        let gsettings = temp.path().join("gsettings");
        let says = |schema: &str, key: &str, value: &str| {
            let when = format!("[ \"$*\" = \"get {schema} {key}\" ]");
            write_program(
                &gsettings,
                &format!("#!/bin/sh\nif {when}; then echo {value}; else echo true; fi\n"),
            );
        };
        let notifications = "org.gnome.desktop.notifications";
        let mail = format!(
            "{notifications}.application:/org/gnome/desktop/notifications/application/org-x-mail/"
        );
        let app = Some("org.x.Mail");
        let (desktop, mut quiet) = desktop("gnome-shell", "GNOME").await;
        assert!(!quiet.keeps(app).await, "nothing to ask");
        quiet.gsettings = gsettings.clone();
        says(notifications, "show-banners", "true");
        assert!(!quiet.keeps(app).await);
        says(notifications, "show-banners", "false");
        assert!(quiet.keeps(None).await);
        says(&mail, "enable", "false");
        assert!(quiet.keeps(app).await);
        assert!(!quiet.keeps(Some("org.x.Chat")).await);
        assert!(!quiet.keeps(None).await);

        desktop.is("cinnamon", "GNOME", false);
        let key = "display-notifications";
        says("org.cinnamon.desktop.notifications", key, "true");
        assert!(!quiet.keeps(None).await);
        says("org.cinnamon.desktop.notifications", key, "false");
        assert!(quiet.keeps(None).await);

        desktop.is("Notification Daemon", "MATE", false);
        let schema = "org.mate.NotificationDaemon";
        says(schema, "do-not-disturb", "false");
        assert!(!quiet.keeps(None).await);
        says(schema, "do-not-disturb", "true");
        assert!(quiet.keeps(None).await);
    }

    #[test]
    fn an_application_has_a_place_in_the_settings() {
        for (id, place) in [
            ("org.gnome.Nautilus.desktop", "org-gnome-nautilus"),
            ("a--b__c", "a-b-c"),
        ] {
            let path = format!("/org/gnome/desktop/notifications/application/{place}/");
            assert_eq!(gnome_path(id), path);
        }
    }
}
