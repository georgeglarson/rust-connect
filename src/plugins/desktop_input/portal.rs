//! Input that the user of the desktop allows
//!
//! Single Responsibility: hand input to GNOME, Plasma and others over
//! `org.freedesktop.portal.RemoteDesktop`. The desktop asks its user the
//! first time, and remembers the answer.
//!
//! The portal has calls for input, and can open a connection for it
//! (`sender`); after that it refuses the calls. Plasma looks up a character
//! from a call among the keys of one layout, whichever is in use, so there
//! it goes over the connection. GNOME types any character from a call, and
//! takes no text over the connection.

use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use evdev::KeyCode;
use futures::StreamExt;
use tracing::{debug, info, warn};
use xkbcommon::xkb;
use zbus::export::serde::Serialize;
use zbus::wire::{DynamicType, ObjectPath, OwnedVariant, Variant};

use super::characters::Characters;
use super::compositor::is_button;
use super::layout::Layout;
use super::sender::{Listener, Sender};
use super::{press, Desktop, Modifiers};
use crate::utils::portal::{ask, end, PATH, PORTAL};
use crate::utils::screens::Screen;

const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";

/// A desktop that does not answer for this long is stuck.
const STUCK: Duration = Duration::from_secs(2);

pub(super) const KEYBOARD: u32 = 1;
pub(super) const POINTER: u32 = 2;
const KEYBOARD_AND_POINTER: u32 = KEYBOARD | POINTER;

const SESSION: &str = "org.freedesktop.portal.Session";

const KEYBOARD_LAYOUTS: &str = "org.kde.KeyboardLayouts";
const KEYBOARD_SERVICE: &str = "org.kde.keyboard";
/// The layout in use is not known.
const UNKNOWN: u64 = u64::MAX;

/// Somebody who said no is not asked again at the next movement.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(crate) struct Portal {
    bus: zbus::Connection,
    runtime: tokio::runtime::Handle,
    /// What spares the user the question the next time.
    token: PathBuf,
    state: Arc<Mutex<State>>,
    answered: Arc<Condvar>,
    /// Which key types what, for where the desktop does not look.
    characters: Arc<Mutex<Characters>>,
    /// Which of the layouts of the keyboard is in use, where Plasma says.
    layout: Arc<AtomicU64>,
}

