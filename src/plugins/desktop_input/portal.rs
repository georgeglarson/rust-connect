//! Input that the user of the desktop allows
//!
//! Single Responsibility: hand input to GNOME, Plasma and others over
//! `org.freedesktop.portal.RemoteDesktop`. The desktop asks its user the
//! first time, and remembers the answer.

use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use evdev::KeyCode;
use tracing::{info, warn};
use xkbcommon::xkb;
use zbus::export::serde::Serialize;
use zbus::wire::{DynamicType, ObjectPath, OwnedVariant, Variant};

use super::compositor::is_button;
use super::{Desktop, Modifiers};
use crate::utils::portal::{ask, PATH, PORTAL};
use crate::utils::screens::Screen;

const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";

const KEYBOARD: u32 = 1;
const POINTER: u32 = 2;
const KEYBOARD_AND_POINTER: u32 = KEYBOARD | POINTER;

/// Somebody who said no is not asked again at the next movement.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(crate) struct Portal {
    bus: zbus::Connection,
    runtime: tokio::runtime::Handle,
    /// What spares the user the question the next time.
    token: PathBuf,
    state: Arc<Mutex<State>>,
}

enum State {
    Closed {
        since: Option<Instant>,
    },
    Asking,
    /// With what the user allows of it.
    Open(ObjectPath<'static>, u32),
}

type Options = HashMap<&'static str, Variant<'static>>;

impl Portal {
    /// `None` when this desktop has none that takes keys and movements.
    pub(crate) async fn find(bus: zbus::Connection, token: PathBuf) -> Option<Self> {
        let properties = zbus::fdo::PropertiesProxy::new(&bus, PORTAL, PATH);
        let interface = REMOTE_DESKTOP.try_into().ok()?;
        let kinds = properties.await.ok()?;
        let kinds = kinds.get(interface, "AvailableDeviceTypes").await.ok()?;
        let kinds = u32::try_from(kinds).ok()?;
        (kinds & KEYBOARD_AND_POINTER == KEYBOARD_AND_POINTER).then(|| Self {
            bus,
            runtime: tokio::runtime::Handle::current(),
            token,
            state: Arc::new(Mutex::new(State::Closed { since: None })),
        })
    }

    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        matches!(&*self.lock(), State::Open(..))
    }

    #[cfg(test)]
    pub(super) fn is_asking(&self) -> bool {
        matches!(&*self.lock(), State::Asking)
    }

    #[cfg(test)]
    pub(super) fn a_minute_later(&self) {
        let since = Instant::now().checked_sub(ASK_AGAIN_AFTER);
        *self.lock() = State::Closed { since };
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session, when the user has agreed to input of this kind. Asks
    /// them if they have not been: what comes before they answer is not for
    /// later.
    fn session(&self, kind: u32) -> Option<ObjectPath<'static>> {
        let mut state = self.lock();
        match &*state {
            State::Open(session, allowed) => {
                return (allowed & kind != 0).then(|| session.clone());
            }
            State::Asking => return None,
            State::Closed { since } => {
                if since.is_some_and(|since| since.elapsed() < ASK_AGAIN_AFTER) {
                    return None;
                }
            }
        }
        *state = State::Asking;
        let this = self.clone();
        self.runtime.spawn(async move {
            let opened = this.open().await;
            let since = Some(Instant::now());
            *this.lock() = match opened {
                Ok((session, allowed)) => {
                    info!(event = "input_allowed", "The desktop takes input from devices");
                    State::Open(session, allowed)
                }
                Err(e) => {
                    warn!(error = %e, event = "input_not_allowed", "The desktop takes no input from devices");
                    State::Closed { since }
                }
            };
        });
        None
    }

    async fn open(&self) -> zbus::Result<(ObjectPath<'static>, u32)> {
        let options = Options::from([("session_handle_token", unique().into())]);
        let mut made = self.agreed("CreateSession", options).await?;
        let session = made.remove("session_handle");
        let session = session.map(String::try_from).transpose()?;
        let session = session.ok_or_else(|| failure("there is no session"))?;
        let session = ObjectPath::try_from(session)?;

        let mut options = Options::from([
            ("types", KEYBOARD_AND_POINTER.into()),
            // Until the user takes it back.
            ("persist_mode", 2u32.into()),
        ]);
        if let Ok(token) = tokio::fs::read_to_string(&self.token).await {
            options.insert("restore_token", token.into());
        }
        self.agreed("SelectDevices", (session.clone(), options))
            .await?;
        let start = (session.clone(), "", Options::new());
        let mut started = self.agreed("Start", start).await?;
        let allowed = started.remove("devices").map(u32::try_from).transpose()?;
        let allowed = allowed.unwrap_or_default() & KEYBOARD_AND_POINTER;
        if allowed == 0 {
            return Err(failure("neither keys nor movements are allowed"));
        }
        // Each is good for one time.
        let token = started.remove("restore_token").map(String::try_from);
        if let Some(Ok(token)) = token {
            if let Err(e) = crate::utils::replace_file::replace_file(&self.token, &token) {
                warn!(error = %e, event = "input_token_not_kept", "The desktop will ask again after a restart");
            }
        }
        Ok((session, allowed))
    }

