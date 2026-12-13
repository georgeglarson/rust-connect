//! The wire protocol of Wayland, as little of it as this program speaks
//!
//! Single Responsibility: messages to and from the compositor. What they
//! mean is up to who sends them.

use std::collections::VecDeque;
use std::io::{Error, ErrorKind, IoSlice, IoSliceMut, Result};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

// What the objects of every connection here are numbered. 1 is given.
pub(crate) const DISPLAY: u32 = 1;
pub(crate) const REGISTRY: u32 = 2;
pub(crate) const LISTED: u32 = 3;

/// A compositor that does not answer for this long is stuck.
const STUCK: Duration = Duration::from_secs(2);

pub(crate) fn socket() -> Option<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty())?;
    // A display that is a whole path stays one.
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join(display))
}

/// What asks for the list of globals.
pub(crate) fn hello() -> Vec<u8> {
    let mut hello = request(DISPLAY, 1, &REGISTRY.to_ne_bytes());
    hello.extend(request(DISPLAY, 0, &LISTED.to_ne_bytes()));
    hello
}

/// A message: the object, then the length and the request in one word, then
/// the arguments.
pub(crate) fn request(object: u32, opcode: u16, arguments: &[u8]) -> Vec<u8> {
    let length = u32::try_from(8 + arguments.len()).unwrap_or(u32::MAX);
    let mut message = object.to_ne_bytes().to_vec();
    message.extend((length << 16 | u32::from(opcode)).to_ne_bytes());
    message.extend(arguments);
    message
}

/// The global called `name`, as `object`. The interface ends in a 0.
pub(crate) fn bind(name: u32, interface: &[u8], version: u32, object: u32) -> Vec<u8> {
    let length = u32::try_from(interface.len()).unwrap_or(u32::MAX);
    let mut arguments = [name, length].map(u32::to_ne_bytes).concat();
    arguments.extend(interface);
    arguments.resize(arguments.len().next_multiple_of(4), 0);
    arguments.extend([version, object].map(u32::to_ne_bytes).concat());
    request(REGISTRY, 0, &arguments)
}

/// The number, the interface and the version of a `wl_registry.global`.
pub(crate) fn global(body: &[u8]) -> Option<(u32, &[u8], u32)> {
    let (name, rest) = body.split_first_chunk()?;
    let (length, rest) = rest.split_first_chunk()?;
    let length = usize::try_from(u32::from_ne_bytes(*length)).ok()?;
    // Without the 0 at its end.
    let interface = rest.get(..length.checked_sub(1)?)?;
    let version = rest.get(length.next_multiple_of(4)..)?.first_chunk()?;
    let number = u32::from_ne_bytes;
    Some((number(*name), interface, number(*version)))
}

/// What the compositor says.
pub(crate) struct Event {
    pub object: u32,
    pub opcode: u16,
    pub body: Vec<u8>,
}

/// A connection for a thread that may wait.
pub(crate) struct Connection {
    socket: UnixStream,
    unread: Vec<u8>,
    files: VecDeque<OwnedFd>,
    globals: Vec<(u32, Vec<u8>)>,
    last_object: u32,
}

impl Connection {
    /// The compositor of this session, once it has said what it offers.
    pub fn open() -> Result<Self> {
        let path = socket().ok_or(ErrorKind::NotFound)?;
        Self::over(UnixStream::connect(path)?)
    }

    pub fn over(socket: UnixStream) -> Result<Self> {
        socket.set_read_timeout(Some(STUCK))?;
        socket.set_write_timeout(Some(STUCK))?;
        let mut connection = Self {
            socket,
            unread: Vec::new(),
            files: VecDeque::new(),
            globals: Vec::new(),
            last_object: LISTED,
        };
        connection.write(&hello(), &[])?;
        loop {
            let event = connection.next()?;
            match (event.object, event.opcode) {
                (REGISTRY, 0) => {
                    let (name, interface, _) = global(&event.body).ok_or(ErrorKind::InvalidData)?;
                    connection.globals.push((name, interface.to_vec()));
                }
                (LISTED, 0) => return Ok(connection),
                _ => {}
            }
        }
    }

