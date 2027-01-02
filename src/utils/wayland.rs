//! The wire protocol of Wayland, as little of it as this program speaks
//!
//! Single Responsibility: messages to and from the compositor. What they
//! mean is up to who sends them.

use std::collections::VecDeque;
use std::io::{Error, ErrorKind, IoSlice, IoSliceMut, Result};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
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

/// Text as an argument. It ends in a 0 too.
pub(crate) fn string(text: &str) -> Vec<u32> {
    let length = u32::try_from(text.len() + 1).unwrap_or(u32::MAX);
    let mut bytes = text.as_bytes().to_vec();
    bytes.resize((text.len() + 1).next_multiple_of(4), 0);
    let words = bytes.as_chunks().0.iter().copied();
    std::iter::once(length)
        .chain(words.map(u32::from_ne_bytes))
        .collect()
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

impl Event {
    fn unless_error(self) -> Result<Self> {
        match (self.object, self.opcode) {
            (DISPLAY, 0) => Err(Error::other("the compositor reports an error")),
            _ => Ok(self),
        }
    }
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
    /// A compositor, once it has said what it offers.
    pub fn to(path: &Path) -> Result<Self> {
        let socket = UnixStream::connect(path)?;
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

    pub fn has(&self, interface: &str) -> bool {
        self.named(interface).next().is_some()
    }

    /// Version 1 of the first global with this interface, as a new object.
    pub fn bind(&mut self, interface: &str) -> Result<u32> {
        let found = self.named(interface).next();
        self.bind_one(found.ok_or(ErrorKind::Unsupported)?, interface)
    }

    /// The same with each of them.
    pub fn bind_all(&mut self, interface: &str) -> Result<Vec<u32>> {
        let found: Vec<u32> = self.named(interface).collect();
        let mut found = found.into_iter();
        found.try_fold(Vec::new(), |mut all, name| {
            all.push(self.bind_one(name, interface)?);
            Ok(all)
        })
    }

    fn named<'a>(&'a self, interface: &'a str) -> impl Iterator<Item = u32> + 'a {
        let globals = self.globals.iter();
        globals
            .filter_map(move |(name, offered)| (offered == interface.as_bytes()).then_some(*name))
    }

    fn bind_one(&mut self, name: u32, interface: &str) -> Result<u32> {
        let object = self.new_object();
        let interface = [interface.as_bytes(), b"\0"].concat();
        self.write(&bind(name, &interface, 1, object), &[])?;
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
                return event.unless_error();
            }
            self.receive(RecvFlags::empty())?;
        }
    }

    /// Waits until it has done everything that was asked.
    pub fn settle(&mut self) -> Result<()> {
        let done = self.new_object();
        self.send(DISPLAY, 0, &[done])?;
        while self.next()?.object != done {}
        Ok(())
    }

    /// Take what it has said so far, so that it never has to wait for us.
    pub fn catch_up(&mut self) -> Result<()> {
        loop {
            while let Some(event) = self.first()? {
                event.unless_error()?;
            }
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
        Ok(Some(Event {
            object,
            opcode,
            body,
        }))
    }
}

/// A compositor for tests.
#[cfg(test)]
pub(crate) mod fake {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    /// What a client asked for: of which object, by its interface, which
    /// request, with which arguments, and the file that came along.
    pub(crate) struct Asked {
        pub of: String,
        pub opcode: u16,
        pub arguments: Vec<u32>,
        pub file: Option<OwnedFd>,
    }

    pub(crate) struct Compositor {
        pub path: PathBuf,
        pub asked: mpsc::Receiver<Asked>,
        _folder: tempfile::TempDir,
    }

    /// `serves` one client after the other, each `for_requests` long. A new
    /// object is of the interface that `makes` says for a request. Keyboards
    /// have the `keymap`.
    pub(crate) fn compositor(
        serves: &'static [&'static str],
        makes: fn(&str, u16) -> Option<(usize, &'static str)>,
        for_requests: usize,
        keymap: &'static str,
    ) -> Compositor {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("wayland");
        let listener = UnixListener::bind(&path).unwrap();
        let (tell, asked) = mpsc::channel();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let mut client = Connection {
                    socket: client.unwrap(),
                    unread: Vec::new(),
                    files: VecDeque::new(),
                    globals: Vec::new(),
                    last_object: 0,
                };
                let mut left = for_requests;
                // Until it goes away.
                let _ = serve(&mut client, serves, makes, &tell, &mut left, keymap);
            }
        });
        Compositor {
            path,
            asked,
            _folder: folder,
        }
    }

    fn serve(
        client: &mut Connection,
        serves: &[&str],
        makes: fn(&str, u16) -> Option<(usize, &'static str)>,
        tell: &mpsc::Sender<Asked>,
        left: &mut usize,
        keymap: &str,
    ) -> Result<()> {
        let mut objects: HashMap<u32, String> = HashMap::new();
        loop {
            let Some(event) = client.first()? else {
                client.receive(RecvFlags::empty())?;
                continue;
            };
            let (words, _) = event.body.as_chunks::<4>();
            let words: Vec<u32> = words.iter().map(|word| u32::from_ne_bytes(*word)).collect();
            match (event.object, event.opcode) {
                (DISPLAY, 0) => client.send(words[0], 0, &[0])?,
                (DISPLAY, 1) => {
                    for (name, interface) in (0u32..).zip(serves) {
                        let mut body = name.to_ne_bytes().to_vec();
                        let length = interface.len() + 1;
                        body.extend((length as u32).to_ne_bytes());
                        body.extend(interface.as_bytes());
                        body.resize(8 + length.next_multiple_of(4), 0);
                        body.extend(1u32.to_ne_bytes());
                        client.write(&request(words[0], 0, &body), &[])?;
                    }
                }
                (REGISTRY, 0) => {
                    let interface = serves[words[0] as usize];
                    let object = *words.last().unwrap();
                    objects.insert(object, interface.to_string());
                    if interface == "wl_output" {
                        // Two modes, of which the second is in use.
                        client.send(object, 1, &[2, 640, 480, 60000])?;
                        client.send(object, 1, &[3, 1080, 1920, 60000])?;
                    }
                }
                (object, opcode) => {
                    let of = objects[&object].clone();
                    // The only one that comes with one.
                    let has_file = of == "keyboard" && opcode == 0;
                    let file = has_file.then(|| client.take_file()).flatten();
                    // Before the answer: whoever has that may look at once.
                    let _ = tell.send(Asked {
                        of: of.clone(),
                        opcode,
                        arguments: words.clone(),
                        file,
                    });
                    if (of.as_str(), opcode) == ("wl_seat", 1) {
                        use std::io::Write;
                        let mut file = tempfile::tempfile()?;
                        file.write_all(keymap.as_bytes())?;
                        let event = [1, keymap.len() as u32];
                        client.send_with(words[0], 0, &event, &[file.as_fd()])?;
                    }
                    // On its side, and a unit is one and a half pixels.
                    if (of.as_str(), opcode) == ("zxdg_output_manager_v1", 1) {
                        client.send(words[0], 0, &[(-1280i32) as u32, 10])?;
                        client.send(words[0], 1, &[1280, 720])?;
                    }
                    // What is over everything may be so large.
                    if (of.as_str(), opcode) == ("layer", 1) {
                        client.send(object, 0, &[7, 800, 600])?;
                    }
                    if let Some((at, made)) = makes(&of, opcode) {
                        objects.insert(words[at], made.to_string());
                    }
                    *left -= 1;
                    if *left == 0 {
                        return Ok(());
                    }
                }
            }
        }
    }
}
