//! Several streams over one Bluetooth connection
//!
//! Single Responsibility: KDE Connect's way to share a connection
//! ("Multiplexing protocol.md" in kdeconnect-kde, core/backends/bluetooth):
//! one channel for packets that is always there, and one for each file.
//!
//! Every message has a type, the length of what follows, and the channel it
//! is for. Data is sent only after the other end asked for that much, so a
//! file that nobody reads does not hold up the packets.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use uuid::Uuid;

/// The channel for packets.
const PACKETS: Uuid = Uuid::from_u128(0xa0d0_aaf4_1072_4d81_aa35_902a_954b_1266);

const VERSION: u8 = 0;
const OPEN: u8 = 1;
const CLOSE: u8 = 2;
const READ: u8 = 3;
const WRITE: u8 = 4;

const HEADER: usize = 19;
/// How much one channel asks for ahead, as both others do.
const BUFFER: usize = 4096;
/// With this much on its way out, no channel adds more.
const ENOUGH_QUEUED: usize = 64 * 1024;
/// The other end does not read when this much waits for it.
const MOST_QUEUED: usize = 4 * ENOUGH_QUEUED;
/// What is still to send when the connection is to end has this long.
const LAST_WORDS: Duration = Duration::from_secs(10);
/// Files that were offered and that nothing here has taken yet. With more,
/// the one that waits the longest is turned down.
const MOST_WAITING: usize = 32;

/// One Bluetooth connection.
#[derive(Clone)]
pub(crate) struct Channels(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    /// There is something to send.
    queued: Notify,
    /// Once all is sent, the connection ends.
    ending: CancellationToken,
    /// The connection is over.
    ended: CancellationToken,
}

#[derive(Default)]
struct State {
    channels: HashMap<Uuid, Channel>,
    /// The ones the other end opened that nothing here has taken yet.
    waiting: VecDeque<Uuid>,
    to_send: Vec<u8>,
    /// Being sent now, not in `to_send` any more.
    sending: bool,
    ended: bool,
    flushing: Vec<Waker>,
}

#[derive(Default)]
struct Channel {
    received: VecDeque<u8>,
    /// What the other end was asked for and has not sent yet.
    asked: usize,
    /// What the other end asked for and was not sent yet.
    wanted: usize,
    /// The other end sends nothing more and takes nothing more.
    closed: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

impl Channel {
    fn wake(&mut self) {
        for waker in [self.reader.take(), self.writer.take()]
            .into_iter()
            .flatten()
        {
            waker.wake();
        }
    }

    fn has_room(&self) -> usize {
        BUFFER.saturating_sub(self.received.len() + self.asked)
    }
}

impl State {
    fn message(&mut self, kind: u8, channel: Uuid, content: &[u8]) {
        let length = u16::try_from(content.len()).unwrap_or(u16::MAX);
        self.to_send.push(kind);
        self.to_send.extend(length.to_be_bytes());
        self.to_send.extend(channel.as_bytes());
        self.to_send.extend(content);
    }

    fn ask_for_more(&mut self, id: Uuid) -> bool {
        let Some(channel) = self.channels.get_mut(&id) else {
            return false;
        };
        let room = channel.has_room();
        // Not for every few bytes.
        if channel.closed || room < BUFFER / 2 {
            return false;
        }
        channel.asked += room;
        let room = u16::try_from(room).unwrap_or(u16::MAX);
        self.message(READ, id, &room.to_be_bytes());
        true
    }

