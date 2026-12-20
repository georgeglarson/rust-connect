//! Input over a connection of its own
//!
//! Single Responsibility: send keys, movements and text to a desktop that
//! has agreed to it, over the protocol of libei. Unlike the calls of the
//! portal it can take text as it is, whichever keys there are.

use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, PoisonError, Weak};
use std::time::Duration;

use evdev::KeyCode;
use reis::ei::{self, button::ButtonState, keyboard::KeyState};
use reis::handshake::EiHandshaker;
use reis::{Interface, PendingRequestResult};
use tokio::io::Interest;
use tokio::sync::oneshot;

use super::compositor::is_button;

/// A desktop that does not answer for this long is stuck.
const STUCK: Duration = Duration::from_secs(5);

/// What one click of a wheel is, here as in the kernel.
const CLICK: i32 = 120;

/// What to have from a seat.
const WANTED: [&str; 5] = [
    ei::Pointer::NAME,
    ei::Button::NAME,
    ei::Scroll::NAME,
    ei::Keyboard::NAME,
    ei::Text::NAME,
];

pub(super) struct Sender {
    context: ei::Context,
    connection: ei::Connection,
    /// Of the last thing the desktop said, where it counts them.
    serial: u32,
    /// How often a device began to send.
    sequence: u32,
    /// What can be had from each seat, until it has said all of it.
    seats: HashMap<ei::Seat, u64>,
    devices: HashMap<ei::Device, Device>,
    /// It has said which devices there are.
    all_said: bool,
    /// Its end tells the `Listener`.
    _in_use: oneshot::Sender<()>,
}

/// Hears what the desktop says while nothing is sent. Nobody else would, and
/// a desktop that is not heard ends the connection at some point.
pub(super) struct Listener {
    socket: tokio::net::UnixStream,
    unused: oneshot::Receiver<()>,
}

impl Listener {
    /// Until nobody has the sender any more, or, with an error, the desktop
    /// has ended it.
    pub async fn listen(mut self, sender: Weak<Mutex<Sender>>) -> Result<()> {
        loop {
            // An end read while it opened still counts as readable.
            tokio::select! {
                _ = &mut self.unused => return Ok(()),
                readable = self.socket.readable() => readable?,
            }
            let Some(sender) = sender.upgrade() else {
                return Ok(());
            };
            all_read(&self.socket, || {
                sender
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .catch_up()
            })?;
        }
    }
}

/// What reads all there is, so that the next thing has to be waited for.
fn all_read(socket: &tokio::net::UnixStream, read: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut done = Ok(());
    let _ = socket.try_io(Interest::READABLE, || {
        done = read();
        Err::<(), _>(ErrorKind::WouldBlock.into())
    });
    done
}

#[derive(Default)]
struct Device {
    parts: HashMap<String, reis::Object>,
    /// The desktop listens to it.
    listens: bool,
    /// It was told that something comes.
    sends: bool,
}

impl Sender {
    /// Once the desktop has said what it takes.
    pub async fn over(socket: OwnedFd) -> Result<(Self, Listener)> {
        let opened = tokio::time::timeout(STUCK, Self::open(socket));
        opened.await.map_err(|_| ErrorKind::TimedOut)?
    }

    async fn open(socket: OwnedFd) -> Result<(Self, Listener)> {
        let socket = UnixStream::from(socket);
        socket.set_nonblocking(true)?;
        let watched = tokio::net::UnixStream::from_std(socket.try_clone()?)?;
        let context = ei::Context::new(socket)?;
        let kind = ei::handshake::ContextType::Sender;
        let mut handshake = EiHandshaker::new("Rust Connect", kind);
        let mut this: Option<Self> = None;
        let (in_use, unused) = oneshot::channel();
        let mut in_use = Some(in_use);
        loop {
            watched.readable().await?;
            all_read(&watched, || context.read().map(drop))?;
            while let Some(event) = next(&context)? {
                match &mut this {
                    Some(this) => this.hear(event)?,
                    None => {
                        let agreed = handshake.handle_event(event).map_err(Error::other)?;
                        if let Some(agreed) = agreed {
                            let _in_use = in_use.take().ok_or(ErrorKind::InvalidData)?;
                            this = Some(Self {
                                context: context.clone(),
                                connection: agreed.connection,
                                serial: agreed.serial,
                                sequence: 0,
                                seats: HashMap::new(),
                                devices: HashMap::new(),
                                all_said: false,
                                _in_use,
                            });
                        }
                    }
                }
            }
            context.flush()?;
            if let Some(this) = this.take_if(|this| this.is_ready()) {
                let socket = watched;
                return Ok((this, Listener { socket, unused }));
            }
        }
    }

    fn is_ready(&self) -> bool {
        self.all_said && self.devices.values().any(|device| device.listens)
    }