enum State {
    Closed {
        since: Option<Instant>,
    },
    Asking,
    /// With what the user allows of it, and the portal's session.
    Open(Session, u32, ObjectPath<'static>),
}

struct Opened {
    session: Session,
    allowed: u32,
    path: ObjectPath<'static>,
    listener: Option<Listener>,
}

#[derive(Clone)]
enum Session {
    Calls(ObjectPath<'static>),
    Connection(Arc<Mutex<Sender>>),
}

type Options = HashMap<&'static str, Variant<'static>>;

impl Portal {
    /// `None` when this desktop has none that takes keys and movements.
    pub(crate) async fn find(
        bus: zbus::Connection,
        token: PathBuf,
        characters: Characters,
    ) -> Option<Self> {
        let properties = zbus::fdo::PropertiesProxy::new(&bus, PORTAL, PATH);
        let interface = REMOTE_DESKTOP.try_into().ok()?;
        let kinds = properties.await.ok()?;
        let kinds = kinds.get(interface, "AvailableDeviceTypes").await.ok()?;
        let kinds = u32::try_from(kinds).ok()?;
        if kinds & KEYBOARD_AND_POINTER != KEYBOARD_AND_POINTER {
            return None;
        }
        let layout = Arc::new(AtomicU64::new(UNKNOWN));
        tokio::spawn(follow_layout(bus.clone(), layout.clone()));
        Some(Self {
            bus,
            runtime: tokio::runtime::Handle::current(),
            token,
            state: Arc::new(Mutex::new(State::Closed { since: None })),
            answered: Arc::default(),
            characters: Arc::new(Mutex::new(characters)),
            layout,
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
    /// later. Somebody who has agreed before is not asked, so that is waited
    /// for.
    fn session(&self, kind: u32) -> Option<Session> {
        let mut state = self.lock();
        match &*state {
            State::Open(session, allowed, _) => {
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
            match opened {
                Ok(Opened {
                    session,
                    allowed,
                    path,
                    listener,
                }) => {
                    info!(event = "input_allowed", "The desktop takes input from devices");
                    let heard = match &session {
                        Session::Connection(sender) => Some(Arc::downgrade(sender)),
                        Session::Calls(_) => None,
                    };
                    *this.lock() = State::Open(session, allowed, path);
                    // Once it is there: an end it hears is the end of this one.
                    if let (Some(listener), Some(heard)) = (listener, heard) {
                        this.listen(listener, heard);
                    }
                }
                Err(e) => {
                    warn!(error = %e, event = "input_not_allowed", "The desktop takes no input from devices");
                    *this.lock() = State::Closed { since };
                }
            }
            this.answered.notify_all();
        });
        if self.token.exists() {
            let wait = self
                .answered
                .wait_timeout_while(state, STUCK, |s| matches!(s, State::Asking));
            state = wait.unwrap_or_else(PoisonError::into_inner).0;
        }
        match &*state {
            State::Open(session, allowed, _) if allowed & kind != 0 => Some(session.clone()),
            _ => None,
        }
    }

    /// Whether all input of this kind has to go this way. What goes another
    /// way at the same time would overtake it, or be overtaken.
    pub(super) fn has_connection(&self, kind: u32) -> bool {
        match &*self.lock() {
            State::Open(Session::Connection(_), allowed, _) => allowed & kind != 0,
            _ => false,
        }
    }

    async fn open(&self) -> zbus::Result<Opened> {
        let (path, allowed) = self.start().await?;
        let calls = |path: ObjectPath<'static>, allowed| Opened {
            session: Session::Calls(path.clone()),
            allowed,
            path,
            listener: None,
        };
        if !self.is_plasma().await {
            return Ok(calls(path, allowed));
        }
        match self.connect(&path).await {
            Ok(Some((sender, listener))) => Ok(Opened {
                session: Session::Connection(Arc::new(Mutex::new(sender))),
                allowed,
                path,
                listener: Some(listener),
            }),
            Ok(None) => Ok(calls(path, allowed)),
            Err(e) => {
                warn!(error = %e, event = "input_connection_failed", "The connection for input does not work; using calls");
                // This one takes no calls any more.
                end_session(&self.bus, &path).await;
                let (path, allowed) = self.start().await?;
                Ok(calls(path, allowed))
            }
        }
    }

    /// Asks the user, unless they have agreed before.
    async fn start(&self) -> zbus::Result<(ObjectPath<'static>, u32)> {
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

    /// `None` where there are only the calls.
    async fn connect(
        &self,
        session: &ObjectPath<'static>,
    ) -> zbus::Result<Option<(Sender, Listener)>> {
        let body = (session, Options::new());
        let connect = self
            .bus
            .call_method(
                Some(PORTAL),
                PATH,
                Some(REMOTE_DESKTOP),
                "ConnectToEIS",
                &body,
            )
            .await;
        let socket = match connect {
            Ok(reply) => reply.body().deserialize::<zbus::wire::OwnedFd>()?,
            Err(e) => {
                // An older one, which takes the calls.
                debug!(error = %e, event = "input_no_connection", "The desktop opens no connection for input");
                return Ok(None);
            }
        };
        let opened = Sender::over(socket.into()).await;
        opened.map(Some).map_err(|e| failure(&e.to_string()))
    }

    fn listen(&self, listener: Listener, heard: Weak<Mutex<Sender>>) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = listener.listen(heard.clone()).await {
                this.has_ended(&heard, &e);
            }
        });
    }

    fn has_ended(&self, sender: &Weak<Mutex<Sender>>, why: &Error) {
        let mut state = self.lock();
        let is_it = match &*state {
            State::Open(Session::Connection(ours), ..) => sender.ptr_eq(&Arc::downgrade(ours)),
            _ => false,
        };
        if is_it {
            info!(error = %why, event = "input_ended", "The desktop takes no more input from devices");
            self.close(&mut state);
        }
    }