    /// What the other end said.
    fn take(&mut self, kind: u8, id: Uuid, content: &[u8]) -> Result<(), &'static str> {
        if self.to_send.len() > MOST_QUEUED {
            return Err("it does not read what it is told");
        }
        match kind {
            VERSION => {
                let [a, b, c, d, ..] = content else {
                    return Err("its versions are cut short");
                };
                let versions = u16::from_be_bytes([*a, *b])..=u16::from_be_bytes([*c, *d]);
                if !versions.contains(&1) {
                    return Err("it does not speak version 1");
                }
            }
            OPEN => {
                if self.channels.contains_key(&id) {
                    return Err("it opened a channel twice");
                }
                self.channels.insert(id, Channel::default());
                self.waiting.push_back(id);
                if self.waiting.len() > MOST_WAITING {
                    if let Some(oldest) = self.waiting.pop_front() {
                        self.channels.remove(&oldest);
                        self.message(CLOSE, oldest, &[]);
                    }
                }
            }
            CLOSE => {
                if let Some(channel) = self.channels.get_mut(&id) {
                    channel.closed = true;
                    channel.wake();
                }
            }
            READ => {
                let &[a, b] = content else {
                    return Err("it did not say how much it wants");
                };
                // One that was closed here meanwhile is no mistake of theirs.
                if let Some(channel) = self.channels.get_mut(&id) {
                    let more = usize::from(u16::from_be_bytes([a, b]));
                    channel.wanted = channel.wanted.saturating_add(more);
                    channel.wake();
                }
            }
            WRITE => {
                if let Some(channel) = self.channels.get_mut(&id) {
                    let Some(left) = channel.asked.checked_sub(content.len()) else {
                        return Err("it sent more than it was asked for");
                    };
                    channel.asked = left;
                    channel.received.extend(content);
                    channel.wake();
                }
            }
            _ => return Err("it sent something unknown"),
        }
        Ok(())
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn end(&self) {
        self.ended.cancel();
        let mut state = self.state();
        state.ended = true;
        state.channels.values_mut().for_each(Channel::wake);
        state.flushing.drain(..).for_each(Waker::wake);
    }

    async fn send_all(&self, mut socket: impl AsyncWrite + Unpin) -> io::Result<()> {
        loop {
            let (out, last) = {
                let mut state = self.state();
                let out = std::mem::take(&mut state.to_send);
                state.sending = !out.is_empty();
                if out.is_empty() {
                    state.flushing.drain(..).for_each(Waker::wake);
                }
                // There is room again.
                for channel in state.channels.values_mut() {
                    channel.writer.take().into_iter().for_each(Waker::wake);
                }
                (out, self.ending.is_cancelled())
            };
            if !out.is_empty() {
                socket.write_all(&out).await?;
                socket.flush().await?;
            } else if last {
                return socket.shutdown().await;
            } else {
                self.queued.notified().await;
            }
        }
    }

    async fn take_all(&self, mut socket: impl AsyncRead + Unpin) -> io::Result<()> {
        let mut greeted = false;
        let mut content = vec![0; usize::from(u16::MAX)];
        loop {
            let mut header = [0; HEADER];
            socket.read_exact(&mut header).await?;
            let [kind, a, b, id @ ..] = header;
            let content = &mut content[..usize::from(u16::from_be_bytes([a, b]))];
            socket.read_exact(content).await?;
            let taken = match kind {
                VERSION => Ok(()),
                _ if greeted => Ok(()),
                _ => Err("it did not say its version first"),
            };
            greeted = true;
            taken
                .and_then(|()| self.state().take(kind, Uuid::from_bytes(id), content))
                .map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))?;
            self.queued.notify_one();
        }
    }
}

