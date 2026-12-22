//! The wire protocol of X11, as little of it as this program speaks
//!
//! Single Responsibility: the screens of an X server, and a small window
//! over everything else that nothing can be done with.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::screens::Screen;

/// A server that does not answer for this long is stuck.
const STUCK: Duration = Duration::from_secs(2);

/// What the keyboard extension calls the one that is typed on.
const THE_KEYBOARD: u16 = 0x100;

const COOKIE: &[u8] = b"MIT-MAGIC-COOKIE-1";

/// Those of this session, the main one first.
pub(crate) fn screens() -> Result<Vec<Screen>> {
    Server::of_this_session()?.monitors()
}

/// Which of the keyboard layouts that are set is in use, from 0.
pub(crate) fn active_layout(display: &str) -> Result<u32> {
    Server::of(display)?.active_layout()
}

/// A service with a `/tmp` of its own does not see the file, but a server
/// also has the same name without one.
fn connect(path: &Path) -> Result<UnixStream> {
    UnixStream::connect(path).or_else(|_| {
        let name = SocketAddr::from_abstract_name(path.as_os_str().as_bytes())?;
        UnixStream::connect_addr(&name)
    })
}

pub(crate) struct Server {
    socket: UnixStream,
    root: u32,
    whole: Screen,
    /// A way to draw with transparency.
    see_through: Option<u32>,
    last_id: u32,
}

impl Server {
    pub fn of_this_session() -> Result<Self> {
        Self::of(&std::env::var("DISPLAY").map_err(|_| ErrorKind::NotFound)?)
    }

    fn of(display: &str) -> Result<Self> {
        Self::with_keys(display, std::env::var_os("XAUTHORITY").map(PathBuf::from))
    }

    /// `keys` is the file that says what to show to the server.
    pub fn with_keys(display: &str, keys: Option<PathBuf>) -> Result<Self> {
        let number = local_number(display).ok_or(ErrorKind::Unsupported)?;
        let path = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
        let keys = keys.or_else(|| Some(dirs::home_dir()?.join(".Xauthority")));
        let keys = keys.and_then(|path| std::fs::read(path).ok());
        let cookie = keys.and_then(|keys| cookie_for(&keys, number));
        Self::to(&path, &cookie.unwrap_or_default())
    }

    pub fn to(path: &Path, cookie: &[u8]) -> Result<Self> {
        let mut socket = connect(path)?;
        socket.set_read_timeout(Some(STUCK))?;
        socket.set_write_timeout(Some(STUCK))?;
        let name = if cookie.is_empty() { &[][..] } else { COOKIE };
        let order = if cfg!(target_endian = "big") {
            b'B'
        } else {
            b'l'
        };
        let mut hello = vec![order, 0];
        for number in [11, 0, short(name.len())?, short(cookie.len())?, 0] {
            hello.extend(u16::to_ne_bytes(number));
        }
        hello.extend(padded(name));
        hello.extend(padded(cookie));
        socket.write_all(&hello)?;

        let mut head = [0; 8];
        socket.read_exact(&mut head)?;
        let mut body = vec![0; usize::from(u16_at(&head, 6)?) * 4];
        socket.read_exact(&mut body)?;
        if head[0] != 1 {
            return Err(Error::other("the X server refuses this program"));
        }
        let about = Welcome::read(&body)?;
        Ok(Self {
            socket,
            root: about.root,
            whole: about.whole,
            see_through: about.see_through,
            last_id: about.first_id,
        })
    }

    /// Its connection, for who only wants to know when it ends.
    pub fn into_socket(self) -> UnixStream {
        self.socket
    }

    fn new_id(&mut self) -> u32 {
        self.last_id += 1;
        self.last_id
    }

    /// A request: what it is, one byte of its own, and the rest of it.
    fn send(&mut self, opcode: u8, detail: u8, rest: &[u8]) -> Result<()> {
        let mut request = vec![opcode, detail];
        request.extend(short(1 + rest.len().div_ceil(4))?.to_ne_bytes());
        request.extend(padded(rest));
        self.socket.write_all(&request)
    }

