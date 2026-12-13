//! Whether keyboard and mouse have been left alone, as a Wayland compositor
//! tells it.
//!
//! Single Responsibility: be the smallest client of `ext-idle-notify-v1`
//! there can be. It binds a seat and the notifier and listens; there is no
//! window.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tracing::debug;

const AGAIN_AFTER: Duration = Duration::from_secs(30);
/// While somebody waits for a touch.
const BACK_WITHIN: Duration = Duration::from_secs(1);

// What the objects of this connection are numbered. 1 is given.
const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const LISTED: u32 = 3;
const SEAT: u32 = 4;
const NOTIFIER: u32 = 5;
const NOTIFICATION: u32 = 6;

/// What counts as somebody being there.
#[derive(Clone, Copy, PartialEq)]
enum Counts {
    /// Keys and movements, and a video that keeps the screen on.
    Presence,
    /// Keys and movements alone, if the compositor can tell them apart.
    Input,
}

/// Keeps `idle` up to date for as long as the compositor can tell.
pub(crate) fn start(after: Duration, idle: Arc<AtomicBool>) {
    let Some(socket) = socket() else {
        return;
    };
    tokio::spawn(async move {
        loop {
            let tell = |now| idle.store(now, Ordering::SeqCst);
            let Err(error) = connect_and_watch(&socket, after, Counts::Presence, tell).await;
            idle.store(false, Ordering::SeqCst);
            debug!(
                error = %error,
                event = "wayland_idle_ended",
                "The Wayland compositor does not tell whether the user is idle"
            );
            if error.kind() == ErrorKind::Unsupported {
                return;
            }
            tokio::time::sleep(AGAIN_AFTER).await;
        }
    });
}

/// Resolves with the first key or movement after `after` without any. Never
/// if the compositor cannot tell.
pub(crate) async fn touched(after: Duration) {
    match socket() {
        Some(socket) => touched_at(&socket, after).await,
        None => std::future::pending().await,
    }
}

async fn touched_at(socket: &Path, after: Duration) {
    let back = tokio::sync::Notify::new();
    let mut was_idle = false;
    let mut tell = |now: bool| {
        if was_idle && !now {
            back.notify_one();
        }
        was_idle = now;
    };
    let watching = async {
        loop {
            let Err(error) = connect_and_watch(socket, after, Counts::Input, &mut tell).await;
            if error.kind() == ErrorKind::Unsupported {
                return std::future::pending().await;
            }
            // It was started again, perhaps.
            tokio::time::sleep(BACK_WITHIN).await;
        }
    };
    tokio::select! {
        () = watching => {}
        () = back.notified() => {}
    }
}

async fn connect_and_watch(
    socket: &Path,
    after: Duration,
    counts: Counts,
    tell: impl FnMut(bool),
) -> Result<std::convert::Infallible> {
    watch(UnixStream::connect(socket).await?, after, counts, tell).await
}

fn socket() -> Option<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty())?;
    // A display that is a whole path stays one.
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join(display))
}

/// Tells whether nobody is there, each time that changes.
async fn watch(
    mut compositor: UnixStream,
    after: Duration,
    counts: Counts,
    mut tell: impl FnMut(bool),
) -> Result<std::convert::Infallible> {
    let mut hello = request(DISPLAY, 1, &REGISTRY.to_ne_bytes());
    hello.extend(request(DISPLAY, 0, &LISTED.to_ne_bytes()));
    compositor.write_all(&hello).await?;
    let (mut seat, mut notifier) = (None, None);
    loop {
        let (object, event, body) = read(&mut compositor).await?;
        match (object, event) {
            (DISPLAY, 0) => return Err(Error::other("the compositor reports an error")),
            (REGISTRY, 0) => {
                let (name, interface, version) = global(&body).ok_or(ErrorKind::InvalidData)?;
                match interface {
                    b"wl_seat" if seat.is_none() => seat = Some(name),
                    b"ext_idle_notifier_v1" => notifier = Some((name, version)),
                    _ => {}
                }
            }
            (LISTED, 0) => {
                let (Some(seat), Some((notifier, version))) = (seat, notifier) else {
                    return Err(ErrorKind::Unsupported.into());
                };
                let millis = u32::try_from(after.as_millis()).unwrap_or(u32::MAX);
                // get_idle_notification, or get_input_idle_notification.
                let wanted = if counts == Counts::Input && version >= 2 {
                    2
                } else {
                    1
                };
                let mut ask = bind(seat, b"wl_seat\0", 1, SEAT);
                let notifier = bind(notifier, b"ext_idle_notifier_v1\0", wanted, NOTIFIER);
                ask.extend(notifier);
                let arguments = [NOTIFICATION, millis, SEAT].map(u32::to_ne_bytes).concat();
                ask.extend(request(NOTIFIER, wanted as u16, &arguments));
                compositor.write_all(&ask).await?;
            }
            (NOTIFICATION, 0) => tell(true),
            (NOTIFICATION, 1) => tell(false),
            _ => {}
        }
    }
}

