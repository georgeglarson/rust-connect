//! What the desktop asks its user for a program
//!
//! Single Responsibility: make a request of the desktop portal, and wait for
//! what the user answers.

use std::collections::HashMap;

use futures::StreamExt;
use tracing::debug;
use zbus::export::serde::Serialize;
use zbus::wire::{DynamicType, OwnedObjectPath, OwnedVariant, Variant};

pub(crate) const PORTAL: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PATH: &str = "/org/freedesktop/portal/desktop";
/// Started for a program before its desktop is there, the portal waits for
/// parts that cannot start yet, and every program that needs it waits as well.
const NO_DESKTOP: &str = "there is no desktop yet";
const REQUEST: &str = "org.freedesktop.portal.Request";
/// The name of the installed `.desktop` file: the desktop shows its name and
/// icon, and keeps what it allows under it. GNOME takes none without a dot.
pub(crate) const APP_ID: &str = "io.github.georgeglarson.RustConnect";

/// Whether the user agreed (0), refused (1), or it ended otherwise; and what
/// they chose.
pub(crate) type Answer = (u32, HashMap<String, OwnedVariant>);

/// The bus, for what asks the portal without the user having done anything.
pub(crate) async fn session_bus() -> zbus::Result<zbus::Connection> {
    bus_with(|name| std::env::var(name).ok()).await
}

async fn bus_with(set: impl Fn(&str) -> Option<String>) -> zbus::Result<zbus::Connection> {
    let is_set = |name| set(name).is_some_and(|value| !value.is_empty());
    if !is_set("WAYLAND_DISPLAY") && !is_set("DISPLAY") {
        return Err(zbus::Error::Failure(NO_DESKTOP.to_string()));
    }
    zbus::Connection::session().await
}

/// Say who we are, or the desktop asks its user about "an unidentifiable
/// application". It only counts before anything else is asked for on this
/// connection. Without an installed `.desktop` file the portal refuses, and
/// answers all the same.
pub(crate) async fn introduce(bus: &zbus::Connection) {
    let registry = "org.freedesktop.host.portal.Registry";
    let no_options = HashMap::<&str, Variant<'_>>::new();
    let named = bus
        .call_method(
            Some(PORTAL),
            PATH,
            Some(registry),
            "Register",
            &(APP_ID, no_options),
        )
        .await;
    if let Err(error) = named {
        debug!(error = %error, event = "portal_not_registered", "The portal does not know this program by name, or knows it already");
    }
}

/// Call a method that answers through a request object. The user may take as
/// long as they like: it is over without an answer only when the portal is
/// gone, and the question goes away when this is dropped, also before the
/// portal has said which it is.
pub(crate) async fn ask<B>(
    bus: &zbus::Connection,
    interface: &'static str,
    method: &'static str,
    body: B,
) -> zbus::Result<Answer>
where
    B: Serialize + DynamicType + Send + Sync + 'static,
{
    // Each time, as a portal that was started anew has forgotten.
    introduce(bus).await;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL)
        .interface(REQUEST)
        .member("Response")
        .build()?;
    // Before there is anything to answer.
    let answers = zbus::MessageStream::for_match_rule(rule, bus, None).await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .arg(0, PORTAL)
        .build()?;
    let owners = zbus::MessageStream::for_match_rule(rule, bus, None).await?;
    let mut heard = futures::stream::select(answers, owners);
    let bus = bus.clone();
    // Goes on when this is dropped, and then drops the question.
    let asked = tokio::spawn(async move {
        let reply = bus
            .call_method(Some(PORTAL), PATH, Some(interface), method, &body)
            .await?;
        let portal = reply.header().sender().map(|name| name.to_owned());
        let question = Question {
            request: reply.body().deserialize()?,
            bus,
            is_open: true,
        };
        zbus::Result::Ok((portal, question))
    });
    let (portal, mut question) = asked
        .await
        .map_err(|e| zbus::Error::Failure(e.to_string()))??;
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
        if header.sender() != portal.as_ref() || header.path() != Some(&*question.request) {
            continue;
        }
        question.is_open = false;
        return answer.body().deserialize();
    }
    Err(zbus::Error::Failure("the dialog is gone".to_string()))
}

/// Have the portal end something of ours. One that is gone has nothing left
/// to end, and called for that it would come back: at the end of a session
/// it then holds on to what is left of it.
pub(crate) async fn end<B>(
    bus: &zbus::Connection,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<()>
where
    B: Serialize + DynamicType,
{
    let portal = zbus::proxy::Proxy::new(bus, PORTAL, path, interface).await?;
    let flags = zbus::proxy::MethodFlags::NO_AUTO_START;
    portal
        .call_with_flags::<_, _, ()>(method, flags, body)
        .await
        .map(|_| ())
}

/// Goes away when nobody waits for its answer any more.
struct Question {
    request: OwnedObjectPath,
    bus: zbus::Connection,
    is_open: bool,
}

impl Drop for Question {
    fn drop(&mut self) {
        if !self.is_open {
            return;
        }
        let (bus, request) = (self.bus.clone(), self.request.clone());
        tokio::spawn(async move {
            let _ = end(&bus, request.as_str(), REQUEST, "Close", &()).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn refused(set: &'static [(&str, &str)]) -> bool {
        let value = |name: &str| set.iter().find(|(n, _)| *n == name);
        let bus = bus_with(|name| value(name).map(|(_, v)| (*v).to_string()));
        let refused = bus.await;
        refused.is_err_and(|e| e.to_string().contains(NO_DESKTOP))
    }

    #[tokio::test]
    async fn the_portal_is_left_alone_until_there_is_a_desktop() {
        assert!(refused(&[]).await);
        assert!(refused(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", "")]).await);
        assert!(!refused(&[("WAYLAND_DISPLAY", "wayland-0")]).await);
        assert!(!refused(&[("DISPLAY", ":0")]).await);
    }
}