    /// Version 1 of the first global with this interface, as a new object.
    pub fn bind(&mut self, interface: &str) -> Result<u32> {
        let wanted = interface.as_bytes();
        let found = self.globals.iter().find(|(_, offered)| offered == wanted);
        let name = found.ok_or(ErrorKind::Unsupported)?.0;
        let object = self.new_object();
        self.write(&bind(name, &[wanted, b"\0"].concat(), 1, object), &[])?;
        Ok(object)
    }

    pub fn new_object(&mut self) -> u32 {
        self.last_object += 1;
        self.last_object
    }

    pub fn send(&mut self, object: u32, opcode: u16, arguments: &[u32]) -> Result<()> {
        self.send_with(object, opcode, arguments, &[])
    }

    /// A file is no argument of its own in the message.
    pub fn send_with(
        &mut self,
        object: u32,
        opcode: u16,
        arguments: &[u32],
        files: &[BorrowedFd<'_>],
    ) -> Result<()> {
        let arguments: Vec<u8> = arguments.iter().flat_map(|a| a.to_ne_bytes()).collect();
        self.write(&request(object, opcode, &arguments), files)
    }

    fn write(&mut self, mut message: &[u8], mut files: &[BorrowedFd<'_>]) -> Result<()> {
        while !message.is_empty() {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut ancillary = SendAncillaryBuffer::new(&mut space);
            if !files.is_empty() && !ancillary.push(SendAncillaryMessage::ScmRights(files)) {
                return Err(ErrorKind::InvalidInput.into());
            }
            let parts = [IoSlice::new(message)];
            let flags = SendFlags::NOSIGNAL;
            let sent = sendmsg(self.socket.as_fd(), &parts, &mut ancillary, flags)?;
            message = &message[sent..];
            files = &[];
        }
        Ok(())
    }

    /// Waits for what the compositor says next. An error it reports is one
    /// here, as the connection is over then.
    pub fn next(&mut self) -> Result<Event> {
        loop {
            if let Some(event) = self.first()? {
                return Ok(event);
            }
            self.receive(RecvFlags::empty())?;
        }
    }

    /// Take what it has said so far, so that it never has to wait for us.
    pub fn catch_up(&mut self) -> Result<()> {
        loop {
            while self.first()?.is_some() {}
            match self.receive(RecvFlags::DONTWAIT) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                done => done?,
            }
        }
    }

    /// A file that came with what was read.
    pub fn take_file(&mut self) -> Option<OwnedFd> {
        self.files.pop_front()
    }

    fn receive(&mut self, flags: RecvFlags) -> Result<()> {
        let mut bytes = [0; 4096];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(28))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut space);
        let mut parts = [IoSliceMut::new(&mut bytes)];
        let flags = flags | RecvFlags::CMSG_CLOEXEC;
        let read = recvmsg(self.socket.as_fd(), &mut parts, &mut ancillary, flags)?.bytes;
        for message in ancillary.drain() {
            if let RecvAncillaryMessage::ScmRights(files) = message {
                self.files.extend(files);
            }
        }
        if read == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.unread.extend(&bytes[..read]);
        Ok(())
    }

    /// The first whole message of what was read.
    fn first(&mut self) -> Result<Option<Event>> {
        let Some((head, rest)) = self.unread.split_first_chunk::<8>() else {
            return Ok(None);
        };
        let word =
            |at: usize| u32::from_ne_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (object, size) = (word(0), word(4));
        let length = (size >> 16).checked_sub(8).ok_or(ErrorKind::InvalidData)? as usize;
        let Some(body) = rest.get(..length) else {
            return Ok(None);
        };
        let body = body.to_vec();
        self.unread.drain(..8 + length);
        let opcode = (size & 0xffff) as u16;
        if (object, opcode) == (DISPLAY, 0) {
            return Err(Error::other("the compositor reports an error"));
        }
        Ok(Some(Event {
            object,
            opcode,
            body,
        }))
    }
}