    /// The answer to the request that was sent last, which has to be the
    /// only one with an answer. Errors of those before count as its own.
    fn answer(&mut self) -> Result<Vec<u8>> {
        loop {
            let mut answer = vec![0; 32];
            self.socket.read_exact(&mut answer)?;
            match answer[0] {
                0 => return Err(Error::other(format!("X error {}", answer[1]))),
                1 => {
                    let more = u32_at(&answer, 4)? as usize * 4;
                    answer.resize(32 + more, 0);
                    self.socket.read_exact(&mut answer[32..])?;
                    return Ok(answer);
                }
                _ => {}
            }
        }
    }

    /// What the requests of an extension start with.
    fn extension(&mut self, name: &str) -> Result<Option<u8>> {
        let mut query = short(name.len())?.to_ne_bytes().to_vec();
        query.extend([0, 0]);
        query.extend(name.as_bytes());
        self.send(98, 0, &query)?;
        let answer = self.answer()?;
        Ok((answer[8] == 1).then_some(answer[9]))
    }

    fn keyboard(&mut self) -> Result<u8> {
        let xkb = self.extension("XKEYBOARD")?.ok_or(ErrorKind::Unsupported)?;
        // The version that is wanted, 1.0.
        self.send(xkb, 0, &[1u16.to_ne_bytes(), [0, 0]].concat())?;
        self.answer()?;
        Ok(xkb)
    }

    fn active_layout(&mut self) -> Result<u32> {
        let xkb = self.keyboard()?;
        self.send(xkb, 4, &[THE_KEYBOARD.to_ne_bytes(), [0, 0]].concat())?;
        Ok(self.answer()?[12].into())
    }

    /// The main one first. Never none.
    pub fn monitors(&mut self) -> Result<Vec<Screen>> {
        let mut found = Vec::new();
        if let Some(randr) = self.extension("RANDR")? {
            self.send(randr, 0, &words(&[1, 5]))?;
            let version = self.answer()?;
            if (u32_at(&version, 8)?, u32_at(&version, 12)?) >= (1, 5) {
                self.send(randr, 42, &words(&[self.root, 1]))?;
                found = monitors_in(&self.answer()?)?;
            }
        }
        if found.is_empty() {
            found.push(self.whole);
        }
        Ok(found)
    }

    /// A window that is over the others and lets everything through.
    pub fn window(&mut self, size: u16) -> Result<Window> {
        let visual = self.see_through.ok_or(ErrorKind::Unsupported)?;
        let shape = self.extension("SHAPE")?.ok_or(ErrorKind::Unsupported)?;
        let (colours, id, pen) = (self.new_id(), self.new_id(), self.new_id());
        self.send(78, 0, &words(&[colours, self.root, visual]))?;
        let mut window = words(&[id, self.root]);
        // Where it is, its size, no border, with colours of its own.
        for number in [0, 0, size, size, 0, 1] {
            window.extend(number.to_ne_bytes());
        }
        // No background, a border, no window manager, the colours.
        let chosen = 1 << 1 | 1 << 3 | 1 << 9 | 1 << 13;
        window.extend(words(&[visual, chosen, 0, 0, 1, colours]));
        self.send(1, 32, &window)?;
        self.send(55, 0, &words(&[pen, id, 0]))?;
        let window = Window {
            id,
            pen,
            shape,
            size,
        };
        // Clicks go to what is below.
        self.shape(&window, 2, &[])?;
        Ok(window)
    }

    /// Which part of the window there is: `kind` 0 is what is seen, 2 what
    /// can be clicked.
    fn shape(&mut self, window: &Window, kind: u8, rows: &[[u16; 4]]) -> Result<()> {
        let mut shape = vec![kind, 0, 0, 0];
        shape.extend(words(&[window.id, 0]));
        shape.extend(rows.iter().flatten().flat_map(|n| n.to_ne_bytes()));
        self.send(window.shape, 1, &shape)
    }