impl Channels {
    /// Share `socket`. The stream is the one for packets; the connection
    /// ends with it.
    pub(crate) fn over<S>(socket: S) -> (Self, ChannelStream)
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let mut state = State::default();
        let mut versions = [0; 4];
        versions[..2].copy_from_slice(&1u16.to_be_bytes());
        versions[2..].copy_from_slice(&1u16.to_be_bytes());
        state.message(VERSION, Uuid::nil(), &versions);
        state.channels.insert(PACKETS, Channel::default());
        state.ask_for_more(PACKETS);
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            queued: Notify::new(),
            ending: CancellationToken::new(),
            ended: CancellationToken::new(),
        });
        let (from, to) = tokio::io::split(socket);
        let at_work = shared.clone();
        tokio::spawn(async move {
            let ended = tokio::select! {
                () = at_work.ended.cancelled() => Ok(()),
                sent = at_work.send_all(to) => sent,
                taken = at_work.take_all(from) => taken,
                () = async {
                    at_work.ending.cancelled().await;
                    tokio::time::sleep(LAST_WORDS).await;
                } => Err(io::ErrorKind::TimedOut.into()),
            };
            debug!(
                ?ended,
                event = "bluetooth_connection_over",
                "A Bluetooth connection is over"
            );
            at_work.end();
        });
        let packets = ChannelStream {
            shared: shared.clone(),
            id: PACKETS,
            closed: false,
        };
        (Self(shared), packets)
    }

    /// A new channel, and the name the other end finds it by.
    pub(crate) fn open(&self) -> (Uuid, ChannelStream) {
        let id = Uuid::new_v4();
        {
            let mut state = self.0.state();
            state.message(OPEN, id, &[]);
            state.channels.insert(id, Channel::default());
        }
        (id, self.stream(id))
    }

    /// The channel of this name that the other end opened, once.
    pub(crate) fn take(&self, id: Uuid) -> Option<ChannelStream> {
        {
            let mut state = self.0.state();
            let place = state.waiting.iter().position(|waiting| *waiting == id)?;
            state.waiting.remove(place);
            state.ask_for_more(id);
        }
        Some(self.stream(id))
    }

    fn stream(&self, id: Uuid) -> ChannelStream {
        self.0.queued.notify_one();
        ChannelStream {
            shared: self.0.clone(),
            id,
            closed: false,
        }
    }
}

/// One channel. It is closed when this is dropped.
pub(crate) struct ChannelStream {
    shared: Arc<Shared>,
    id: Uuid,
    closed: bool,
}

impl ChannelStream {
    fn close(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        let mut state = self.shared.state();
        if self.id == PACKETS {
            self.shared.ending.cancel();
        } else if let Some(channel) = state.channels.remove(&self.id) {
            if !channel.closed {
                state.message(CLOSE, self.id, &[]);
            }
        }
        drop(state);
        self.shared.queued.notify_one();
    }
}

impl Drop for ChannelStream {
    fn drop(&mut self) {
        self.close();
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the connection is over")
}

impl AsyncRead for ChannelStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut state = self.shared.state();
        let ended = state.ended;
        let Some(channel) = state.channels.get_mut(&self.id) else {
            return Poll::Ready(Ok(()));
        };
        if channel.received.is_empty() {
            return match (channel.closed, ended) {
                (true, _) => Poll::Ready(Ok(())),
                // It is not all there was.
                (false, true) => Poll::Ready(Err(gone())),
                (false, false) => {
                    channel.reader = Some(cx.waker().clone());
                    Poll::Pending
                }
            };
        }
        let count = out.remaining().min(channel.received.len());
        let (first, second) = channel.received.as_slices();
        let from_first = count.min(first.len());
        out.put_slice(&first[..from_first]);
        out.put_slice(&second[..count - from_first]);
        channel.received.drain(..count);
        if state.ask_for_more(self.id) {
            self.shared.queued.notify_one();
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for ChannelStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = self.shared.state();
        let is_full = state.to_send.len() >= ENOUGH_QUEUED;
        let ended = state.ended || self.closed;
        let channel = match state.channels.get_mut(&self.id) {
            Some(channel) if !channel.closed && !ended => channel,
            _ => return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        };
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let count = data.len().min(channel.wanted).min(BUFFER);
        if count == 0 || is_full {
            channel.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        channel.wanted -= count;
        state.message(WRITE, self.id, &data[..count]);
        drop(state);
        self.shared.queued.notify_one();
        Poll::Ready(Ok(count))
    }

    /// Until it has been handed to the system.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut state = self.shared.state();
        if state.ended {
            return Poll::Ready(Err(gone()));
        }
        if state.to_send.is_empty() && !state.sending {
            return Poll::Ready(Ok(()));
        }
        state.flushing.push(cx.waker().clone());
        Poll::Pending
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.close();
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
#[path = "channels_tests.rs"]
mod tests;