    /// Not to be asked again at once. The portal's session goes too: it
    /// would stay open as long as this program runs.
    fn close(&self, state: &mut State) {
        let since = Some(Instant::now());
        if let State::Open(.., path) = std::mem::replace(state, State::Closed { since }) {
            let bus = self.bus.clone();
            self.runtime
                .spawn(async move { end_session(&bus, &path).await });
        }
    }

    async fn is_plasma(&self) -> bool {
        let Ok(names) = zbus::fdo::DBusProxy::new(&self.bus).await else {
            return false;
        };
        let Ok(kwin) = "org.kde.KWin".try_into() else {
            return false;
        };
        names.name_has_owner(kwin).await.unwrap_or(false)
    }

    /// Which of the layouts of the keyboard is in use, where Plasma says.
    /// Typing waits for nobody to say it.
    pub(super) fn active_layout(&self) -> Option<u32> {
        u32::try_from(self.layout.load(Ordering::SeqCst)).ok()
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
        let called = self.runtime.block_on(call);
        self.unless_over(called.map(drop).map_err(Error::other))
    }

    /// Ends what does not work any more: the user has taken it back, most
    /// likely.
    fn unless_over<T>(&self, done: Result<T>) -> Result<T> {
        if done.is_err() {
            self.close(&mut self.lock());
        }
        done
    }

    fn over<T>(
        &self,
        sender: &Mutex<Sender>,
        send: impl FnOnce(&mut Sender) -> Result<T>,
    ) -> Result<T> {
        let sent = send(&mut sender.lock().unwrap_or_else(PoisonError::into_inner));
        self.unless_over(sent)
    }

    /// Type what no key is sure to type. False as long as the user has not
    /// agreed, and where the desktop cannot.
    pub(super) fn type_it(&self, ch: char, held: Modifiers) -> Result<bool> {
        match self.session(KEYBOARD) {
            None => Ok(false),
            Some(Session::Calls(session)) => self.call_for(&session, ch, held),
            // These have the same key everywhere.
            Some(Session::Connection(sender)) if ch == '\n' || ch == '\t' => {
                let Some(key) = Layout::us().key(ch) else {
                    return Ok(false);
                };
                self.over(&sender, |sender| all_of(sender, &press(key, held)))
                    .map(|()| true)
            }
            // Text is no shortcut.
            Some(Session::Connection(_)) if ch.is_control() || held != Modifiers::default() => {
                Ok(false)
            }
            Some(Session::Connection(sender)) => self.over(&sender, |sender| sender.text(ch)),
        }
    }