    /// Put `pixels` in it, and it where it should be.
    pub fn show(&mut self, window: &Window, pixels: &[u32], x: i32, y: i32) -> Result<()> {
        // A desktop that cannot show through it at least has no square.
        self.shape(window, 0, &rows_in(pixels, window.size))?;
        self.place(window, x, y)?;
        self.send(8, 0, &words(&[window.id]))?;
        // A few rows at a time: a request has a largest size.
        let row = usize::from(window.size);
        for (at, rows) in pixels.chunks(row * 16).enumerate() {
            let mut image = words(&[window.id, window.pen]);
            for number in [window.size, short(rows.len() / row)?, 0, short(at * 16)?] {
                image.extend(number.to_ne_bytes());
            }
            image.extend([0, 32, 0, 0]);
            image.extend(words(rows));
            self.send(72, 2, &image)?;
        }
        Ok(())
    }

    pub fn place(&mut self, window: &Window, x: i32, y: i32) -> Result<()> {
        let mut place = words(&[window.id]);
        // x, y, and above all others.
        place.extend((1u16 | 1 << 1 | 1 << 6).to_ne_bytes());
        place.extend([0, 0]);
        place.extend(words(&[x.cast_unsigned(), y.cast_unsigned(), 0]));
        self.send(12, 0, &place)
    }

    /// Wait until it has done everything, and hear what it did not like.
    pub fn settle(&mut self) -> Result<()> {
        self.send(43, 0, &[])?;
        self.answer().map(drop)
    }
}

pub(crate) struct Window {
    id: u32,
    pen: u32,
    shape: u8,
    size: u16,
}

/// What a server says of itself.
#[derive(Debug, PartialEq)]
struct Welcome {
    first_id: u32,
    root: u32,
    whole: Screen,
    see_through: Option<u32>,
}

impl Welcome {
    fn read(body: &[u8]) -> Result<Self> {
        let vendor = usize::from(u16_at(body, 16)?).next_multiple_of(4);
        let formats = usize::from(*body.get(21).ok_or(ErrorKind::InvalidData)?) * 8;
        let screen = body
            .get(32 + vendor + formats..)
            .ok_or(ErrorKind::InvalidData)?;
        let (width, height) = (u16_at(screen, 20)?, u16_at(screen, 22)?);
        let whole = Screen::plain(0, 0, width.into(), height.into());
        // Each depth has its kinds of colours, 24 bytes each.
        let mut see_through = None;
        let depths = *screen.get(39).ok_or(ErrorKind::InvalidData)?;
        let mut at = 40;
        for _ in 0..depths {
            let depth = *screen.get(at).ok_or(ErrorKind::InvalidData)?;
            let count = usize::from(u16_at(screen, at + 2)?);
            // 4: red, green and blue, each in its own bits.
            let is_plain = |i: &usize| screen.get(*i + 4) == Some(&4);
            let mut kinds = (0..count).map(|i| at + 8 + i * 24);
            if let Some(kind) = kinds.find(is_plain).filter(|_| depth == 32) {
                see_through = Some(u32_at(screen, kind)?);
            }
            at += 8 + count * 24;
        }
        Ok(Self {
            first_id: u32_at(body, 4)?,
            root: u32_at(screen, 0)?,
            whole,
            see_through,
        })
    }
}

fn monitors_in(answer: &[u8]) -> Result<Vec<Screen>> {
    let mut found = Vec::new();
    let mut at = 32;
    for _ in 0..u32_at(answer, 12)? {
        let place = |i: usize| Ok::<_, Error>(u16_at(answer, at + i)?.cast_signed().into());
        let (width, height) = (u16_at(answer, at + 12)?, u16_at(answer, at + 14)?);
        let screen = Screen::plain(place(8)?, place(10)?, width.into(), height.into());
        let is_main = answer.get(at + 4) == Some(&1);
        found.push((!is_main, screen));
        at += 24 + usize::from(u16_at(answer, at + 6)?) * 4;
    }
    found.sort_by_key(|(is_other, _)| *is_other);
    Ok(found.into_iter().map(|(_, screen)| screen).collect())
}

