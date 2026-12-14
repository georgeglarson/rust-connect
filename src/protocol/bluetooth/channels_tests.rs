#![allow(clippy::unwrap_used)]
use super::*;
use std::time::Duration;
use tokio::io::{duplex, DuplexStream};

async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), what)
        .await
        .expect("it never came")
}

fn linked() -> [(Channels, ChannelStream); 2] {
    let (a, b) = duplex(1000);
    [Channels::over(a), Channels::over(b)]
}

/// The other end, by hand.
struct Wire(DuplexStream);

impl Wire {
    async fn hears(&mut self) -> (u8, Uuid, Vec<u8>) {
        let mut header = [0; HEADER];
        soon(self.0.read_exact(&mut header)).await.unwrap();
        let [kind, a, b, id @ ..] = header;
        let mut content = vec![0; u16::from_be_bytes([a, b]).into()];
        soon(self.0.read_exact(&mut content)).await.unwrap();
        (kind, Uuid::from_bytes(id), content)
    }

    async fn says(&mut self, kind: u8, id: Uuid, content: &[u8]) {
        let mut message = vec![kind];
        message.extend(u16::try_from(content.len()).unwrap().to_be_bytes());
        message.extend(id.as_bytes());
        message.extend(content);
        self.0.write_all(&message).await.unwrap();
    }

    /// With the beginning both ends make.
    async fn new() -> (Self, Channels, ChannelStream) {
        let (here, there) = duplex(100_000);
        let (channels, packets) = Channels::over(here);
        let mut wire = Self(there);
        assert_eq!(wire.hears().await, (VERSION, Uuid::nil(), vec![0, 1, 0, 1]));
        assert_eq!(wire.hears().await, (READ, PACKETS, vec![0x10, 0]));
        wire.says(VERSION, Uuid::nil(), &[0, 1, 0, 1]).await;
        (wire, channels, packets)
    }

    async fn is_over(&mut self) {
        let mut rest = Vec::new();
        soon(self.0.read_to_end(&mut rest)).await.unwrap();
    }
}

#[tokio::test]
async fn the_bytes_are_those_of_kde_connect() {
    let (here, mut there) = duplex(1000);
    let (_channels, _packets) = Channels::over(here);
    let mut sent = [0; 23 + 21];
    soon(there.read_exact(&mut sent)).await.unwrap();
    let mut expected = vec![0, 0, 4];
    expected.extend([0; 16]);
    expected.extend([0, 1, 0, 1]);
    expected.extend([3, 0, 2]);
    expected.extend([
        0xa0, 0xd0, 0xaa, 0xf4, 0x10, 0x72, 0x4d, 0x81, 0xaa, 0x35, 0x90, 0x2a, 0x95, 0x4b, 0x12,
        0x66,
    ]);
    expected.extend([0x10, 0]);
    assert_eq!(sent[..], expected);
}

#[tokio::test]
async fn packets_and_a_file_arrive_side_by_side() {
    let [(a, mut a_packets), (b, mut b_packets)] = linked();
    let content: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let (id, mut file) = a.open();
    let sending = {
        let content = content.clone();
        tokio::spawn(async move {
            file.write_all(&content).await.unwrap();
            file.flush().await.unwrap();
            file.shutdown().await.unwrap();
        })
    };
    // Nobody reads the file yet, and packets go through all the same.
    a_packets.write_all(b"there is a file\n").await.unwrap();
    let mut packet = [0; 16];
    soon(b_packets.read_exact(&mut packet)).await.unwrap();
    assert_eq!(&packet, b"there is a file\n");
    b_packets.write_all(b"thanks\n").await.unwrap();
    let mut answer = [0; 7];
    soon(a_packets.read_exact(&mut answer)).await.unwrap();

    let mut file = b.take(id).unwrap();
    assert!(b.take(id).is_none(), "it is taken once");
    let mut got = Vec::new();
    soon(file.read_to_end(&mut got)).await.unwrap();
    assert!(got == content);
    soon(sending).await.unwrap();
}

#[tokio::test]
async fn nothing_is_sent_that_was_not_asked_for() {
    let (mut wire, _channels, mut packets) = Wire::new().await;
    let writing = tokio::spawn(async move {
        packets.write_all(b"hello").await.unwrap();
        packets
    });
    wire.says(READ, PACKETS, &[0, 3]).await;
    assert_eq!(wire.hears().await, (WRITE, PACKETS, b"hel".to_vec()));
    wire.says(READ, PACKETS, &[0, 9]).await;
    assert_eq!(wire.hears().await, (WRITE, PACKETS, b"lo".to_vec()));
    let mut packets = soon(writing).await.unwrap();
    packets.write_all(b"again").await.unwrap();
    assert_eq!(wire.hears().await, (WRITE, PACKETS, b"again".to_vec()));
}

/// Both others ask for 4096 ahead, and then for what was read.
#[tokio::test]
async fn more_is_asked_for_once_enough_was_read() {
    let (mut wire, _channels, mut packets) = Wire::new().await;
    wire.says(WRITE, PACKETS, &[7; 3000]).await;
    let mut got = [0; 2000];
    soon(packets.read_exact(&mut got)).await.unwrap();
    soon(packets.read_exact(&mut got[..100])).await.unwrap();
    let (kind, id, amount) = wire.hears().await;
    assert_eq!((kind, id), (READ, PACKETS));
    let amount = u16::from_be_bytes(amount.try_into().unwrap());
    // 1096 of the first are still to come and 1000 were there, or fewer.
    assert!((2048..=2100).contains(&amount), "{amount}");
}