/// A message: the object, then the length and the request in one word, then
/// the arguments.
fn request(object: u32, opcode: u16, arguments: &[u8]) -> Vec<u8> {
    let length = u32::try_from(8 + arguments.len()).unwrap_or(u32::MAX);
    let mut message = object.to_ne_bytes().to_vec();
    message.extend((length << 16 | u32::from(opcode)).to_ne_bytes());
    message.extend(arguments);
    message
}

/// The global called `name`, as `object`.
fn bind(name: u32, interface: &[u8], version: u32, object: u32) -> Vec<u8> {
    let length = u32::try_from(interface.len()).unwrap_or(u32::MAX);
    let mut arguments = [name, length].map(u32::to_ne_bytes).concat();
    arguments.extend(interface);
    arguments.resize(arguments.len().next_multiple_of(4), 0);
    arguments.extend([version, object].map(u32::to_ne_bytes).concat());
    request(REGISTRY, 0, &arguments)
}

/// The number, the interface and the version of a `wl_registry.global`.
fn global(body: &[u8]) -> Option<(u32, &[u8], u32)> {
    let (name, rest) = body.split_first_chunk()?;
    let (length, rest) = rest.split_first_chunk()?;
    let length = usize::try_from(u32::from_ne_bytes(*length)).ok()?;
    // Without the 0 at its end.
    let interface = rest.get(..length.checked_sub(1)?)?;
    let version = rest.get(length.next_multiple_of(4)..)?.first_chunk()?;
    let number = u32::from_ne_bytes;
    Some((number(*name), interface, number(*version)))
}

async fn read(compositor: &mut UnixStream) -> Result<(u32, u16, Vec<u8>)> {
    let object = word(compositor).await?;
    let size = word(compositor).await?;
    let length = (size >> 16).checked_sub(8).ok_or(ErrorKind::InvalidData)?;
    let mut body = vec![0; length as usize];
    compositor.read_exact(&mut body).await?;
    Ok((object, (size & 0xffff) as u16, body))
}