/// In each row, from the first pixel with anything in it to the last.
fn rows_in(pixels: &[u32], size: u16) -> Vec<[u16; 4]> {
    let rows = (0..).zip(pixels.chunks(size.into()));
    rows.filter_map(|(y, row)| {
        let first = row.iter().position(|p| *p != 0)?;
        let last = row.iter().rposition(|p| *p != 0)?;
        let (first, last) = (u16::try_from(first).ok()?, u16::try_from(last).ok()?);
        Some([first, y, last - first + 1, 1])
    })
    .collect()
}

/// The number of a display of this computer: `:0` or `unix:0.0`.
fn local_number(display: &str) -> Option<u32> {
    let (host, number) = display.rsplit_once(':')?;
    let number = number.split('.').next()?;
    matches!(host, "" | "unix").then(|| number.parse().ok())?
}

/// From the file that says what to show to which server.
fn cookie_for(keys: &[u8], number: u32) -> Option<Vec<u8>> {
    let mut left = keys;
    let number = number.to_string();
    while !left.is_empty() {
        let family = u16::from_be_bytes(*left.first_chunk()?);
        left = &left[2..];
        let mut field = || {
            let (length, rest) = left.split_first_chunk()?;
            let (field, rest) = rest.split_at_checked(u16::from_be_bytes(*length).into())?;
            left = rest;
            Some(field)
        };
        let [_address, display, name, data] = [field()?, field()?, field()?, field()?];
        // This computer, or any.
        let is_here = matches!(family, 256 | 65535);
        let is_it = display.is_empty() || display == number.as_bytes();
        if is_here && is_it && name == COOKIE {
            return Some(data.to_vec());
        }
    }
    None
}

fn padded(bytes: &[u8]) -> Vec<u8> {
    let mut padded = bytes.to_vec();
    padded.resize(bytes.len().next_multiple_of(4), 0);
    padded
}

fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_ne_bytes()).collect()
}