    fn call_for(&self, session: &ObjectPath<'_>, ch: char, held: Modifiers) -> Result<bool> {
        let sym = match ch {
            '\n' => xkb::keysyms::KEY_Return,
            '\t' => xkb::keysyms::KEY_Tab,
            ch => xkb::utf32_to_keysym(ch.into()).raw(),
        };
        let held: Vec<KeyCode> = held.keys().collect();
        // All of it also when some fails: no key is to stay down.
        let mut all = Ok(());
        for key in &held {
            all = all.and(self.key(session, *key, true));
        }
        for pressed in [1u32, 0] {
            let event = (session, Options::new(), sym.cast_signed(), pressed);
            all = all.and(self.notify("NotifyKeyboardKeysym", &event));
        }
        for key in held {
            all = all.and(self.key(session, key, false));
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

async fn end_session(bus: &zbus::Connection, path: &ObjectPath<'_>) {
    if let Err(e) = end(bus, path, SESSION, "Close", &()).await {
        debug!(error = %e, event = "input_session_stays", "Cannot close the session for input");
    }
}

/// Keeps `active` to the layout in use, as Plasma says when it changes.
async fn follow_layout(bus: zbus::Connection, active: Arc<AtomicU64>) {
    let Ok(names) = zbus::fdo::DBusProxy::new(&bus).await else {
        return;
    };
    let rules = [
        zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(KEYBOARD_SERVICE)
            .interface(KEYBOARD_LAYOUTS)
            .member("layoutChanged")
            .build(),
        zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .arg(0, KEYBOARD_SERVICE)
            .build(),
    ];
    let mut messages = zbus::MessageStream::from(&bus);
    for rule in rules {
        let added = match rule {
            Ok(rule) => names.add_match_rule(rule).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = added {
            debug!(error = %e, event = "layout_not_followed", "Cannot follow the keyboard layout in use");
            return;
        }
    }
    active.store(layout_in_use(&bus).await, Ordering::SeqCst);
    while let Some(Ok(message)) = messages.next().await {
        let header = message.header();
        let member = header.member().map(|member| member.as_str());
        match (header.interface().map(|i| i.as_str()), member) {
            (Some(KEYBOARD_LAYOUTS), Some("layoutChanged")) => {
                if let Ok(index) = message.body().deserialize::<u32>() {
                    active.store(index.into(), Ordering::SeqCst);
                }
            }
            (Some("org.freedesktop.DBus"), Some("NameOwnerChanged")) => {
                active.store(UNKNOWN, Ordering::SeqCst);
                active.store(layout_in_use(&bus).await, Ordering::SeqCst);
            }
            _ => {}
        }
    }
}

async fn layout_in_use(bus: &zbus::Connection) -> u64 {
    let call = bus.call_method(
        Some(KEYBOARD_SERVICE),
        "/Layouts",
        Some(KEYBOARD_LAYOUTS),
        "getLayout",
        &(),
    );
    // A desktop that is stuck says nothing.
    let Ok(Ok(reply)) = tokio::time::timeout(STUCK, call).await else {
        return UNKNOWN;
    };
    reply.body().deserialize::<u32>().map_or(UNKNOWN, u64::from)
}

pub(super) fn kind_of(key: KeyCode) -> u32 {
    if is_button(key) {
        POINTER
    } else {
        KEYBOARD
    }
}

/// All of them also when some fail: no key is to stay down.
fn all_of(sender: &mut Sender, keys: &[(KeyCode, bool)]) -> Result<()> {
    let mut all = Ok(());
    for (key, pressed) in keys {
        all = all.and(sender.key(*key, *pressed).map(drop));
    }
    all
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
            all = all.and(match self.session(kind_of(*key)) {
                None => Ok(()),
                Some(Session::Calls(session)) => self.key(&session, *key, *pressed),
                Some(Session::Connection(sender)) => {
                    self.over(&sender, |sender| all_of(sender, &[(*key, *pressed)]))
                }
            });
        }
        all
    }

    fn wheel(&mut self, horizontal: bool, clicks: i32) -> Result<()> {
        let Some(session) = self.session(POINTER) else {
            return Ok(());
        };
        // Down is the positive direction here.
        let clicks = if horizontal { clicks } else { -clicks };
        let session = match session {
            Session::Calls(session) => session,
            Session::Connection(sender) => {
                let (right, down) = if horizontal { (clicks, 0) } else { (0, clicks) };
                let sent = self.over(&sender, |sender| sender.wheel(right, down));
                return sent.map(drop);
            }
        };
        let event = (&session, Options::new(), u32::from(horizontal), clicks);
        self.notify("NotifyPointerAxisDiscrete", &event)
    }

    fn move_by(&mut self, dx: i32, dy: i32) -> Result<()> {
        let Some(session) = self.session(POINTER) else {
            return Ok(());
        };
        let session = match session {
            Session::Calls(session) => session,
            Session::Connection(sender) => {
                let sent = self.over(&sender, |sender| sender.move_by(dx, dy));
                return sent.map(drop);
            }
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
        let can_be_typed = !ch.is_control() || ch == '\n' || ch == '\t';
        let sender = match self.session(KEYBOARD) {
            // One that came too early could have been typed.
            None => return Ok(can_be_typed),
            Some(Session::Calls(session)) => {
                return self.call_for(&session, ch, held).map(|_| can_be_typed);
            }
            Some(Session::Connection(sender)) => sender,
        };
        let (key, is_sure) = {
            let characters = self.characters.lock();
            let mut characters = characters.unwrap_or_else(PoisonError::into_inner);
            characters.find(ch, || self.active_layout())
        };
        // A key also reaches programs that do not take text.
        let Some(key) = key else {
            return self.type_it(ch, held);
        };
        if !is_sure && self.type_it(ch, held)? {
            return Ok(true);
        }
        self.over(&sender, |sender| all_of(sender, &press(key, held)))
            .map(|()| true)
    }
}