    /// What the desktop has said since the last time.
    fn catch_up(&mut self) -> Result<()> {
        self.context.read()?;
        while let Some(event) = next(&self.context)? {
            self.hear(event)?;
        }
        Ok(())
    }

    fn hear(&mut self, event: ei::Event) -> Result<()> {
        use ei::{connection, device, seat};
        match event {
            ei::Event::Connection(_, connection::Event::Seat { seat }) => {
                self.seats.insert(seat, 0);
            }
            ei::Event::Connection(_, connection::Event::Ping { ping }) => {
                ping.done(0);
                self.context.flush()?;
            }
            ei::Event::Connection(_, connection::Event::Disconnected { explanation, .. }) => {
                let why = explanation.unwrap_or_else(|| "the desktop has ended it".to_string());
                return Err(Error::new(ErrorKind::ConnectionAborted, why));
            }
            ei::Event::Callback(..) => self.all_said = true,
            ei::Event::Seat(seat, seat::Event::Capability { mask, interface }) => {
                if WANTED.contains(&interface.as_str()) {
                    *self.seats.entry(seat).or_default() |= mask;
                }
            }
            ei::Event::Seat(seat, seat::Event::Done) => {
                seat.bind(self.seats.get(&seat).copied().unwrap_or_default());
                // Its answer comes after the devices that there are now.
                self.connection.sync(1);
                self.context.flush()?;
            }
            ei::Event::Seat(_, seat::Event::Device { device }) => {
                self.devices.insert(device, Device::default());
            }
            ei::Event::Device(device, device::Event::Destroyed { serial }) => {
                self.serial = serial;
                self.devices.remove(&device);
            }
            ei::Event::Device(device, event) => {
                let Some(known) = self.devices.get_mut(&device) else {
                    return Ok(());
                };
                match event {
                    device::Event::Interface { object } => {
                        let name = object.interface().to_string();
                        known.parts.insert(name, object);
                    }
                    // It waits for that before it listens.
                    device::Event::Done if device.version() >= 3 => {
                        device.ready();
                        self.context.flush()?;
                    }
                    device::Event::Resumed { serial } => {
                        self.serial = serial;
                        known.listens = true;
                    }
                    device::Event::Paused { serial } => {
                        self.serial = serial;
                        known.listens = false;
                        known.sends = false;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Have the device that has `T` send something. False when there is
    /// none that the desktop listens to.
    fn send<T: ei::Interface>(&mut self, what: impl FnOnce(&T)) -> Result<bool> {
        self.catch_up()?;
        let part = |device: &Device| device.parts.get(T::NAME)?.clone().downcast::<T>();
        let mut listening = self.devices.iter_mut().filter(|(_, device)| device.listens);
        let Some((device, known, part)) =
            listening.find_map(|(device, known)| part(known).map(|part| (device, known, part)))
        else {
            return Ok(false);
        };
        if !known.sends {
            known.sends = true;
            self.sequence += 1;
            device.start_emulating(self.serial, self.sequence);
        }
        what(&part);
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now = now.tv_sec * 1_000_000 + now.tv_nsec / 1000;
        device.frame(self.serial, now.cast_unsigned());
        self.context.flush()?;
        Ok(true)
    }

    pub fn key(&mut self, key: KeyCode, pressed: bool) -> Result<bool> {
        let code = u32::from(key.0);
        if is_button(key) {
            let state = if pressed {
                ButtonState::Press
            } else {
                ButtonState::Released
            };
            return self.send(|buttons: &ei::Button| buttons.button(code, state));
        }
        let state = if pressed {
            KeyState::Press
        } else {
            KeyState::Released
        };
        self.send(|keyboard: &ei::Keyboard| keyboard.key(code, state))
    }

    pub fn text(&mut self, ch: char) -> Result<bool> {
        self.send(|text: &ei::Text| text.utf8(ch.encode_utf8(&mut [0; 4])))
    }

    pub fn move_by(&mut self, dx: i32, dy: i32) -> Result<bool> {
        self.send(|pointer: &ei::Pointer| pointer.motion_relative(dx as f32, dy as f32))
    }

    /// Down and right are the positive directions.
    pub fn wheel(&mut self, right: i32, down: i32) -> Result<bool> {
        self.send(|wheel: &ei::Scroll| wheel.scroll_discrete(right * CLICK, down * CLICK))
    }
}

fn next(context: &ei::Context) -> Result<Option<ei::Event>> {
    loop {
        return match context.pending_event() {
            None => Ok(None),
            Some(PendingRequestResult::Request(event)) => Ok(Some(event)),
            // About something that is gone already.
            Some(PendingRequestResult::InvalidObject(_)) => continue,
            Some(PendingRequestResult::ParseError(e)) => Err(Error::other(e)),
        };
    }
}