fn short(number: usize) -> Result<u16> {
    u16::try_from(number).map_err(|_| ErrorKind::InvalidInput.into())
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    let number = bytes.get(at..).and_then(|rest| rest.first_chunk());
    Ok(u16::from_ne_bytes(*number.ok_or(ErrorKind::InvalidData)?))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let number = bytes.get(at..).and_then(|rest| rest.first_chunk());
    Ok(u32::from_ne_bytes(*number.ok_or(ErrorKind::InvalidData)?))
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::process::{Child, Command, Stdio};

    /// An X server without a screen that anybody sees. `None` where it is
    /// not installed.
    pub(crate) struct Xvfb(Child, pub PathBuf);

    impl Xvfb {
        pub fn start(size: &str) -> Option<Self> {
            use std::io::{BufRead, BufReader};
            let mut xvfb = Command::new("Xvfb")
                .args(["-displayfd", "1", "-noreset", "-screen", "0", size])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut number = String::new();
            let out = xvfb.stdout.take().unwrap();
            BufReader::new(out).read_line(&mut number).unwrap();
            let path = format!("/tmp/.X11-unix/X{}", number.trim());
            Some(Self(xvfb, path.into()))
        }
    }

    impl Drop for Xvfb {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Server {
        /// As the user does with a shortcut.
        pub(crate) fn set_active_layout(&mut self, number: u8) {
            let xkb = self.keyboard().unwrap();
            let mut change = THE_KEYBOARD.to_ne_bytes().to_vec();
            // No modifiers; the layout locked, and nothing latched.
            change.extend([0, 0, 1, number, 0, 0, 0, 0, 0, 0]);
            self.send(xkb, 5, &change).unwrap();
            self.settle().unwrap();
        }

        /// What is to be seen at a place.
        fn pixel(&mut self, x: u16, y: u16) -> u32 {
            let mut image = words(&[self.root]);
            for number in [x, y, 1, 1] {
                image.extend(number.to_ne_bytes());
            }
            image.extend(words(&[u32::MAX]));
            self.send(73, 2, &image).unwrap();
            let answer = self.answer().unwrap();
            u32_at(&answer, 32).unwrap() & 0xff_ffff
        }
    }

    #[test]
    fn a_window_is_over_the_screen_where_it_has_pixels() {
        let Some(xvfb) = Xvfb::start("320x200x24") else {
            eprintln!("skipped: no Xvfb");
            return;
        };
        let mut server = Server::to(&xvfb.1, &[]).unwrap();
        let whole = Screen::plain(0, 0, 320, 200);
        assert_eq!(server.monitors().unwrap(), [whole]);
        let window = server.window(40).unwrap();
        // All of it but the first row.
        let mut pixels = vec![0xff12_3456; 40 * 40];
        pixels[..40].fill(0);
        server.show(&window, &pixels, 100, 50).unwrap();
        server.settle().unwrap();
        assert_eq!(server.pixel(110, 50), 0);
        assert_eq!(server.pixel(110, 51), 0x12_3456);
        assert_eq!(server.pixel(139, 89), 0x12_3456);
        assert_eq!(server.pixel(140, 89), 0);
        server.place(&window, -30, 0).unwrap();
        server.settle().unwrap();
        assert_eq!(server.pixel(110, 60), 0);
        assert_eq!(server.pixel(9, 20), 0x12_3456);
    }

    #[test]
    fn a_server_is_found_by_its_name_without_its_file() {
        let path = std::env::temp_dir().join(format!("rc-x11-{}", uuid::Uuid::new_v4()));
        assert!(connect(&path).is_err());
        let name = SocketAddr::from_abstract_name(path.as_os_str().as_bytes()).unwrap();
        let _server = std::os::unix::net::UnixListener::bind_addr(&name).unwrap();
        connect(&path).unwrap();
    }

    #[test]
    fn the_display_and_its_cookie_are_found() {
        assert_eq!(local_number(":0"), Some(0));
        assert_eq!(local_number("unix:12.1"), Some(12));
        for far in ["host:0", "", ":", ":x"] {
            assert_eq!(local_number(far), None, "{far}");
        }
        let entry = |family: u16, fields: [&[u8]; 4]| {
            let mut entry = family.to_be_bytes().to_vec();
            for field in fields {
                entry.extend((field.len() as u16).to_be_bytes());
                entry.extend(field);
            }
            entry
        };
        let keys = [
            entry(0, [b"\x7f\0\0\x01", b"1", COOKIE, b"far"]),
            entry(256, [b"here", b"1", b"OTHER", b"kind"]),
            entry(256, [b"here", b"1", COOKIE, b"one"]),
            entry(65535, [b"", b"", COOKIE, b"any"]),
        ]
        .concat();
        assert_eq!(cookie_for(&keys, 1).as_deref(), Some(&b"one"[..]));
        assert_eq!(cookie_for(&keys, 2).as_deref(), Some(&b"any"[..]));
        assert_eq!(cookie_for(&keys[..40], 2), None);
        assert_eq!(cookie_for(&[], 0), None);
    }

    #[test]
    fn the_main_monitor_comes_first() {
        let mut answer = vec![0; 32];
        answer[12..16].copy_from_slice(&2u32.to_ne_bytes());
        for (main, outputs, x) in [(0, 2, -100i16), (1, 1, 0)] {
            answer.extend(words(&[7]));
            answer.extend([main, 0]);
            answer.extend(u16::to_ne_bytes(outputs));
            answer.extend(x.to_ne_bytes());
            for number in [5u16, 100, 50] {
                answer.extend(number.to_ne_bytes());
            }
            answer.extend(vec![0; 8 + usize::from(outputs) * 4]);
        }
        let found = monitors_in(&answer).unwrap();
        let places: Vec<_> = found
            .iter()
            .map(|s| (s.x, s.y, s.width, s.height))
            .collect();
        assert_eq!(places, [(0, 5, 100, 50), (-100, 5, 100, 50)]);
        assert!(monitors_in(&answer[..60]).is_err());
    }
}