#[tokio::test]
async fn one_that_is_not_wanted_is_closed_and_the_sender_told() {
    let [(a, _a_packets), (b, _b_packets)] = linked();
    let (id, mut file) = a.open();
    let sending = tokio::spawn(async move { file.write_all(&[1; 100_000]).await });
    let taken = async {
        loop {
            match b.take(id) {
                Some(file) => return file,
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    drop(soon(taken).await);
    let error = soon(sending).await.unwrap().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[tokio::test]
async fn what_came_before_the_end_of_a_file_is_still_read() {
    let (mut wire, channels, _packets) = Wire::new().await;
    let id = Uuid::new_v4();
    wire.says(OPEN, id, &[]).await;
    let mut file = soon(async {
        loop {
            match channels.take(id) {
                Some(file) => return file,
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await;
    assert_eq!(wire.hears().await, (READ, id, vec![0x10, 0]));
    wire.says(WRITE, id, b"all of it").await;
    wire.says(CLOSE, id, &[]).await;
    // Late answers to what was asked before the end.
    wire.says(READ, id, &[0, 9]).await;
    let mut got = Vec::new();
    soon(file.read_to_end(&mut got)).await.unwrap();
    assert_eq!(got, b"all of it");
}

#[tokio::test]
async fn the_end_of_the_connection_is_not_the_end_of_a_file() {
    let [(a, a_packets), (b, mut b_packets)] = linked();
    let (id, mut file) = a.open();
    let sending = tokio::spawn(async move {
        file.write_all(b"half").await.unwrap();
        file.flush().await.unwrap();
        file
    });
    let mut theirs = soon(async {
        loop {
            match b.take(id) {
                Some(file) => return file,
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await;
    let mut got = [0; 4];
    soon(theirs.read_exact(&mut got)).await.unwrap();
    drop(a_packets);
    let error = soon(theirs.read(&mut got)).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    soon(b_packets.read(&mut got)).await.unwrap_err();
    let mut file = soon(sending).await.unwrap();
    soon(file.write_all(b"more")).await.unwrap_err();
}

/// What was written to the packets goes out before the connection ends.
#[tokio::test]
async fn the_last_packet_is_sent_before_the_end() {
    let (mut wire, _channels, mut packets) = Wire::new().await;
    wire.says(READ, PACKETS, &[1, 0]).await;
    soon(packets.write_all(b"bye")).await.unwrap();
    packets.shutdown().await.unwrap();
    assert_eq!(wire.hears().await, (WRITE, PACKETS, b"bye".to_vec()));
    wire.is_over().await;
}

#[tokio::test]
async fn one_that_does_not_keep_to_it_is_cut_off() {
    let id = Uuid::new_v4();
    for (kind, channel, content) in [
        (WRITE, PACKETS, &[0; 5000][..]),
        (READ, PACKETS, &[1]),
        (VERSION, Uuid::nil(), &[0, 2, 0, 3]),
        (VERSION, Uuid::nil(), &[0, 1]),
        (OPEN, PACKETS, &[]),
        (9, id, &[]),
    ] {
        let (mut wire, _channels, mut packets) = Wire::new().await;
        wire.says(kind, channel, content).await;
        wire.is_over().await;
        let mut got = [0; 1];
        soon(packets.read(&mut got)).await.unwrap_err();
    }
    let (here, there) = duplex(1000);
    let (_channels, _packets) = Channels::over(here);
    let mut wire = Wire(there);
    wire.says(READ, PACKETS, &[0, 9]).await;
    wire.is_over().await;
}

#[tokio::test]
async fn files_nobody_takes_are_turned_down_in_the_end() {
    let (mut wire, channels, _packets) = Wire::new().await;
    let ids: Vec<Uuid> = (0..=MOST_WAITING).map(|_| Uuid::new_v4()).collect();
    for id in &ids {
        wire.says(OPEN, *id, &[]).await;
    }
    assert_eq!(wire.hears().await, (CLOSE, ids[0], vec![]));
    assert!(channels.take(ids[0]).is_none());
    assert!(channels.take(ids[1]).is_some());
}

#[tokio::test]
async fn one_that_does_not_read_what_it_is_told_is_cut_off() {
    let (here, there) = duplex(100);
    let (_channels, _packets) = Channels::over(here);
    let (_unread, mut to) = tokio::io::split(there);
    let open = |id: Uuid| {
        let mut message = vec![OPEN, 0, 0];
        message.extend(id.as_bytes());
        message
    };
    let mut first = vec![VERSION, 0, 4];
    first.extend(Uuid::nil().as_bytes());
    first.extend([0, 1, 0, 1]);
    to.write_all(&first).await.unwrap();
    let most = MOST_QUEUED / HEADER + MOST_WAITING + 100;
    for _ in 0..most {
        if soon(to.write_all(&open(Uuid::new_v4()))).await.is_err() {
            return;
        }
    }
    panic!("it goes on");
}

#[tokio::test(start_paused = true)]
async fn the_last_packet_is_not_waited_for_without_end() {
    let (here, mut there) = duplex(10);
    let (_channels, packets) = Channels::over(here);
    tokio::task::yield_now().await;
    drop(packets);
    tokio::time::sleep(LAST_WORDS * 2).await;
    let mut rest = Vec::new();
    let end = tokio::time::timeout(LAST_WORDS, there.read_to_end(&mut rest));
    end.await.expect("still open").unwrap();
    assert!(rest.len() <= 10, "only what was on its way");
}