    async fn agreed<B>(
        &self,
        method: &'static str,
        body: B,
    ) -> zbus::Result<HashMap<String, OwnedVariant>>
    where
        B: Serialize + DynamicType + Send + Sync + 'static,
    {
        match ask(&self.bus, REMOTE_DESKTOP, method, body).await? {
            (0, results) => Ok(results),
            (1, _) => Err(failure("the user does not want it")),
            _ => Err(failure("the question was not answered")),
        }
    }

    fn notify<B>(&self, method: &str, body: &B) -> Result<()>
    where
        B: Serialize + DynamicType,
    {
        let call = self
            .bus
            .call_method(Some(PORTAL), PATH, Some(REMOTE_DESKTOP), method, body);
        let Err(e) = self.runtime.block_on(call) else {
            return Ok(());
        };
        // The user has taken it back, most likely.
        let since = Some(Instant::now());
        *self.lock() = State::Closed { since };
        Err(Error::other(e))
    }

    /// False as long as the user has not agreed.
    pub(super) fn type_it(&self, ch: char, held: Modifiers) -> Result<bool> {
        let Some(session) = self.session(KEYBOARD) else {
            return Ok(false);
        };
        let sym = match ch {
            '\n' => xkb::keysyms::KEY_Return,
            '\t' => xkb::keysyms::KEY_Tab,
            ch => xkb::utf32_to_keysym(ch.into()).raw(),
        };
        let held: Vec<KeyCode> = held.keys().collect();
        // All of it also when some fails: no key is to stay down.
        let mut all = Ok(());
        for key in &held {
            all = all.and(self.key(&session, *key, true));
        }
        for pressed in [1u32, 0] {
            let event = (&session, Options::new(), sym.cast_signed(), pressed);
            all = all.and(self.notify("NotifyKeyboardKeysym", &event));
        }
        for key in held {
            all = all.and(self.key(&session, key, false));
        }
        all.map(|()| true)
    }

    fn key(&self, session: &ObjectPath<'_>, key: KeyCode, pressed: bool) -> Result<()> {
        let method = if is_button(key) {
            "NotifyPointerButton"
        } else {
            "NotifyKeyboardKeycode"
        };
        let event = (
            session,
            Options::new(),
            i32::from(key.0),
            u32::from(pressed),
        );
        self.notify(method, &event)
    }
}

fn unique() -> String {
    format!("rust_connect_{:x}", rand::random::<u64>())
}

fn failure(why: &str) -> zbus::Error {
    zbus::Error::Failure(why.to_string())
}

impl Desktop for Portal {
    fn keys(&mut self, keys: &[(KeyCode, bool)]) -> Result<()> {
        let mut all = Ok(());
        for (key, pressed) in keys {
            let kind = if is_button(*key) { POINTER } else { KEYBOARD };
            if let Some(session) = self.session(kind) {
                all = all.and(self.key(&session, *key, *pressed));
            }
        }
        all
    }

    fn wheel(&mut self, horizontal: bool, clicks: i32) -> Result<()> {
        let Some(session) = self.session(POINTER) else {
            return Ok(());
        };
        // Down is the positive direction here.
        let clicks = if horizontal { clicks } else { -clicks };
        let event = (&session, Options::new(), u32::from(horizontal), clicks);
        self.notify("NotifyPointerAxisDiscrete", &event)
    }

    fn move_by(&mut self, dx: i32, dy: i32) -> Result<()> {
        let Some(session) = self.session(POINTER) else {
            return Ok(());
        };
        let event = (&session, Options::new(), f64::from(dx), f64::from(dy));
        self.notify("NotifyPointerMotion", &event)
    }

    /// The portal has a call for this only while a screen is shared. So
    /// into the corner, which is as far as it goes, and on from there.
    fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        const FAR: i32 = 1 << 16;
        let screens = crate::utils::screens::of_this_computer()?;
        let all = Screen::around(&screens).ok_or(ErrorKind::NotFound)?;
        let way = |at: i32, size: i32| {
            (i64::from(at) * i64::from(size) / i64::from(super::FULL_WIDTH)) as i32
        };
        self.move_by(-FAR, -FAR)?;
        self.move_by(way(x, all.width), way(y, all.height))
    }

    fn character(&mut self, ch: char, held: Modifiers) -> Result<bool> {
        // One that came too early could have been typed.
        self.type_it(ch, held)
            .map(|_| !ch.is_control() || ch == '\n' || ch == '\t')
    }
}