async fn word(compositor: &mut UnixStream) -> Result<u32> {
    let mut bytes = [0; 4];
    compositor.read_exact(&mut bytes).await?;
    Ok(u32::from_ne_bytes(bytes))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A message from the compositor.
    fn global_event(name: u32, interface: &[u8]) -> Vec<u8> {
        global_of(name, interface, 9)
    }

    fn global_of(name: u32, interface: &[u8], version: u32) -> Vec<u8> {
        let mut body = [name, interface.len() as u32]
            .map(u32::to_ne_bytes)
            .concat();
        body.extend(interface);
        body.resize(body.len().next_multiple_of(4), 0);
        body.extend(version.to_ne_bytes());
        request(REGISTRY, 0, &body)
    }

    async fn until(idle: &AtomicBool, wanted: bool) {
        while idle.load(Ordering::SeqCst) != wanted {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn the_compositor_says_when_the_user_is_gone_and_back() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let idle = Arc::new(AtomicBool::new(false));
        let told = idle.clone();
        let watching = tokio::spawn(async move {
            let tell = |now| told.store(now, Ordering::SeqCst);
            watch(ours, Duration::from_secs(300), Counts::Presence, tell).await
        });

        assert_eq!(
            read(&mut theirs).await.unwrap(),
            (1, 1, 2u32.to_ne_bytes().to_vec())
        );
        assert_eq!(
            read(&mut theirs).await.unwrap(),
            (1, 0, 3u32.to_ne_bytes().to_vec())
        );
        let mut answer = global_event(11, b"wl_compositor\0");
        answer.extend(global_event(12, b"wl_seat\0"));
        answer.extend(global_event(13, b"wl_seat\0"));
        answer.extend(global_event(14, b"ext_idle_notifier_v1\0"));
        answer.extend(request(LISTED, 0, &[0; 4]));
        theirs.write_all(&answer).await.unwrap();

        let bound = |name: u32, interface: &[u8], object: u32| {
            let mut body = [name, interface.len() as u32]
                .map(u32::to_ne_bytes)
                .concat();
            body.extend(interface);
            body.resize(body.len().next_multiple_of(4), 0);
            body.extend([1, object].map(u32::to_ne_bytes).concat());
            (REGISTRY, 0, body)
        };
        assert_eq!(read(&mut theirs).await.unwrap(), bound(12, b"wl_seat\0", 4));
        let notifier = bound(14, b"ext_idle_notifier_v1\0", 5);
        assert_eq!(read(&mut theirs).await.unwrap(), notifier);
        let asked = [6, 300_000, 4].map(u32::to_ne_bytes).concat();
        assert_eq!(read(&mut theirs).await.unwrap(), (5, 1, asked));

        // The seat says what it has; that is not about idling.
        theirs.write_all(&request(SEAT, 0, &[0; 4])).await.unwrap();
        theirs
            .write_all(&request(NOTIFICATION, 0, &[]))
            .await
            .unwrap();
        until(&idle, true).await;
        theirs
            .write_all(&request(NOTIFICATION, 1, &[]))
            .await
            .unwrap();
        until(&idle, false).await;
        theirs
            .write_all(&request(DISPLAY, 0, &[0; 12]))
            .await
            .unwrap();
        assert!(watching.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_compositor_that_cannot_tell_is_not_asked_again() {
        for known in [&b"wl_seat\0"[..], &b"ext_idle_notifier_v1\0"[..]] {
            let (ours, mut theirs) = UnixStream::pair().unwrap();
            let mut answer = global_event(1, known);
            answer.extend(request(LISTED, 0, &[0; 4]));
            theirs.write_all(&answer).await.unwrap();
            let ended = watch(ours, Duration::ZERO, Counts::Presence, |_| ()).await;
            assert_eq!(ended.unwrap_err().kind(), ErrorKind::Unsupported);
        }
    }

    #[tokio::test]
    async fn a_touch_counts_after_a_while_without_any() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("wayland");
        // No compositor: nothing can be told.
        let wait = Duration::from_millis(50);
        let touched = || touched_at(&socket, Duration::from_secs(1));
        assert!(tokio::time::timeout(wait, touched()).await.is_err());

        let compositor = tokio::net::UnixListener::bind(&socket).unwrap();
        let told = async {
            let (mut ours, _) = compositor.accept().await.unwrap();
            let mut answer = global_event(1, b"wl_seat\0");
            answer.extend(global_event(2, b"ext_idle_notifier_v1\0"));
            answer.extend(request(LISTED, 0, &[0; 4]));
            // Typing goes on at first.
            answer.extend(request(NOTIFICATION, 1, &[]));
            ours.write_all(&answer).await.unwrap();
            ours
        };
        let mut touched = std::pin::pin!(touched());
        let mut ours = tokio::select! {
            ours = told => ours,
            () = &mut touched => panic!("nobody was away yet"),
        };
        assert!(tokio::time::timeout(wait * 3, &mut touched).await.is_err());
        ours.write_all(&request(NOTIFICATION, 0, &[]))
            .await
            .unwrap();
        assert!(tokio::time::timeout(wait * 3, &mut touched).await.is_err());
        ours.write_all(&request(NOTIFICATION, 1, &[]))
            .await
            .unwrap();
        touched.await;
    }

    /// The compositor may be started again while the alarm goes on.
    #[tokio::test]
    async fn a_touch_counts_also_after_the_compositor_was_gone() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("wayland");
        let compositor = tokio::net::UnixListener::bind(&socket).unwrap();
        let told = async {
            let mut answer = global_event(1, b"wl_seat\0");
            answer.extend(global_event(2, b"ext_idle_notifier_v1\0"));
            answer.extend(request(LISTED, 0, &[0; 4]));
            answer.extend(request(NOTIFICATION, 0, &[]));
            let (mut ours, _) = compositor.accept().await.unwrap();
            ours.write_all(&answer).await.unwrap();
            drop(ours);
            let (mut ours, _) = compositor.accept().await.unwrap();
            answer.extend(request(NOTIFICATION, 1, &[]));
            ours.write_all(&answer).await.unwrap();
            ours
        };
        tokio::join!(told, touched_at(&socket, Duration::from_secs(1)));
    }

    /// A video that keeps the screen on does not hold off who comes to stop
    /// the alarm, and one key is enough however short.
    #[tokio::test]
    async fn only_keys_and_movements_are_a_touch() {
        for (version, request_number) in [(1, 1), (2, 2), (9, 2)] {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("wayland");
            let compositor = tokio::net::UnixListener::bind(&socket).unwrap();
            let serve = async {
                let (mut ours, _) = compositor.accept().await.unwrap();
                let mut answer = global_event(1, b"wl_seat\0");
                answer.extend(global_of(2, b"ext_idle_notifier_v1\0", version));
                answer.extend(request(LISTED, 0, &[0; 4]));
                ours.write_all(&answer).await.unwrap();
                for _ in 0..4 {
                    read(&mut ours).await.unwrap();
                }
                let (object, asked, _) = read(&mut ours).await.unwrap();
                assert_eq!((object, asked), (NOTIFIER, request_number));
                let mut both = request(NOTIFICATION, 0, &[]);
                both.extend(request(NOTIFICATION, 1, &[]));
                // And then it is gone.
                ours.write_all(&both).await.unwrap();
            };
            let touched = touched_at(&socket, Duration::from_secs(1));
            let both = async { tokio::join!(touched, serve) };
            tokio::time::timeout(Duration::from_secs(5), both)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn nonsense_ends_it() {
        for nonsense in [
            [1u32, 7 << 16].map(u32::to_ne_bytes).concat(),
            request(REGISTRY, 0, &[0; 8]),
            request(REGISTRY, 0, &[0, 0, 0, 0, 255, 0, 0, 0, 1]),
        ] {
            let (ours, mut theirs) = UnixStream::pair().unwrap();
            theirs.write_all(&nonsense).await.unwrap();
            let ended = watch(ours, Duration::ZERO, Counts::Presence, |_| ()).await;
            assert_eq!(ended.unwrap_err().kind(), ErrorKind::InvalidData);
        }
    }
}
