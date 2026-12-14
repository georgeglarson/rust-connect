use super::*;
use std::sync::Arc;
use tokio::io::AsyncReadExt;

use crate::protocol::crypto::CertificateManager;
use crate::protocol::types::{Identity, Packet};

fn init_crypto() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {});
}

fn setup() -> (ConnectionManager, tempfile::TempDir) {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let cm = ConnectionManager::new(cert_manager).expect("Value expected to be present");
    (cm, temp_dir)
}

#[tokio::test]
async fn test_connection_manager_creation() {
    let (cm, _temp) = setup();
    assert!(cm.connected_device_ids().await.is_empty());
}

#[tokio::test]
async fn test_send_to_nonexistent_device() {
    let (cm, _temp) = setup();
    let packet = Packet::ping();
    let result = cm.send_packet(&"nonexistent".to_string(), &packet).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_recv_from_nonexistent_device() {
    let (cm, _temp) = setup();
    let result = cm.recv_packet(&"nonexistent".to_string()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_disconnect_nonexistent_device() {
    let (cm, _temp) = setup();
    let result = cm.disconnect(&"nonexistent".to_string(), 0).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_is_connected() {
    let (cm, _temp) = setup();
    assert!(!cm.is_connected(&"test-device".to_string()).await);
}

#[tokio::test]
async fn test_get_connection_info_nonexistent() {
    let (cm, _temp) = setup();
    assert!(cm
        .get_connection_info(&"nonexistent".to_string())
        .await
        .is_none());
}

#[tokio::test]
async fn test_connect_and_communicate() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    let server_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");

    let (received_tx, received_rx) = tokio::sync::oneshot::channel();

    let server_handle = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server_cm
            .accept_test("client-deviceaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");

        let client_device_id = "client-deviceaaaaaaaaaaaaaaaaaaa".to_string();
        let packet = server_cm
            .recv_packet(&client_device_id)
            .await
            .expect("Value expected to be present");
        let _ = received_tx.send(packet.packet_type);
    });

    let server_device_id = "server-deviceaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&server_device_id, addr)
        .await
        .expect("Value expected to be present");

    let packet = Packet::ping();
    client_cm
        .send_packet(&server_device_id, &packet)
        .await
        .expect("Value expected to be present");

    let received_type = received_rx.await.expect("Value expected to be present");
    assert_eq!(received_type, "kdeconnect.ping");

    let gen = client_cm
        .get_generation(&server_device_id)
        .await
        .expect("Value expected to be present");
    client_cm
        .disconnect(&server_device_id, gen)
        .await
        .expect("Value expected to be present");
    assert!(!client_cm.is_connected(&server_device_id).await);

    let _ = server_handle.await;
}

/// A3 (2026-09-02 audit): `send_packet` bounds each write with a
/// timeout. tokio-rustls hands back partial counts under backpressure, so a
/// timed-out write leaves part of the packet queued and the rest never
/// written; the next packet on the same stream lands after the truncated
/// line and the peer drops both. A link whose framing is undefined must not
/// stay in the map: a send timeout tears it down.
#[tokio::test]
async fn test_send_timeout_tears_down_the_link() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    let server_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");

    // The peer completes TLS and then never reads: socket buffers fill,
    // the write backpressures, the send times out.
    let server_handle = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server_cm
            .accept_test("client-deviceaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });

    let server_device_id = "server-deviceaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&server_device_id, addr)
        .await
        .expect("Value expected to be present");

    let big = Packet::new(
        "kdeconnect.test".to_string(),
        serde_json::json!({ "blob": "x".repeat(4 * 1024 * 1024) }),
    );
    let mut last = Ok(());
    for _ in 0..64 {
        last = client_cm.send_packet(&server_device_id, &big).await;
        if last.is_err() {
            break;
        }
    }
    let err = last.expect_err("a peer that never reads must time the send out");
    assert!(
        matches!(err, Error::ConnectionTimeout(_)),
        "expected a send timeout, got {err}"
    );
    assert!(
        !client_cm.is_connected(&server_device_id).await,
        "a timed-out send leaves the stream's framing undefined; the link must be torn down"
    );

    server_handle.abort();
}

/// A packet bigger than the link can take at once goes through, however long
/// it needs, as long as the peer keeps taking it.
#[tokio::test(start_paused = true)]
async fn a_large_packet_on_a_slow_link_is_sent_whole() {
    let (mut near, mut far) = tokio::io::duplex(64 * 1024);
    // No two chunks alike, so a chunk sent twice or skipped shows.
    let sent: Vec<u8> = (0..2 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let reader = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            tokio::time::sleep(WRITE_WAIT / 2).await;
            let n = far.read(&mut chunk).await.expect("read");
            if n == 0 {
                return got;
            }
            got.extend_from_slice(&chunk[..n]);
        }
    });
    let started = tokio::time::Instant::now();
    ConnectionManager::write_framed(
        &mut near,
        &sent,
        &"phone".to_string(),
        &SendState::default(),
    )
    .await
    .expect("a slow link is not a stuck one");
    assert!(started.elapsed() > WRITE_WAIT * 2, "the link was not slow");
    drop(near);
    assert!(reader.await.expect("reader") == sent, "the bytes differ");
}

/// A peer that takes part of a packet and then nothing more is given up on.
#[tokio::test(start_paused = true)]
async fn a_packet_that_stops_moving_times_out() {
    let (mut near, mut far) = tokio::io::duplex(64 * 1024);
    let reader = tokio::spawn(async move {
        let mut some = vec![0; 128 * 1024];
        far.read_exact(&mut some).await.expect("the first part");
        std::future::pending::<()>().await;
    });
    let started = tokio::time::Instant::now();
    let err = ConnectionManager::write_framed(
        &mut near,
        &vec![b'x'; 2 * 1024 * 1024],
        &"phone".to_string(),
        &SendState::default(),
    )
    .await
    .expect_err("nobody took the rest");
    assert!(matches!(err, Error::ConnectionTimeout(_)), "got {err}");
    assert_eq!(started.elapsed().as_secs(), WRITE_WAIT.as_secs());
    reader.abort();
}

/// A packet that waited behind one that was cut off is not sent after it:
/// the phone would read the two as one line and lose both.
#[tokio::test(start_paused = true)]
async fn nothing_follows_a_packet_that_was_cut_off() {
    let (mut near, mut far) = tokio::io::duplex(64 * 1024);
    let link = SendState::default();
    let phone = "phone".to_string();
    ConnectionManager::write_framed(&mut near, &vec![b'x'; 128 * 1024], &phone, &link)
        .await
        .expect_err("nobody reads");

    // The phone is back, and there is room again.
    let mut first = vec![0; 64 * 1024];
    far.read_exact(&mut first).await.expect("the first part");
    ConnectionManager::write_framed(&mut near, b"{}\n", &phone, &link)
        .await
        .expect_err("the link was still used");
    drop(near);
    let mut more = Vec::new();
    far.read_to_end(&mut more).await.expect("read");
    assert!(more.is_empty(), "sent after the cut: {more:?}");
}

/// Written is not sent: the end of a packet can still be in the buffer when
/// the caller stops waiting.
#[tokio::test]
async fn a_send_that_is_abandoned_in_the_flush_breaks_the_link() {
    let (near, _far) = tokio::io::duplex(1024);
    let mut near = tokio::io::BufWriter::with_capacity(64 * 1024, near);
    let link = SendState::default();
    let phone = "phone".to_string();
    let packet = vec![b'x'; 32 * 1024];
    let sending = ConnectionManager::write_framed(&mut near, &packet, &phone, &link);
    tokio::time::timeout(Duration::from_millis(100), sending)
        .await
        .expect_err("the flush was not stuck");
    assert!(link.broken.is_cancelled());
}

/// A caller that stops waiting halfway (an API client that hangs up) leaves
/// half a packet on the link. The link ends at once, so that the phone can
/// open a new one, and nothing is sent on it before that.
#[tokio::test]
async fn a_send_that_is_abandoned_halfway_ends_the_link() {
    let (client_cm, id, server, _temp) = link_to_a_phone_that_never_reads(b"").await;
    let (cm, to) = (client_cm.clone(), id.clone());
    let sending = tokio::spawn(async move { cm.send_packet(&to, &huge_packet()).await });
    wait_until_stuck(&client_cm, &id, &sending).await;

    sending.abort();
    let received = tokio::time::timeout(Duration::from_secs(2), client_cm.recv_packet(&id))
        .await
        .expect("the read side did not notice");
    assert!(
        matches!(received, Err(Error::ConnectionError(_))),
        "got {received:?}"
    );
    client_cm
        .send_packet(&id, &Packet::ping())
        .await
        .expect_err("the link was still used");
    assert!(!client_cm.is_connected(&id).await);
    server.abort();
}

/// The same while a packet from the phone is only half here: the link does
/// not wait for the rest of it.
#[tokio::test]
async fn an_abandoned_send_ends_the_link_in_the_middle_of_a_read() {
    let (client_cm, id, server, _temp) =
        link_to_a_phone_that_never_reads(b"{\"id\":1,\"type\":").await;
    let (cm, from) = (client_cm.clone(), id.clone());
    let receiving = tokio::spawn(async move { cm.recv_packet(&from).await });
    let (cm, to) = (client_cm.clone(), id.clone());
    let sending = tokio::spawn(async move { cm.send_packet(&to, &huge_packet()).await });
    let link = wait_until_stuck(&client_cm, &id, &sending).await;
    assert_eq!(
        link.packets_begun
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the read had not begun"
    );

    sending.abort();
    let received = tokio::time::timeout(Duration::from_secs(2), receiving)
        .await
        .expect("the read side did not notice")
        .expect("receive task");
    assert!(
        matches!(received, Err(Error::ConnectionError(_))),
        "got {received:?}"
    );
    server.abort();
}

fn huge_packet() -> Packet {
    Packet::new(
        "kdeconnect.test".to_string(),
        serde_json::json!({ "blob": "x".repeat(32 * 1024 * 1024) }),
    )
}

/// The phone sends `says` once it is linked.
async fn link_to_a_phone_that_never_reads(
    says: &'static [u8],
) -> (
    Arc<ConnectionManager>,
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
) {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("temp dir");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("certificate");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let client_cm = Arc::new(ConnectionManager::new(cert_manager.clone()).expect("client"));
    let server_cm = ConnectionManager::new(cert_manager.clone()).expect("server");
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        server_cm
            .accept_test("client-deviceaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("handshake");
        for link in server_cm.connections.read().await.values() {
            let mut stream = link.write_stream.lock().await;
            stream.write_all(says).await.expect("write");
            stream.flush().await.expect("flush");
        }
        std::future::pending::<()>().await;
    });
    let id = "server-deviceaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm.connect(&id, addr).await.expect("connect");
    (client_cm, id, server, temp_dir)
}

/// Wait until `sending` holds the link and has filled every buffer on it.
async fn wait_until_stuck(
    cm: &ConnectionManager,
    id: &String,
    sending: &tokio::task::JoinHandle<Result<()>>,
) -> Arc<Connection> {
    let link = cm.connections.read().await.get(id).cloned().expect("link");
    while link.write_stream.try_lock().is_ok() {
        assert!(!sending.is_finished(), "the packet was never written");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        link.write_stream.try_lock().is_err(),
        "the write was not stuck"
    );
    link
}

/// Closing a link does not wait for a write that is stuck on it. A phone
/// that dropped off the network and came back opens a new link while the
/// old one still holds an unsent packet.
#[tokio::test]
async fn closing_a_link_cuts_a_stuck_write_short() {
    let (client_cm, id, server, _temp) = link_to_a_phone_that_never_reads(b"").await;
    let (cm, to) = (client_cm.clone(), id.clone());
    let sending = tokio::spawn(async move { cm.send_packet(&to, &huge_packet()).await });
    let link = wait_until_stuck(&client_cm, &id, &sending).await;

    let started = std::time::Instant::now();
    link.close().await;
    sending
        .await
        .expect("send task")
        .expect_err("the packet was cut short");
    assert!(
        started.elapsed() < WRITE_WAIT / 2,
        "closing waited {:?} for a stuck write",
        started.elapsed()
    );
    server.abort();
}

/// B3 (2026-09-02 audit): `disconnect` held the connections write lock
/// across the dying socket's `shutdown().await`. On a stalled peer that is
/// bounded only by TCP_USER_TIMEOUT (30 s), and every `is_connected`,
/// `send_packet`, accept and connect for EVERY device waited behind it.
#[tokio::test]
async fn test_disconnect_of_a_stalled_peer_does_not_block_other_lookups() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let client_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    let server_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");

    // The peer completes TLS and then never reads.
    let server_handle = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server_cm
            .accept_test("client-deviceaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });

    let server_device_id = "server-deviceaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&server_device_id, addr)
        .await
        .expect("Value expected to be present");
    let generation = client_cm
        .get_generation(&server_device_id)
        .await
        .expect("Value expected to be present");

    // Fill every buffer between us and the peer so the socket is stalled.
    // Write through the raw stream lock, not send_packet (which now tears
    // the link down on its own timeout).
    {
        let connections = client_cm.connections.read().await;
        let conn = connections
            .get(&server_device_id)
            .cloned()
            .expect("Value expected to be present");
        drop(connections);
        let mut w = conn.write_stream.lock().await;
        let chunk = vec![b'x'; 1024 * 1024];
        for _ in 0..64 {
            use tokio::io::AsyncWriteExt;
            if tokio::time::timeout(std::time::Duration::from_millis(50), w.write_all(&chunk))
                .await
                .is_err()
            {
                break;
            }
        }
    }

    let cm = client_cm.clone();
    let id = server_device_id.clone();
    let disconnecting = tokio::spawn(async move { cm.disconnect(&id, generation).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let started = std::time::Instant::now();
    let other = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client_cm.is_connected(&"some-other-device-aaaaaaaaaaaaaa".to_string()),
    )
    .await;
    assert!(
        other.is_ok() && started.elapsed() < std::time::Duration::from_millis(500),
        "a lookup for another device waited {:?} behind one stalled disconnect",
        started.elapsed()
    );

    disconnecting.abort();
    server_handle.abort();
}

/// D3 (2026-09-02 audit): the payload sender advertised whatever address
/// a UDP probe to 8.8.8.8 picked (the default route), which is wrong under
/// a VPN exit node. The link's own local address is the right source, so
/// the connection records it.
#[tokio::test]
async fn test_connection_records_its_local_address() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    let server_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let server_handle = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server_cm
            .accept_test("client-deviceaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });

    let server_device_id = "server-deviceaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&server_device_id, addr)
        .await
        .expect("Value expected to be present");

    let local = client_cm
        .get_local_addr(&server_device_id)
        .await
        .expect("a live link must know its local address");
    assert!(local.ip().is_loopback(), "got {local}");
    server_handle.abort();
}

#[tokio::test]
async fn test_connect_disconnect_reconnect() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    let h1 = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server
            .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
        server
            .recv_packet(&"clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
            .expect("Value expected to be present");
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server
            .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
        server
            .recv_packet(&"clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
            .expect("Value expected to be present");
    });

    let device_id = "serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    client_cm
        .send_packet(&device_id, &Packet::ping())
        .await
        .expect("Value expected to be present");
    let gen1 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    client_cm
        .disconnect(&device_id, gen1)
        .await
        .expect("Value expected to be present");
    assert!(!client_cm.is_connected(&device_id).await);

    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    client_cm
        .send_packet(&device_id, &Packet::ping())
        .await
        .expect("Value expected to be present");
    assert!(client_cm.is_connected(&device_id).await);
    let gen2 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    client_cm
        .disconnect(&device_id, gen2)
        .await
        .expect("Value expected to be present");

    h1.await.expect("Value expected to be present");
}

#[tokio::test]
async fn test_connected_device_ids() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    tokio::spawn(async move {
        for _ in 0..3 {
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            server
                .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
                .await
                .expect("Value expected to be present");
        }
    });

    client_cm
        .connect(&"s1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), addr)
        .await
        .expect("Value expected to be present");
    client_cm
        .connect(&"s2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), addr)
        .await
        .expect("Value expected to be present");
    client_cm
        .connect(&"s3aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), addr)
        .await
        .expect("Value expected to be present");

    let mut ids = client_cm.connected_device_ids().await;
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "s1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "s2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "s3aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );

    let gen = client_cm
        .get_generation(&"s2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    client_cm
        .disconnect(&"s2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), gen)
        .await
        .expect("Value expected to be present");
    let mut ids = client_cm.connected_device_ids().await;
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "s1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "s3aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );
}

#[tokio::test]
async fn test_get_connection_info_returns_info() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server
            .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
    });

    client_cm
        .connect(&"serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), addr)
        .await
        .expect("Value expected to be present");
    let info = client_cm
        .get_connection_info(&"serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(info.is_some());
    assert_eq!(
        info.expect("Value expected to be present").device_id,
        "serveraaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
}

#[tokio::test]
async fn test_accept_incoming_tls_server_receives_identity() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    server_cm.set_device_identity("server-idaaaaaaaaaaaaaaaaaaaaaaa", "Server");
    cert_manager
        .ensure_certificate("server-idaaaaaaaaaaaaaaaaaaaaaaa", "Server")
        .expect("Value expected to be present");

    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    client_cm.set_device_identity("client-idaaaaaaaaaaaaaaaaaaaaaaa", "Client");
    cert_manager
        .ensure_certificate("client-idaaaaaaaaaaaaaaaaaaaaaaa", "Client")
        .expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server = server_cm.clone();
    let server_handle = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server
            .accept_test("client-idaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
    });

    client_cm
        .connect(&"server-idaaaaaaaaaaaaaaaaaaaaaaa".to_string(), addr)
        .await
        .expect("Value expected to be present");
    server_handle.await.expect("Value expected to be present");

    let packet = Packet::ping();
    client_cm
        .send_packet(&"server-idaaaaaaaaaaaaaaaaaaaaaaa".to_string(), &packet)
        .await
        .expect("Value expected to be present");

    let received = server_cm
        .recv_packet(&"client-idaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.ping");

    assert!(
        server_cm
            .is_connected(&"client-idaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_tls_handshake_failure_with_non_tls_server() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    cert_manager
        .ensure_certificate("client-idaaaaaaaaaaaaaaaaaaaaaaa", "Client")
        .expect("Value expected to be present");

    let cm = ConnectionManager::new(cert_manager).expect("Value expected to be present");
    cm.set_device_identity("client-idaaaaaaaaaaaaaaaaaaaaaaa", "Client");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    tokio::spawn(async move {
        let (mut stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        let _ = stream.write_all(b"NOT TLS\n").await;
    });

    let identity = Identity::new(
        "client-idaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Client".to_string(),
        crate::device::types::DeviceType::Desktop,
        vec![],
        vec![],
    );

    let result = cm.connect_to_device(&identity, addr, None).await;
    assert!(result.is_err(), "Should fail when server doesn't do TLS");
}

#[tokio::test]
async fn test_connection_closed_before_tls_handshake() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    cert_manager
        .ensure_certificate("client-idaaaaaaaaaaaaaaaaaaaaaaa", "Client")
        .expect("Value expected to be present");

    let cm = ConnectionManager::new(cert_manager).expect("Value expected to be present");
    cm.set_device_identity("client-idaaaaaaaaaaaaaaaaaaaaaaa", "Client");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        drop(stream);
    });

    let identity = Identity::new(
        "client-idaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Client".to_string(),
        crate::device::types::DeviceType::Desktop,
        vec![],
        vec![],
    );

    let result = cm.connect_to_device(&identity, addr, None).await;
    assert!(
        result.is_err(),
        "Should fail when connection is closed before TLS"
    );
}

#[tokio::test]
async fn test_generation_counter_increments_on_connect() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    let h = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            server
                .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
                .await
                .expect("Value expected to be present");
        }
    });

    let device_id = "serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen1 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(gen1, 1);

    client_cm
        .disconnect(&device_id, gen1)
        .await
        .expect("Value expected to be present");

    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen2 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    assert!(
        gen2 > gen1,
        "Generation should increment on reconnect, got gen1={} gen2={}",
        gen1,
        gen2
    );

    client_cm
        .disconnect(&device_id, gen2)
        .await
        .expect("Value expected to be present");
    h.await.expect("Value expected to be present");
}

#[tokio::test]
async fn test_stale_disconnect_does_not_remove_current_connection() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    let h = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            server
                .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
                .await
                .expect("Value expected to be present");
        }
    });

    let device_id = "serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen1 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");

    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen2 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    assert!(
        gen2 > gen1,
        "Generation should increment, got gen1={} gen2={}",
        gen1,
        gen2
    );

    let stale_result = client_cm.disconnect(&device_id, gen1).await;
    assert!(stale_result.is_ok());
    assert!(
        client_cm.is_connected(&device_id).await,
        "Stale disconnect should not remove current connection"
    );

    client_cm
        .disconnect(&device_id, gen2)
        .await
        .expect("Value expected to be present");
    assert!(!client_cm.is_connected(&device_id).await);

    h.await.expect("Value expected to be present");
}

#[tokio::test]
async fn test_send_packet_after_disconnect_fails() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server
            .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
    });

    let device_id = "serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    client_cm
        .disconnect(&device_id, gen)
        .await
        .expect("Value expected to be present");

    let result = client_cm.send_packet(&device_id, &Packet::ping()).await;
    assert!(result.is_err(), "Should fail to send after disconnect");
}

#[tokio::test]
async fn test_recv_packet_timeout() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server
            .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
            .await
            .expect("Value expected to be present");
    });

    let device_id = "serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");

    let result = client_cm.recv_packet(&device_id).await;
    assert!(result.is_err(), "Should timeout when no packets are sent");

    let gen = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    client_cm
        .disconnect(&device_id, gen)
        .await
        .expect("Value expected to be present");
}

// MAJOR-2: end-to-end CN-mismatch rejection over real in-process TLS
// handshakes (inbound.rs / outbound.rs CN checks). The previous test only
// compared two string literals via extract_cn_from_der — a tautology that
// never touched the rejection code.

const IMPOSTOR_CERT_ID: &str = "impostor-device-aaaaaaaaaaaaaaaaaaaa";

#[tokio::test]
async fn test_certificate_cn_mismatch_rejects_connection() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    // The peer claims INBOUND_PEER_ID in its plaintext identity packet but
    // presents a certificate whose CN is a DIFFERENT device id.
    let (peer_certs, _pt) = peer_cert_manager(IMPOSTOR_CERT_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let _peer = spawn_inbound_peer(addr, peer_certs, INBOUND_PEER_ID).await;

    let err = accept
        .await
        .expect("Value expected to be present")
        .expect_err("a cert CN that differs from the identity deviceId must be rejected");
    assert!(
        err.to_string().contains("does not match"),
        "unexpected error: {err}"
    );
    assert!(
        !cm.is_connected(&INBOUND_PEER_ID.to_string()).await,
        "rejected connection must not be registered"
    );
}

#[tokio::test]
async fn test_certificate_cn_mismatch_rejects_outbound_connection() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    // The peer presents a cert with CN=IMPOSTOR_CERT_ID during the TLS
    // handshake, then claims INBOUND_PEER_ID in its encrypted identity.
    let (peer_certs, _pt) = peer_cert_manager(IMPOSTOR_CERT_ID);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let peer = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (tcp, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");

        // Read our plaintext identity.
        let mut reader = BufReader::new(tcp);
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .await
            .expect("Value expected to be present");

        // TLS client role (connect_to_device is the TLS server).
        let tcp = reader.into_inner();
        let (tls, _) = super::tls::tls_connect(peer_certs, INBOUND_OUR_ID, tcp)
            .await
            .expect("Value expected to be present");

        // Read our encrypted identity.
        let mut reader = BufReader::new(tls);
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .await
            .expect("Value expected to be present");

        // Send an encrypted identity claiming a device id that does NOT
        // match the cert CN.
        let identity = Identity::new(
            INBOUND_PEER_ID.to_string(),
            "Impostor".to_string(),
            crate::device::DeviceType::Phone,
            vec![],
            vec![],
        );
        let bytes = crate::protocol::packet::PacketSerializer::serialize(
            &identity
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .expect("Value expected to be present");
        // The far end rejects on the CN check and drops the link; the write
        // may therefore fail — that is fine and not what we assert on.
        let _ = reader.get_mut().write_all(&bytes).await;
        let _ = reader.get_mut().flush().await;
        // Give the far end a moment to read before this task's streams drop.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    });

    let our_identity = cm.get_identity().expect("Value expected to be present");
    let result = cm.connect_to_device(&our_identity, addr, None).await;
    let err = result
        .expect_err("a cert CN that differs from the encrypted-identity deviceId must be rejected");
    assert!(
        err.to_string().contains("does not match"),
        "unexpected error: {err}"
    );
    assert!(
        !cm.is_connected(&INBOUND_PEER_ID.to_string()).await,
        "rejected connection must not be registered"
    );

    peer.await.expect("Value expected to be present");
}

// Lane-3 #8/#10: the outbound path must compare the encrypted identity
// against the pre-TLS (UDP broadcast) identity it dialed on — same deviceId,
// same protocolVersion — mirroring the inbound P6 exchange check
// (LanLinkProvider.java:316-327).

/// Peer side for the outbound cross-check tests: accept one TCP connection,
/// read our plaintext identity, drive TLS as client, read our encrypted
/// identity, then send `encrypted_identity` as its own encrypted identity.
async fn spawn_outbound_tls_peer(
    listener: tokio::net::TcpListener,
    peer_certs: Arc<CertificateManager>,
    encrypted_identity: Identity,
) -> tokio::task::JoinHandle<()> {
    spawn_talking_tls_peer(listener, peer_certs, encrypted_identity, vec![]).await
}

/// The same, and `more` goes out in one write with the identity.
async fn spawn_talking_tls_peer(
    listener: tokio::net::TcpListener,
    peer_certs: Arc<CertificateManager>,
    encrypted_identity: Identity,
    more: Vec<u8>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (tcp, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");

        // Read our plaintext identity.
        let mut reader = BufReader::new(tcp);
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .await
            .expect("Value expected to be present");

        // TLS client role (connect_to_device is the TLS server).
        let tcp = reader.into_inner();
        let (tls, _) = super::tls::tls_connect(peer_certs, INBOUND_OUR_ID, tcp)
            .await
            .expect("Value expected to be present");

        // Read our encrypted identity.
        let mut reader = BufReader::new(tls);
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .await
            .expect("Value expected to be present");

        let mut bytes = crate::protocol::packet::PacketSerializer::serialize(
            &encrypted_identity
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .expect("Value expected to be present");
        bytes.extend(more);
        // The far end may reject and drop the link; the write may therefore
        // fail — that is fine and not what we assert on.
        let _ = reader.get_mut().write_all(&bytes).await;
        let _ = reader.get_mut().flush().await;
        // Give the far end a moment to read before this task's streams drop.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    })
}

/// A phone may send its first packet right behind its identity. Read in
/// one go with it, that packet must still reach the link.
#[tokio::test]
async fn test_a_packet_sent_along_with_the_identity_is_not_lost() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("works");
    let addr = listener.local_addr().expect("works");
    let phone = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    let ping =
        crate::protocol::packet::PacketSerializer::serialize(&Packet::ping()).expect("works");
    let _peer = spawn_talking_tls_peer(listener, peer_certs, phone, ping).await;

    let us = cm.get_identity().expect("works");
    let (id, _, generation) = cm.connect_to_device(&us, addr, None).await.expect("works");
    let first = cm
        .recv_packet_current(&id, generation)
        .await
        .expect("works");
    assert_eq!(first.packet_type, "kdeconnect.ping");
}

/// A packet larger than any a device may send before it is paired is
/// skipped, and the link goes on.
#[tokio::test]
async fn test_only_a_paired_device_may_send_large_packets() {
    init_crypto();
    for paired in [true, false] {
        let (cm, _t) = setup();
        cm.set_device_identity(INBOUND_OUR_ID, "Us");
        let mut devices = std::collections::HashMap::new();
        if paired {
            devices.insert(INBOUND_PEER_ID.to_string(), jiff::Timestamp::now());
        }
        cm.set_paired_source(Arc::new(tokio::sync::RwLock::new(devices)));
        let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = listener.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let phone = Identity::new(
            INBOUND_PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            vec![],
            vec![],
        );
        let text = "a".repeat(MAX_PACKET_SIZE);
        let large = Packet::new("large".to_string(), serde_json::json!({ "text": text }));
        let mut more = Vec::new();
        for packet in [large, Packet::ping()] {
            let bytes = crate::protocol::packet::PacketSerializer::serialize(&packet);
            more.extend(bytes.expect("packet"));
        }
        let _peer = spawn_talking_tls_peer(listener, peer_certs, phone, more).await;

        let us = cm.get_identity().expect("identity");
        let (id, _, generation) = cm
            .connect_to_device(&us, addr, None)
            .await
            .expect("connected");
        let first = cm.recv_packet_current(&id, generation).await;
        let expected = if paired { "large" } else { "kdeconnect.ping" };
        assert_eq!(first.expect("a packet").packet_type, expected);
    }
}

#[tokio::test]
async fn test_outbound_rejects_device_id_change_vs_broadcast_identity() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    // The peer's cert CN and encrypted identity agree with each other (the
    // CN check passes) — but the encrypted identity's deviceId differs from
    // the UDP broadcast identity we dialed on.
    let (peer_certs, _pt) = peer_cert_manager(IMPOSTOR_CERT_ID);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");
    let impostor_identity = Identity::new(
        IMPOSTOR_CERT_ID.to_string(),
        "Impostor".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    let peer = spawn_outbound_tls_peer(listener, peer_certs, impostor_identity).await;

    let our_identity = cm.get_identity().expect("Value expected to be present");
    let broadcast = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    let result = cm
        .connect_to_device(&our_identity, addr, Some(&broadcast))
        .await;
    let err = result.expect_err(
        "an encrypted deviceId that differs from the broadcast identity must be rejected",
    );
    assert!(
        err.to_string().contains("does not match pre-TLS identity"),
        "unexpected error: {err}"
    );
    assert!(
        !cm.is_connected(&IMPOSTOR_CERT_ID.to_string()).await,
        "rejected connection must not be registered"
    );

    peer.await.expect("Value expected to be present");
}

/// The same for an address the user gave for a device, where nothing is
/// known beforehand but which one it should be.
#[tokio::test]
async fn test_outbound_rejects_another_device_than_the_one_addressed() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let (peer_certs, _pt) = peer_cert_manager(IMPOSTOR_CERT_ID);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("address");
    let other = Identity::new(
        IMPOSTOR_CERT_ID.to_string(),
        "Other".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    let peer = spawn_outbound_tls_peer(listener, peer_certs, other).await;

    let us = cm.get_identity().expect("identity");
    let us = us.addressed_to(INBOUND_PEER_ID, 8);
    let error = cm.connect_to_device(&us, addr, None).await;
    let error = error.expect_err("another device").to_string();
    assert!(error.contains("Another device answered"), "{error}");
    assert!(!cm.is_connected(&IMPOSTOR_CERT_ID.to_string()).await);
    peer.await.expect("peer");
}

#[tokio::test]
async fn test_outbound_rejects_protocol_version_change_vs_broadcast_identity() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    // Same deviceId as the broadcast identity, but a mid-handshake
    // protocolVersion change (LanLinkProvider.java:316-321 rejects this).
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");
    let mut downgraded = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    downgraded.protocol_version = 7;
    let peer = spawn_outbound_tls_peer(listener, peer_certs, downgraded).await;

    let our_identity = cm.get_identity().expect("Value expected to be present");
    let broadcast = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    let result = cm
        .connect_to_device(&our_identity, addr, Some(&broadcast))
        .await;
    let err = result.expect_err("a mid-handshake protocolVersion change must be rejected");
    assert!(
        err.to_string().contains("mid-handshake"),
        "unexpected error: {err}"
    );
    assert!(
        !cm.is_connected(&INBOUND_PEER_ID.to_string()).await,
        "rejected connection must not be registered"
    );

    peer.await.expect("Value expected to be present");
}

#[tokio::test]
async fn test_accept_incoming_rejects_own_device_id() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    // The peer claims our own device id. The guard fires before the TLS
    // handshake, so the peer only observes the link being dropped.
    let peer = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut tcp = tokio::net::TcpStream::connect(addr)
            .await
            .expect("Value expected to be present");
        let identity = Identity::new(
            INBOUND_OUR_ID.to_string(),
            "Reflected Self".to_string(),
            crate::device::DeviceType::Phone,
            vec![],
            vec![],
        );
        let bytes = crate::protocol::packet::PacketSerializer::serialize(
            &identity
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .expect("Value expected to be present");
        tcp.write_all(&bytes)
            .await
            .expect("Value expected to be present");
        tcp.flush().await.expect("Value expected to be present");
        let mut buf = [0u8; 16];
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), tcp.read(&mut buf))
            .await
            .expect("self-connection must be dropped promptly, not left hanging");
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "self-connection must be closed without a TLS handshake, got {:?}",
            read
        );
    });

    let (stream, _) = listener
        .accept()
        .await
        .expect("Value expected to be present");
    let err = cm
        .accept_incoming(stream)
        .await
        .expect_err("a peer claiming our own device id must be rejected");
    assert!(
        err.to_string()
            .contains("Rejecting incoming connection from self"),
        "unexpected error: {err}"
    );
    assert!(
        !cm.is_connected(&INBOUND_OUR_ID.to_string()).await,
        "a rejected self-connection must not be registered"
    );

    peer.await.expect("Value expected to be present");
}

// Lane-3 #9: an identity packet carrying targetDeviceId /
// targetProtocolVersion that doesn't address US is dropped, pre-TLS
// (Android tcpPacketReceived, LanLinkProvider.java:169-178).

/// Peer side for the target-field tests: connect, send the given plaintext
/// identity, then expect the far end to drop the link without a TLS
/// handshake.
async fn spawn_plaintext_identity_peer(addr: std::net::SocketAddr, identity: Identity) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut tcp = tokio::net::TcpStream::connect(addr)
        .await
        .expect("Value expected to be present");
    let bytes = crate::protocol::packet::PacketSerializer::serialize(
        &identity
            .to_tcp_packet()
            .expect("Value expected to be present"),
    )
    .expect("Value expected to be present");
    tcp.write_all(&bytes)
        .await
        .expect("Value expected to be present");
    tcp.flush().await.expect("Value expected to be present");
    let mut buf = [0u8; 16];
    let read = tokio::time::timeout(std::time::Duration::from_secs(5), tcp.read(&mut buf))
        .await
        .expect("a rejected connection must be dropped promptly, not left hanging");
    assert!(
        matches!(read, Ok(0) | Err(_)),
        "a rejected connection must be closed without a TLS handshake, got {:?}",
        read
    );
}

#[tokio::test]
async fn test_accept_incoming_rejects_target_device_id_not_us() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let mut identity = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    identity.target_device_id = Some("some-other-device-aaaaaaaaaaaaaaaa".to_string());
    let peer = tokio::spawn(spawn_plaintext_identity_peer(addr, identity));

    let (stream, _) = listener
        .accept()
        .await
        .expect("Value expected to be present");
    let err = cm
        .accept_incoming(stream)
        .await
        .expect_err("a connection request addressed to another device must be rejected");
    assert!(
        err.to_string().contains("isn't us"),
        "unexpected error: {err}"
    );
    assert!(!cm.is_connected(&INBOUND_PEER_ID.to_string()).await);

    peer.await.expect("Value expected to be present");
}

/// Task 3.2 M1 live-harness finding (2026-08-14): kdeconnect-kde rewrites
/// our dashed-UUID deviceId to underscores (networkpacket.cpp:82-87 @
/// dcd6ded4) before echoing it as targetDeviceId (lanlinkprovider.cpp:371).
/// A string-exact target check rejects EVERY kdeconnectd-initiated
/// connection pre-TLS. The underscore-normalized echo of OUR id must pass.
#[tokio::test]
async fn test_accept_incoming_accepts_kde_normalized_target_device_id() {
    init_crypto();
    let (cm, _t) = setup();
    // INBOUND_OUR_ID ("server-self-aaaa...") already contains dashes; the
    // kde-echoed form replaces every non-[A-Za-z0-9_] char with '_'.
    let kde_echoed: String = INBOUND_OUR_ID
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    assert_ne!(kde_echoed, INBOUND_OUR_ID, "test requires a dashed own id");
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let mut identity = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    identity.target_device_id = Some(kde_echoed);

    // Bespoke peer (not spawn_plaintext_identity_peer, which asserts the
    // link is dropped): send the identity, then read — the server passing
    // the target check proceeds to the TLS handshake as CLIENT, so the
    // peer must observe handshake bytes.
    let peer = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut tcp = tokio::net::TcpStream::connect(addr)
            .await
            .expect("Value expected to be present");
        let bytes = crate::protocol::packet::PacketSerializer::serialize(
            &identity
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .expect("Value expected to be present");
        tcp.write_all(&bytes)
            .await
            .expect("Value expected to be present");
        let mut buf = [0u8; 64];
        tokio::time::timeout(std::time::Duration::from_secs(5), tcp.read(&mut buf))
            .await
            .expect("the server must proceed to the TLS handshake, not drop us")
            .expect("Value expected to be present")
    });

    let (stream, _) = listener
        .accept()
        .await
        .expect("Value expected to be present");
    // The target check must PASS; the connection then fails later (the
    // peer can't complete TLS) with any error EXCEPT the "isn't us"
    // rejection.
    let err = cm
        .accept_incoming(stream)
        .await
        .expect_err("a plaintext-only peer still cannot complete TLS");
    assert!(
        !err.to_string().contains("isn't us"),
        "kde-normalized targetDeviceId must not be rejected: {err}"
    );

    let handshake_bytes = peer.await.expect("Value expected to be present");
    assert!(
        handshake_bytes > 0,
        "passing the target check must be followed by a TLS ClientHello"
    );
}

#[tokio::test]
async fn test_accept_incoming_rejects_target_protocol_version_not_ours() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let mut identity = Identity::new(
        INBOUND_PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    identity.target_protocol_version = Some(7);
    let peer = tokio::spawn(spawn_plaintext_identity_peer(addr, identity));

    let (stream, _) = listener
        .accept()
        .await
        .expect("Value expected to be present");
    let err = cm
        .accept_incoming(stream)
        .await
        .expect_err("a connection request for another protocol version must be rejected");
    assert!(
        err.to_string().contains("isn't ours"),
        "unexpected error: {err}"
    );
    assert!(!cm.is_connected(&INBOUND_PEER_ID.to_string()).await);

    peer.await.expect("Value expected to be present");
}

// F-3: the size cap is enforced DURING the read, not after a newline/EOF
// arrives (Android readLineBounded, LanLinkProvider.java:153,308).

#[tokio::test]
async fn test_bounded_read_over_cap_without_newline_errors_promptly() {
    // A peer that streams past the cap but never sends `\n` and never closes:
    // the read must fail on the byte count alone, not wait for the delimiter.
    let (mut tx, rx) = tokio::io::duplex(MAX_PACKET_SIZE + 4096);
    let writer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        tx.write_all(&vec![b'a'; MAX_PACKET_SIZE + 1])
            .await
            .expect("Value expected to be present");
        // Hold the stream open: no newline, no EOF, ever.
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });

    let mut reader = BufReader::new(rx);
    let mut buf = Vec::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_line_bounded(&mut reader, &mut buf, MAX_PACKET_SIZE),
    )
    .await
    .expect("over-cap stream must error promptly, not hang waiting for a newline");

    assert!(
        matches!(result, Err(Error::PacketTooLarge { .. })),
        "expected PacketTooLarge, got {:?}",
        result
    );
    writer.abort();
}

#[tokio::test]
async fn test_bounded_read_at_cap_with_newline_succeeds() {
    // Exactly MAX_PACKET_SIZE bytes including the delimiter is legal — the
    // cap rejects only what EXCEEDS it.
    let mut data = vec![b'a'; MAX_PACKET_SIZE - 1];
    data.push(b'\n');
    let mut slice: &[u8] = &data;
    let mut buf = Vec::new();
    let n = read_line_bounded(&mut slice, &mut buf, MAX_PACKET_SIZE)
        .await
        .expect("Value expected to be present");
    assert_eq!(n, MAX_PACKET_SIZE);
    assert_eq!(buf.len(), MAX_PACKET_SIZE);
}

#[tokio::test]
async fn test_bounded_read_one_byte_over_cap_with_newline_errors() {
    let mut data = vec![b'a'; MAX_PACKET_SIZE];
    data.push(b'\n');
    let mut slice: &[u8] = &data;
    let mut buf = Vec::new();
    let result = read_line_bounded(&mut slice, &mut buf, MAX_PACKET_SIZE).await;
    assert!(
        matches!(result, Err(Error::PacketTooLarge { .. })),
        "expected PacketTooLarge, got {:?}",
        result
    );
}

#[tokio::test]
async fn test_bounded_read_matches_read_until_semantics() {
    // Normal line: delimiter included, byte count returned.
    let mut slice: &[u8] = b"hello\n";
    let mut buf = Vec::new();
    let n = read_line_bounded(&mut slice, &mut buf, MAX_PACKET_SIZE)
        .await
        .expect("Value expected to be present");
    assert_eq!(n, 6);
    assert_eq!(&buf, b"hello\n");

    // EOF with nothing read returns 0 (the "connection closed" signal).
    let n = read_line_bounded(&mut slice, &mut buf, MAX_PACKET_SIZE)
        .await
        .expect("Value expected to be present");
    assert_eq!(n, 0);

    // EOF after a partial line returns the partial bytes, like read_until.
    let mut slice: &[u8] = b"partial";
    let mut buf = Vec::new();
    let n = read_line_bounded(&mut slice, &mut buf, MAX_PACKET_SIZE)
        .await
        .expect("Value expected to be present");
    assert_eq!(n, 7);
    assert_eq!(&buf, b"partial");
}

// F-4: Android addOrUpdateLink semantics for duplicate inbound connections
// (LanLinkProvider.java:364-374) — same cert resets the link, a different
// cert aborts the replacement.

const INBOUND_OUR_ID: &str = "server-self-aaaaaaaaaaaaaaaaaaaa";
const INBOUND_PEER_ID: &str = "peer-device-aaaaaaaaaaaaaaaaaaaaaa";

/// A live inbound link: the daemon end (cm + generation) and the peer's raw
/// TLS stream, for tests that write arbitrary bytes onto the wire.
async fn setup_inbound_link() -> (
    Arc<ConnectionManager>,
    super::TlsStream,
    u64,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    init_crypto();
    let (cm, t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let accept_cm = cm.clone();
    let accept_listener = listener.clone();
    let accept = tokio::spawn(async move {
        let (stream, _) = accept_listener
            .accept()
            .await
            .expect("Value expected to be present");
        accept_cm.accept_incoming(stream).await
    });
    let peer = spawn_inbound_peer(addr, peer_certs, INBOUND_PEER_ID).await;
    let (_, _, generation) = accept
        .await
        .expect("Value expected to be present")
        .expect("dial must succeed");
    (cm, peer, generation, t, pt)
}

/// A certificate manager holding a full own-identity for `id` (the peer's
/// side of a test link).
fn peer_cert_manager(id: &str) -> (Arc<CertificateManager>, tempfile::TempDir) {
    let temp = tempfile::TempDir::new().expect("Value expected to be present");
    let cm = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
    cm.init().expect("Value expected to be present");
    cm.ensure_own_certificate(id, "Peer")
        .expect("Value expected to be present");
    (cm, temp)
}

/// A peer that connects over TCP, sends its plaintext identity packet, then
/// serves TLS (the inbound path: `accept_incoming` is the TLS client). The
/// presented cert is `peer_certs`' own certificate — its CN may differ from
/// `identity_id`, which is how the CN-mismatch tests drive the rejection.
async fn spawn_inbound_peer(
    addr: std::net::SocketAddr,
    peer_certs: Arc<CertificateManager>,
    identity_id: &str,
) -> super::TlsStream {
    use tokio::io::AsyncWriteExt;
    let mut tcp = tokio::net::TcpStream::connect(addr)
        .await
        .expect("Value expected to be present");
    let identity = Identity::new(
        identity_id.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        vec![],
        vec![],
    );
    let bytes = crate::protocol::packet::PacketSerializer::serialize(
        &identity
            .to_tcp_packet()
            .expect("Value expected to be present"),
    )
    .expect("Value expected to be present");
    tcp.write_all(&bytes)
        .await
        .expect("Value expected to be present");
    tcp.flush().await.expect("Value expected to be present");
    super::tls::tls_accept(peer_certs, None, tcp)
        .await
        .expect("Value expected to be present")
        .0
}

/// Drive one read on a peer-closed link so the connection is OBSERVED dead.
/// Replacement no longer requires it — a same-cert redial replaces a healthy
/// link too (Android LanLink.reset) — but tests whose scenario is a dead
/// link still mark it, so the flag reflects reality.
async fn observe_link_dead(cm: &ConnectionManager, device_id: &str, generation: u64) {
    assert!(
        cm.recv_packet_current(&device_id.to_string(), generation)
            .await
            .is_err(),
        "read on a peer-closed link must fail"
    );
}

#[tokio::test]
async fn test_inbound_same_cert_duplicate_replaces_when_healthy() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept1 = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let mut peer1 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen1) = accept1
        .await
        .expect("Value expected to be present")
        .expect("first accept must succeed");
    assert!(cm.is_connected(&INBOUND_PEER_ID.to_string()).await);

    let id = INBOUND_PEER_ID.to_string();
    let loop_token = CancellationToken::new();
    cm.register_cancel_token(&id, loop_token.clone()).await;

    // Second inbound connection from the same device, same certificate,
    // while the first link is HEALTHY: Android LanLink.reset semantics —
    // the NEW socket is adopted and the old link evicted, always.
    let cm2 = cm.clone();
    let l2 = listener.clone();
    let accept2 = tokio::spawn(async move {
        let (stream, _) = l2.accept().await.expect("Value expected to be present");
        cm2.accept_incoming(stream).await
    });
    let mut peer2 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen2) = accept2
        .await
        .expect("Value expected to be present")
        .expect("duplicate accept must not error");

    assert!(gen2 > gen1, "the replacement must take a new generation");
    assert!(loop_token.is_cancelled(), "the old link's loop must end");
    assert_eq!(cm.cancel_token_count().await, 0, "and its token must go");
    assert!(cm.is_connected(&INBOUND_PEER_ID.to_string()).await);
    assert_eq!(
        cm.get_generation(&INBOUND_PEER_ID.to_string()).await,
        Some(gen2),
        "the replacement connection must be the live one"
    );

    // The evicted link is torn down by us; the new link stays open.
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 16];
    let old_read = tokio::time::timeout(std::time::Duration::from_secs(5), peer1.read(&mut buf))
        .await
        .expect("the evicted link must close promptly");
    assert!(
        matches!(old_read, Ok(0) | Err(_)),
        "the evicted link must be torn down, got {:?}",
        old_read
    );
    let new_read =
        tokio::time::timeout(std::time::Duration::from_millis(300), peer2.read(&mut buf)).await;
    assert!(
        new_read.is_err(),
        "the replacement link must NOT be torn down (timeout = still open), got {:?}",
        new_read
    );
}

#[tokio::test]
async fn test_inbound_rapid_same_cert_redial_storm() {
    // Hostile-peer scenario: the peer redials N times in rapid succession
    // with no pause between dials (the test-phone redial storm, scripted). Every
    // dial must REPLACE: generations strictly increase, exactly one live
    // link at the end, and stale-generation reads on the evicted links fail
    // fast instead of consuming the live stream.
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    const DIALS: usize = 5;
    let mut peers = Vec::new();
    let mut generations = Vec::new();
    for _ in 0..DIALS {
        let accept_cm = cm.clone();
        let accept_listener = listener.clone();
        let accept = tokio::spawn(async move {
            let (stream, _) = accept_listener
                .accept()
                .await
                .expect("Value expected to be present");
            accept_cm.accept_incoming(stream).await
        });
        let peer = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
        let (_, _, generation) = accept
            .await
            .expect("Value expected to be present")
            .expect("storm dial must not error");
        peers.push(peer);
        generations.push(generation);
    }

    for window in generations.windows(2) {
        assert!(
            window[1] > window[0],
            "generations must strictly increase across the storm: {generations:?}"
        );
    }

    // Exactly one live link — the last dial's.
    let last_gen = *generations.last().expect("Value expected to be present");
    assert!(cm.is_connected(&INBOUND_PEER_ID.to_string()).await);
    assert_eq!(
        cm.get_generation(&INBOUND_PEER_ID.to_string()).await,
        Some(last_gen),
        "the last storm dial must own the link"
    );

    // Stale-generation reads on every evicted link fail fast.
    for generation in &generations[..DIALS - 1] {
        let stale = cm
            .recv_packet_current(&INBOUND_PEER_ID.to_string(), *generation)
            .await;
        let err = stale.expect_err("an evicted generation must not read the live link");
        assert!(
            err.to_string().contains("Stale generation"),
            "unexpected error: {err}"
        );
    }

    // Every evicted peer socket was torn down by us; the live one carries
    // traffic.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = [0u8; 16];
    for peer in &mut peers[..DIALS - 1] {
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), peer.read(&mut buf))
            .await
            .expect("an evicted link must close promptly");
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "an evicted link must be torn down, got {:?}",
            read
        );
    }
    let ping = crate::protocol::packet::PacketSerializer::serialize(&Packet::ping())
        .expect("Value expected to be present");
    let live = peers.last_mut().expect("Value expected to be present");
    live.write_all(&ping)
        .await
        .expect("Value expected to be present");
    live.flush().await.expect("Value expected to be present");
    let packet = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), last_gen)
        .await
        .expect("the surviving link must carry traffic after the storm");
    assert_eq!(packet.packet_type, "kdeconnect.ping");
}

#[tokio::test]
async fn test_inbound_same_cert_replacement_when_old_link_dead() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept1 = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let peer1 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen1) = accept1
        .await
        .expect("Value expected to be present")
        .expect("first accept must succeed");
    assert!(cm.is_connected(&INBOUND_PEER_ID.to_string()).await);

    // The old link dies (peer closed): one read observes the EOF and marks
    // it dead. The redial replaces either way (F-4); this exercises the
    // dead-link case specifically.
    drop(peer1);
    observe_link_dead(&cm, INBOUND_PEER_ID, gen1).await;

    let cm2 = cm.clone();
    let l2 = listener.clone();
    let accept2 = tokio::spawn(async move {
        let (stream, _) = l2.accept().await.expect("Value expected to be present");
        cm2.accept_incoming(stream).await
    });
    let _peer2 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen2) = accept2
        .await
        .expect("Value expected to be present")
        .expect("same-cert replacement must be accepted");

    assert!(gen2 > gen1, "replacement must take a new generation");
    assert!(cm.is_connected(&INBOUND_PEER_ID.to_string()).await);
    assert_eq!(
        cm.get_generation(&INBOUND_PEER_ID.to_string()).await,
        Some(gen2),
        "the replacement connection must be the live one"
    );
}

#[tokio::test]
async fn test_inbound_different_cert_replacement_rejected() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs_a, _pa) = peer_cert_manager(INBOUND_PEER_ID);
    // Same CN (device id), different key — Android's "certificate doesn't
    // match, aborting" case.
    let (peer_certs_b, _pb) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept1 = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let mut peer1 = spawn_inbound_peer(addr, peer_certs_a.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen1) = accept1
        .await
        .expect("Value expected to be present")
        .expect("first accept must succeed");

    let cm2 = cm.clone();
    let l2 = listener.clone();
    let accept2 = tokio::spawn(async move {
        let (stream, _) = l2.accept().await.expect("Value expected to be present");
        cm2.accept_incoming(stream).await
    });
    let mut peer2 = spawn_inbound_peer(addr, peer_certs_b.clone(), INBOUND_PEER_ID).await;
    let err = accept2
        .await
        .expect("Value expected to be present")
        .expect_err("a certificate change must reject the replacement");
    assert!(
        err.to_string().contains("different certificate"),
        "unexpected error: {err}"
    );

    // The original connection is untouched.
    assert!(cm.is_connected(&INBOUND_PEER_ID.to_string()).await);
    assert_eq!(
        cm.get_generation(&INBOUND_PEER_ID.to_string()).await,
        Some(gen1),
        "rejected replacement must not disturb the existing connection"
    );

    // ... and still fully functional: traffic on the original link flows
    // exactly as if the hostile redial never happened.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let ping = crate::protocol::packet::PacketSerializer::serialize(&Packet::ping())
        .expect("Value expected to be present");
    peer1
        .write_all(&ping)
        .await
        .expect("Value expected to be present");
    peer1.flush().await.expect("Value expected to be present");
    let packet = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), gen1)
        .await
        .expect("the untouched link must still carry traffic");
    assert_eq!(packet.packet_type, "kdeconnect.ping");

    // The rejected socket is closed, not adopted.
    let mut buf = [0u8; 16];
    let rejected_read =
        tokio::time::timeout(std::time::Duration::from_secs(5), peer2.read(&mut buf))
            .await
            .expect("the rejected socket must close promptly");
    assert!(
        matches!(rejected_read, Ok(0) | Err(_)),
        "the rejected socket must be closed, got {:?}",
        rejected_read
    );
}

// Generation-aware cleanup for
// the replacement path. The stale loop's exit arms used to remove the
// cancel token and mark the device Disconnected unconditionally — both
// clobber the live replacement when the evicted loop runs late.

#[tokio::test]
async fn test_stale_generation_recv_cannot_read_replacement_stream() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept1 = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let _peer1 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen1) = accept1
        .await
        .expect("Value expected to be present")
        .expect("first accept must succeed");

    // Same-cert redial: F-4 replacement path (the old link is marked
    // observed-dead first, though replacement no longer requires it).
    drop(_peer1);
    observe_link_dead(&cm, INBOUND_PEER_ID, gen1).await;

    let cm2 = cm.clone();
    let l2 = listener.clone();
    let accept2 = tokio::spawn(async move {
        let (stream, _) = l2.accept().await.expect("Value expected to be present");
        cm2.accept_incoming(stream).await
    });
    let mut peer2 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen2) = accept2
        .await
        .expect("Value expected to be present")
        .expect("same-cert replacement must be accepted");

    assert!(
        cm.is_current_generation(&INBOUND_PEER_ID.to_string(), gen2)
            .await
    );
    assert!(
        !cm.is_current_generation(&INBOUND_PEER_ID.to_string(), gen1)
            .await
    );

    // The replacement sends a packet; a STALE task's read must fail fast
    // instead of consuming it off the new stream. Before the
    // generation-scoped read this returned the replacement's packet — two
    // readers interleaved on one TLS stream.
    use tokio::io::AsyncWriteExt;
    let bytes = crate::protocol::packet::PacketSerializer::serialize(&Packet::ping())
        .expect("Value expected to be present");
    peer2
        .write_all(&bytes)
        .await
        .expect("Value expected to be present");
    peer2.flush().await.expect("Value expected to be present");

    let stale = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), gen1)
        .await;
    let err = stale.expect_err("a stale generation must not read the replacement's stream");
    assert!(
        err.to_string().contains("Stale generation"),
        "unexpected error: {err}"
    );

    // The live generation reads the packet normally.
    let packet = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), gen2)
        .await
        .expect("the live generation must read the replacement's stream");
    assert_eq!(packet.packet_type, "kdeconnect.ping");
}

#[tokio::test]
async fn test_stale_loop_cannot_remove_replacement_cancel_token() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept1 = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let _peer1 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen1) = accept1
        .await
        .expect("Value expected to be present")
        .expect("first accept must succeed");

    // The old link is marked observed-dead before the redial replaces it,
    // though replacement no longer requires it.
    drop(_peer1);
    observe_link_dead(&cm, INBOUND_PEER_ID, gen1).await;

    let cm2 = cm.clone();
    let l2 = listener.clone();
    let accept2 = tokio::spawn(async move {
        let (stream, _) = l2.accept().await.expect("Value expected to be present");
        cm2.accept_incoming(stream).await
    });
    let _peer2 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen2) = accept2
        .await
        .expect("Value expected to be present")
        .expect("same-cert replacement must be accepted");

    // The replacement's listener registered its cancel token.
    let device_id = INBOUND_PEER_ID.to_string();
    let new_token = tokio_util::sync::CancellationToken::new();
    cm.register_cancel_token(&device_id, new_token.clone())
        .await;

    // The evicted loop's cancel arm runs LATE — after the replacement
    // registered. It must not strip the replacement's token (before the
    // generation check it removed the map entry unconditionally).
    assert!(
        !cm.remove_cancel_token_if_current(&device_id, gen1).await,
        "stale generation must report not-current and remove nothing"
    );
    cm.cancel_loop(&device_id).await;
    assert!(
        new_token.is_cancelled(),
        "the replacement's token must still be registered and cancellable"
    );

    // The live generation's cleanup does remove it.
    let another = tokio_util::sync::CancellationToken::new();
    cm.register_cancel_token(&device_id, another.clone()).await;
    assert!(
        cm.remove_cancel_token_if_current(&device_id, gen2).await,
        "current generation must report current"
    );
    cm.cancel_loop(&device_id).await;
    assert!(
        !another.is_cancelled(),
        "a removed token must be gone from the map"
    );
}

#[tokio::test]
async fn test_disconnect_reports_whether_generation_owns_link() {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("server-self-aaaaaaaaaaaaaaaaaaaa", "Test Server");
    let client_cm =
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");

    let server = server_cm.clone();
    let h = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            server
                .accept_test("clientaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), stream)
                .await
                .expect("Value expected to be present");
        }
    });

    let device_id = "serveraaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen1 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");
    client_cm
        .connect(&device_id, addr)
        .await
        .expect("Value expected to be present");
    let gen2 = client_cm
        .get_generation(&device_id)
        .await
        .expect("Value expected to be present");

    // Stale generation: the replacement owns the link — report false, and
    // the loop's caller must skip lifecycle/token cleanup.
    let owned = client_cm
        .disconnect(&device_id, gen1)
        .await
        .expect("Value expected to be present");
    assert!(!owned, "stale generation must not own the link");
    assert!(client_cm.is_connected(&device_id).await);

    // Current generation: torn down, report true.
    let owned = client_cm
        .disconnect(&device_id, gen2)
        .await
        .expect("Value expected to be present");
    assert!(owned, "current generation must own the link");
    assert!(!client_cm.is_connected(&device_id).await);

    // Already-empty slot: nothing newer holds it, still report true.
    let owned = client_cm
        .disconnect(&device_id, gen2)
        .await
        .expect("Value expected to be present");
    assert!(owned, "an empty slot has no newer owner");

    h.await.expect("Value expected to be present");
}

#[tokio::test]
async fn test_stale_generation_cannot_register_cancel_token() {
    init_crypto();
    let (cm, _t) = setup();
    cm.set_device_identity(INBOUND_OUR_ID, "Us");
    let cm = Arc::new(cm);
    let (peer_certs, _pt) = peer_cert_manager(INBOUND_PEER_ID);

    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present"),
    );
    let addr = listener.local_addr().expect("Value expected to be present");

    let cm1 = cm.clone();
    let l1 = listener.clone();
    let accept1 = tokio::spawn(async move {
        let (stream, _) = l1.accept().await.expect("Value expected to be present");
        cm1.accept_incoming(stream).await
    });
    let _peer1 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen1) = accept1
        .await
        .expect("Value expected to be present")
        .expect("first accept must succeed");

    // The old link is marked observed-dead before the redial replaces it,
    // though replacement no longer requires it.
    drop(_peer1);
    observe_link_dead(&cm, INBOUND_PEER_ID, gen1).await;

    let cm2 = cm.clone();
    let l2 = listener.clone();
    let accept2 = tokio::spawn(async move {
        let (stream, _) = l2.accept().await.expect("Value expected to be present");
        cm2.accept_incoming(stream).await
    });
    let _peer2 = spawn_inbound_peer(addr, peer_certs.clone(), INBOUND_PEER_ID).await;
    let (_, _, gen2) = accept2
        .await
        .expect("Value expected to be present")
        .expect("same-cert replacement must be accepted");

    let device_id = INBOUND_PEER_ID.to_string();

    // A stale handler (redial landed before it registered) must NOT
    // overwrite the replacement's token slot: registration refused,
    // nothing inserted (before the atomic check-and-insert it registered
    // unconditionally).
    let stale_token = tokio_util::sync::CancellationToken::new();
    assert!(
        !cm.register_cancel_token_if_current(&device_id, stale_token.clone(), gen1)
            .await,
        "stale generation must not register"
    );
    cm.cancel_loop(&device_id).await;
    assert!(
        !stale_token.is_cancelled(),
        "a refused registration must not be in the token map"
    );

    // The live generation registers and is cancellable.
    let live_token = tokio_util::sync::CancellationToken::new();
    assert!(
        cm.register_cancel_token_if_current(&device_id, live_token.clone(), gen2)
            .await,
        "current generation must register"
    );
    cm.cancel_loop(&device_id).await;
    assert!(live_token.is_cancelled());
}

// Parity gaps (docs/parity-checklist.md, gaps 2 and 4): the steady-state
// read must tolerate packets up to 32 MiB, skip oversized lines, and skip
// blank lines — the references do all three (landevicelink.cpp:19,98-101,
// LanLink.java:46,85-91) without killing the link.

/// Gap 2, first half: a steady-state packet between 512 KiB and 32 MiB is
/// received intact — the 512 KiB cap applies to the pre-auth identity read
/// only.
#[tokio::test]
async fn test_steady_state_packet_up_to_32mib_is_received() {
    let (cm, mut peer, generation, _t, _pt) = setup_inbound_link().await;

    use tokio::io::AsyncWriteExt;
    let big = "x".repeat(600 * 1024);
    let packet = Packet::new(
        "kdeconnect.clipboard".to_string(),
        serde_json::json!({"content": big}),
    );
    let bytes = crate::protocol::packet::PacketSerializer::serialize(&packet)
        .expect("Value expected to be present");
    assert!(
        bytes.len() > 524_288,
        "the test packet must exceed the identity-read cap"
    );
    // The write runs concurrently with the read: the daemon only reads once
    // recv is called, and a write larger than the kernel buffers would
    // otherwise stall forever.
    let writer = tokio::spawn(async move {
        peer.write_all(&bytes)
            .await
            .expect("Value expected to be present");
        peer.flush().await.expect("Value expected to be present");
    });

    let got = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), generation)
        .await
        .expect("a steady-state packet under 32 MiB must be received");
    assert_eq!(got.packet_type, "kdeconnect.clipboard");
    assert_eq!(
        got.body
            .get("content")
            .and_then(|v| v.as_str())
            .map(str::len),
        Some(600 * 1024)
    );
    writer.await.expect("Value expected to be present");
}

/// Gap 2, second half: a line OVER 32 MiB is consumed and discarded — the
/// link survives and the NEXT packet is delivered (references: skip-and-
/// continue, not disconnect).
#[tokio::test]
async fn test_oversize_steady_state_line_is_skipped_link_survives() {
    let (cm, mut peer, generation, _t, _pt) = setup_inbound_link().await;

    use tokio::io::AsyncWriteExt;
    let mut junk = vec![b'a'; 32 * 1024 * 1024 + 1];
    junk.push(b'\n');
    let ping = crate::protocol::packet::PacketSerializer::serialize(&Packet::ping())
        .expect("Value expected to be present");
    // Concurrent with the read — see the note on the 600 KiB test.
    let writer = tokio::spawn(async move {
        peer.write_all(&junk)
            .await
            .expect("Value expected to be present");
        peer.write_all(&ping)
            .await
            .expect("Value expected to be present");
        peer.flush().await.expect("Value expected to be present");
    });

    let got = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), generation)
        .await
        .expect("an oversize line must be skipped, not kill the link");
    assert_eq!(got.packet_type, "kdeconnect.ping");
    assert!(
        cm.is_connected(&INBOUND_PEER_ID.to_string()).await,
        "the link must survive an oversize line"
    );
    writer.await.expect("Value expected to be present");
}

/// Gap 4: blank lines in the stream are skipped, not fatal.
#[tokio::test]
async fn test_blank_lines_are_skipped() {
    let (cm, mut peer, generation, _t, _pt) = setup_inbound_link().await;

    use tokio::io::AsyncWriteExt;
    peer.write_all(b"\n\r\n   \n")
        .await
        .expect("Value expected to be present");
    let ping = crate::protocol::packet::PacketSerializer::serialize(&Packet::ping())
        .expect("Value expected to be present");
    peer.write_all(&ping)
        .await
        .expect("Value expected to be present");
    peer.flush().await.expect("Value expected to be present");

    let got = cm
        .recv_packet_current(&INBOUND_PEER_ID.to_string(), generation)
        .await
        .expect("blank lines must be skipped, not kill the link");
    assert_eq!(got.packet_type, "kdeconnect.ping");
}

// Gap D (parity-checklist.md § Lifecycle, vk #998 Task 2.3): send-side
// capability gating. `record_peer_capabilities` is `pub(crate)`, reachable
// directly from this module (a descendant of `connection`), so these tests
// drive the gate's logic directly rather than through a full identity
// exchange — `test_capability_gating_wired_from_real_identity_exchange`
// below covers that the PRODUCTION wiring (accept_incoming /
// connect_to_device) actually populates the map from a real identity.

/// A raw connected pair (no identity exchange — `client_cm.connect` /
/// `server_cm.accept_test`), for driving `send_packet`'s gate directly via
/// `record_peer_capabilities` without needing a full TLS + identity dance.
async fn setup_gated_pair() -> (
    Arc<ConnectionManager>,
    Arc<ConnectionManager>,
    String,
    tempfile::TempDir,
) {
    init_crypto();
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let client_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    let server_cm = Arc::new(
        ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present"),
    );
    server_cm.set_device_identity("gate-server-aaaaaaaaaaaaaaaaaaaa", "Server");

    let peer_device_id = "gate-peer-device-aaaaaaaaaaaaaaaa".to_string();
    let accept_cm = server_cm.clone();
    let accept_id = peer_device_id.clone();
    let accept = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        accept_cm
            .accept_test(accept_id, stream)
            .await
            .expect("Value expected to be present")
    });

    client_cm
        .connect(&peer_device_id, addr)
        .await
        .expect("Value expected to be present");
    accept.await.expect("Value expected to be present");

    (client_cm, server_cm, peer_device_id, temp_dir)
}

#[tokio::test]
async fn test_send_packet_refuses_unsupported_capability() {
    let (client_cm, _server_cm, peer_id, _t) = setup_gated_pair().await;

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let packet = Packet::new(
        "kdeconnect.mousepad.request".to_string(),
        serde_json::json!({}),
    );
    let err = client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect_err("a type the peer never advertised must be refused");
    assert_eq!(err.code().http_status(), 400, "must reach the API as a 4xx");
    match err {
        crate::utils::errors::Error::CapabilityNotSupported {
            device_id,
            packet_type,
        } => {
            assert_eq!(device_id, peer_id);
            assert_eq!(packet_type, "kdeconnect.mousepad.request");
        }
        other => panic!("expected CapabilityNotSupported, got: {other:?}"),
    }
}

#[tokio::test]
async fn test_send_packet_allows_advertised_capability() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let packet = Packet::ping();
    client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect("an advertised type must send");

    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.ping");
}

#[tokio::test]
async fn test_send_packet_exempts_identity_and_pair() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;

    // The peer's advertised caps carry NEITHER identity NOR pair — real
    // peers never advertise those as plugin capabilities either, since
    // they're protocol packets, not plugin packets.
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let identity = Identity::new(
        "us-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Us".to_string(),
        crate::device::types::DeviceType::Desktop,
        vec![],
        vec![],
    );
    client_cm
        .send_packet(&peer_id, &identity.to_packet().expect("to_packet"))
        .await
        .expect("kdeconnect.identity must be exempt from gating");
    client_cm
        .send_packet(&peer_id, &Packet::pair_request())
        .await
        .expect("kdeconnect.pair must be exempt from gating");

    // Drain both off the wire so the test doesn't depend on socket buffer
    // capacity happening to be large enough to swallow two small packets.
    let first = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    let second = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert!(first.is_identity() || second.is_identity());
    assert!(first.is_pair() || second.is_pair());
}

/// The empty-caps-device ordering case named in the brief: a device we've
/// never exchanged capabilities with (no map entry at all) must NOT have
/// plugin sends silently start failing — unknown caps means "don't gate",
/// not "gate everything". Upstream gates unconditionally because its caps
/// always arrive with identity; ordering here isn't guaranteed the same
/// way (see record_peer_capabilities's doc).
#[tokio::test]
async fn test_send_packet_allows_when_peer_capabilities_unknown() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;
    // Deliberately never call record_peer_capabilities.

    let packet = Packet::new(
        "kdeconnect.mousepad.request".to_string(),
        serde_json::json!({}),
    );
    client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect("a device with no known capabilities must not be gated");

    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.mousepad.request");
}

/// A device that comes back taking less than it did is sent less: the
/// second, shorter list is the one the gate reads.
#[tokio::test]
async fn a_device_that_comes_back_with_less_is_sent_less() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &[
                "kdeconnect.ping".to_string(),
                "kdeconnect.lock.request".to_string(),
            ],
            &[
                "kdeconnect.ping".to_string(),
                "kdeconnect.lock.request".to_string(),
            ],
        )
        .await;
    let lock = Packet::new(
        "kdeconnect.lock.request".to_string(),
        serde_json::json!({ "setLocked": true }),
    );
    client_cm
        .send_packet(&peer_id, &lock)
        .await
        .expect("a type the peer takes must send");
    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.lock.request");

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;
    let err = client_cm
        .send_packet(&peer_id, &lock)
        .await
        .expect_err("a type the peer no longer takes must be refused");
    assert_eq!(err.code().http_status(), 400, "must reach the API as a 4xx");
    match err {
        crate::utils::errors::Error::CapabilityNotSupported {
            device_id,
            packet_type,
        } => {
            assert_eq!(device_id, peer_id);
            assert_eq!(packet_type, "kdeconnect.lock.request");
        }
        other => panic!("expected CapabilityNotSupported, got: {other:?}"),
    }
}

/// With no switches handed over (every test that builds a manager by hand,
/// and any caller that never calls `set_plugin_switches`), every plugin
/// counts as on — the behaviour before switches existed.
#[test]
fn test_plugin_enabled_is_true_when_no_switches_are_set() {
    let (cm, _temp) = setup();
    assert!(cm.plugin_enabled("battery", "device1"));
    assert!(cm.plugin_enabled("screensaver-inhibit", "device1"));
}

/// Once the switches are handed over, `plugin_enabled` answers what they
/// answer, per plugin and per device.
#[tokio::test]
async fn test_plugin_enabled_follows_the_switches_once_they_are_set() {
    let (cm, _temp) = setup();
    let config = crate::config::settings::PluginsConfig {
        enable: Vec::new(),
        disable: vec!["battery".to_string()],
    };
    let dir = tempfile::TempDir::new().expect("Value expected to be present");
    let switches = Arc::new(crate::plugins::PluginSwitches::new(
        &config,
        Some(dir.path().join("plugin-settings.json")),
    ));
    switches.set("d1", "battery", true).await.expect("set");
    cm.set_plugin_switches(switches);

    assert!(
        cm.plugin_enabled("battery", "d1"),
        "the device's own override"
    );
    assert!(!cm.plugin_enabled("battery", "d2"), "the config list");
    assert!(cm.plugin_enabled("ping", "d1"));
    assert!(
        !cm.plugin_enabled("shareinputdevices", "d1"),
        "off by default"
    );
}

/// Switches from `config` that know one owner of one packet type.
fn switches_naming(
    config: &crate::config::settings::PluginsConfig,
    plugin: &str,
    packet_type: &str,
) -> Arc<crate::plugins::PluginSwitches> {
    let switches = Arc::new(crate::plugins::PluginSwitches::new(config, None));
    switches.register_outgoing(plugin, &[packet_type.to_string()]);
    switches
}

fn no_plugin_lists() -> crate::config::settings::PluginsConfig {
    crate::config::settings::PluginsConfig::default()
}

/// A packet type whose only sending plugin is off for this device is
/// refused before anything reaches the wire: a typed `PluginDisabled`
/// naming the plugin, nothing sent, the link left up.
#[tokio::test]
async fn test_send_packet_refuses_a_type_whose_only_owner_is_off() {
    use crate::utils::log_capture::{capture_logs_async, has_event};
    let (client_cm, _server_cm, peer_id, _t) = setup_gated_pair().await;
    let config = crate::config::settings::PluginsConfig {
        enable: Vec::new(),
        disable: vec!["battery".to_string()],
    };
    client_cm.set_plugin_switches(switches_naming(
        &config,
        "battery",
        "kdeconnect.battery.request",
    ));
    // The peer advertises the type, so the capability gate alone would
    // let it through.
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.battery.request".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;
    let request = Packet::new(
        "kdeconnect.battery.request".to_string(),
        serde_json::json!({"request": true}),
    );

    let mut outcome = None;
    let lines = capture_logs_async(|| async {
        outcome = Some(client_cm.send_packet(&peer_id, &request).await);
    })
    .await;

    match outcome.expect("one send") {
        Err(crate::utils::errors::Error::PluginDisabled { device_id, plugin }) => {
            assert_eq!(device_id, peer_id);
            assert_eq!(plugin, "battery");
        }
        other => panic!("expected PluginDisabled, got: {other:?}"),
    }
    assert!(
        has_event(&lines, "send_refused_plugin_disabled"),
        "{lines:?}"
    );
    assert_eq!(
        client_cm
            .get_connection_info(&peer_id)
            .await
            .expect("Value expected to be present")
            .packets_sent,
        0,
        "nothing went on the wire"
    );
    assert!(
        client_cm.is_connected(&peer_id).await,
        "a refusal is not a link failure"
    );
}

/// Two plugins send one type and only one of them is off: a send that
/// names no plugin still goes, since one owner of the type is on.
#[tokio::test]
async fn test_send_packet_sends_when_any_owner_is_on() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;
    let config = crate::config::settings::PluginsConfig {
        enable: Vec::new(),
        disable: vec!["owner-off".to_string()],
    };
    let switches = Arc::new(crate::plugins::PluginSwitches::new(&config, None));
    switches.register_outgoing("owner-off", &["kdeconnect.notification".to_string()]);
    switches.register_outgoing("owner-on", &["kdeconnect.notification".to_string()]);
    client_cm.set_plugin_switches(switches);
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.notification".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let packet = Packet::new("kdeconnect.notification".to_string(), serde_json::json!({}));
    client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect("one enabled owner is enough");

    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.notification");
}

/// The plugin gate exempts `kdeconnect.identity` and `kdeconnect.pair`
/// exactly as the capability gate does — even with every owner of those
/// types turned off, pairing must never be blocked by a plugin switch.
#[tokio::test]
async fn test_send_packet_exempts_identity_and_pair_from_the_plugin_gate() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;
    let config = crate::config::settings::PluginsConfig {
        enable: Vec::new(),
        disable: vec!["protocol-owner".to_string()],
    };
    let switches = Arc::new(crate::plugins::PluginSwitches::new(&config, None));
    switches.register_outgoing(
        "protocol-owner",
        &[
            "kdeconnect.identity".to_string(),
            "kdeconnect.pair".to_string(),
        ],
    );
    client_cm.set_plugin_switches(switches);
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let identity = Identity::new(
        "us-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Us".to_string(),
        crate::device::types::DeviceType::Desktop,
        vec![],
        vec![],
    );
    client_cm
        .send_packet(&peer_id, &identity.to_packet().expect("to_packet"))
        .await
        .expect("kdeconnect.identity must be exempt from the plugin gate");
    client_cm
        .send_packet(&peer_id, &Packet::pair_request())
        .await
        .expect("kdeconnect.pair must be exempt from the plugin gate");

    let first = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    let second = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert!(first.is_identity() && second.is_pair());
}

/// A device's own override lifts the refusal: the gate reads the switch
/// live, not a value cached from the first refusal.
#[tokio::test]
async fn test_send_packet_refusal_lifts_when_the_device_turns_the_plugin_on() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;
    let switches = switches_naming(&no_plugin_lists(), "battery", "kdeconnect.battery.request");
    client_cm.set_plugin_switches(switches.clone());
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.battery.request".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;
    switches.set(&peer_id, "battery", false).await.expect("set");
    let request = Packet::new(
        "kdeconnect.battery.request".to_string(),
        serde_json::json!({"request": true}),
    );
    assert!(matches!(
        client_cm.send_packet(&peer_id, &request).await,
        Err(crate::utils::errors::Error::PluginDisabled { .. })
    ));

    switches.set(&peer_id, "battery", true).await.expect("set");

    client_cm
        .send_packet(&peer_id, &request)
        .await
        .expect("the device turned the plugin on");
    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.battery.request");
}

fn config_disabling(plugin: &str) -> crate::config::settings::PluginsConfig {
    crate::config::settings::PluginsConfig {
        enable: Vec::new(),
        disable: vec![plugin.to_string()],
    }
}

/// A plugin that is off answers 409 even to a peer that does not take
/// the packet type: the switch is the user's own answer and comes first,
/// as the API promises, and as upstream, where an off plugin is never
/// created and so never sends. The capability refusal is for plugins
/// that are on.
#[tokio::test]
async fn test_an_off_plugin_is_refused_as_off_before_the_peer_capabilities_are_checked() {
    let (client_cm, _server_cm, peer_id, _t) = setup_gated_pair().await;
    client_cm.set_plugin_switches(switches_naming(
        &config_disabling("ping"),
        "ping",
        "kdeconnect.ping",
    ));
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.battery".to_string()],
            &["kdeconnect.battery".to_string()],
        )
        .await;

    let outcome = client_cm
        .send_packet_from("ping", &peer_id, &Packet::ping())
        .await;

    assert!(
        matches!(
            outcome,
            Err(crate::utils::errors::Error::PluginDisabled { .. })
        ),
        "{outcome:?}"
    );
}

/// A sender that names its plugin is judged by THAT plugin's switch, not
/// by who sends the packet type. `ping` is off for the device and
/// `battery` — on — is the only owner the type index knows for
/// `kdeconnect.ping`, so the type gate alone would let the packet through.
#[tokio::test]
async fn test_send_packet_from_refuses_when_the_named_plugin_is_off() {
    use crate::utils::log_capture::{capture_logs_async, has_event};
    let (client_cm, _server_cm, peer_id, _t) = setup_gated_pair().await;
    client_cm.set_plugin_switches(switches_naming(
        &config_disabling("ping"),
        "battery",
        "kdeconnect.ping",
    ));
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let mut outcome = None;
    let lines = capture_logs_async(|| async {
        outcome = Some(
            client_cm
                .send_packet_from("ping", &peer_id, &Packet::ping())
                .await,
        );
    })
    .await;

    match outcome.expect("one send") {
        Err(crate::utils::errors::Error::PluginDisabled { device_id, plugin }) => {
            assert_eq!(device_id, peer_id);
            assert_eq!(plugin, "ping", "the refusal names the sender");
        }
        other => panic!("expected PluginDisabled, got: {other:?}"),
    }
    assert!(
        has_event(&lines, "send_refused_plugin_disabled"),
        "{lines:?}"
    );
    assert_eq!(
        client_cm
            .get_connection_info(&peer_id)
            .await
            .expect("Value expected to be present")
            .packets_sent,
        0,
        "nothing went on the wire"
    );
    assert!(
        client_cm.is_connected(&peer_id).await,
        "a refusal is not a link failure"
    );
}

/// A pair whose peer advertises `kdeconnect.mousepad.request`, with the
/// switches as the daemon has them once `remotekeyboard` is turned off and
/// `shareinputdevices` — off by default — is turned on for the peer. The
/// shareinputdevices relay sends a type that only `remotekeyboard`
/// declares.
async fn mousepad_relay_pair() -> (
    Arc<ConnectionManager>,
    Arc<ConnectionManager>,
    String,
    Packet,
) {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;
    let switches = switches_naming(
        &config_disabling("remotekeyboard"),
        "remotekeyboard",
        "kdeconnect.mousepad.request",
    );
    switches
        .set(&peer_id, "shareinputdevices", true)
        .await
        .expect("Value expected to be present");
    client_cm.set_plugin_switches(switches);
    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.mousepad.request".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;
    let packet = Packet::new(
        "kdeconnect.mousepad.request".to_string(),
        serde_json::json!({"key": "a"}),
    );
    (client_cm, server_cm, peer_id, packet)
}

/// The relay names itself, so its own switch decides: the packet goes
/// although the plugin that declares its type is off for the device.
#[tokio::test]
async fn test_send_packet_from_is_judged_by_the_named_plugins_switch() {
    let (client_cm, server_cm, peer_id, packet) = mousepad_relay_pair().await;

    client_cm
        .send_packet_from("shareinputdevices", &peer_id, &packet)
        .await
        .expect("the relay's own plugin is on for the device");

    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.mousepad.request");
}

/// A caller that names no plugin is still judged by the packet type: the
/// same packet through `send_packet` is refused, in the name of the only
/// plugin that declares the type.
#[tokio::test]
async fn test_send_packet_still_refuses_by_type_when_no_plugin_is_named() {
    let (client_cm, _server_cm, peer_id, packet) = mousepad_relay_pair().await;

    match client_cm.send_packet(&peer_id, &packet).await {
        Err(crate::utils::errors::Error::PluginDisabled { plugin, .. }) => {
            assert_eq!(plugin, "remotekeyboard");
        }
        other => panic!("expected PluginDisabled, got: {other:?}"),
    }
}

/// A sender that names a plugin which is off still sends identity and
/// pair packets: no switch can block pairing.
#[tokio::test]
async fn test_send_packet_from_exempts_identity_and_pair() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;
    client_cm.set_plugin_switches(switches_naming(
        &config_disabling("protocol-owner"),
        "protocol-owner",
        "kdeconnect.ping",
    ));

    let identity = Identity::new(
        "us-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Us".to_string(),
        crate::device::types::DeviceType::Desktop,
        vec![],
        vec![],
    );
    client_cm
        .send_packet_from(
            "protocol-owner",
            &peer_id,
            &identity.to_packet().expect("to_packet"),
        )
        .await
        .expect("kdeconnect.identity must be exempt from the plugin gate");
    client_cm
        .send_packet_from("protocol-owner", &peer_id, &Packet::pair_request())
        .await
        .expect("kdeconnect.pair must be exempt from the plugin gate");

    let first = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    let second = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert!(first.is_identity() && second.is_pair());
}

/// A packet can wait behind another one on a slow link. If the device is
/// unpaired in the meantime, the packet must not go out when its turn
/// comes.
#[tokio::test]
async fn test_a_queued_packet_is_not_sent_once_the_device_is_unpaired() {
    use crate::utils::test_support::{live_link_pair, pin_link};
    let peer = "queued-peer-aaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let (cm, _far_end, _certs) = live_link_pair("queued-self-aaaaaaaaaaaaaaaaaaaaaaa", &peer).await;
    pin_link(&cm, &peer).await;
    let cm = Arc::new(cm);
    let paired = super::PairedDevices::default();
    paired
        .write()
        .await
        .insert(peer.clone(), jiff::Timestamp::now());
    cm.set_paired_source(paired.clone());
    cm.send_packet(&peer, &Packet::ping())
        .await
        .expect("paired");

    let link = cm.connections.read().await.get(&peer).cloned();
    let link = link.expect("a link");
    let busy = link.write_stream.lock().await;
    let queued = tokio::spawn({
        let (cm, peer) = (cm.clone(), peer.clone());
        async move { cm.send_packet(&peer, &Packet::ping()).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!queued.is_finished(), "it waits for the writer");
    paired.write().await.remove(&peer);
    drop(busy);

    let sent = queued.await.expect("no panic");
    assert!(matches!(sent, Err(Error::DeviceNotPaired(_))), "{sent:?}");
    assert!(cm.is_connected(&peer).await, "a refusal is not a dead link");
}

/// `connected_device_ids_with` lists a connected device only when the
/// plugin is on for it: not one the plugin is turned off for, and none at
/// all for a plugin that is off by default.
#[tokio::test]
async fn test_connected_device_ids_with_leaves_out_devices_the_plugin_is_off_for() {
    use crate::utils::test_support::{link_from, live_link_pair};
    const OFF: &str = "switch-off-peer-aaaaaaaaaaaaaaaaaaa";
    const ON: &str = "switch-on-peer-aaaaaaaaaaaaaaaaaaaa";
    let (cm, _off_end, _certs) = live_link_pair("switch-self-aaaaaaaaaaaaaaaaaaaa", OFF).await;
    let (_on_end, second) = link_from(&cm, "switch-self-aaaaaaaaaaaaaaaaaaaa", ON).await;
    let both = || vec![OFF.to_string(), ON.to_string()];
    {
        let mut all = cm.connected_device_ids().await;
        all.sort();
        assert_eq!(all, both(), "two live links");
    }
    let switches = Arc::new(crate::plugins::PluginSwitches::new(
        &no_plugin_lists(),
        None,
    ));
    switches
        .set(OFF, "battery", false)
        .await
        .expect("Value expected to be present");
    cm.set_plugin_switches(switches.clone());

    let mut ids = cm.connected_device_ids_with("battery").await;
    ids.sort();
    assert_eq!(
        ids,
        vec![ON.to_string()],
        "only the device the plugin is on for"
    );
    assert!(
        cm.connected_device_ids_with("sendnotifications")
            .await
            .is_empty(),
        "off by default, and turned on for nobody"
    );

    switches
        .set(ON, "sendnotifications", true)
        .await
        .expect("Value expected to be present");
    let mut ids = cm.connected_device_ids_with("sendnotifications").await;
    ids.sort();
    assert_eq!(ids, vec![ON.to_string()], "on for one device only");
    let mut ids = cm.connected_device_ids_with("ping").await;
    ids.sort();
    assert_eq!(ids, both(), "on everywhere");
    second.abort();
}

/// A capability update (e.g. a fresh identity re-announcing a newly
/// installed plugin) must re-allow a previously-refused type — the gate
/// reads the CURRENT map, not a value cached from the first refusal.
#[tokio::test]
async fn test_capability_update_re_allows_previously_refused_type() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let packet = Packet::new(
        "kdeconnect.mousepad.request".to_string(),
        serde_json::json!({}),
    );
    client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect_err("must be refused before the capability update");

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &[
                "kdeconnect.ping".to_string(),
                "kdeconnect.mousepad.request".to_string(),
            ],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect("must be allowed after the capability update");

    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.mousepad.request");
}

/// A link that was replaced while it said who it is must not speak for the
/// one that replaced it.
#[tokio::test]
async fn test_a_replaced_link_does_not_record_its_capabilities() {
    let (client_cm, _server_cm, peer_id, _t) = setup_gated_pair().await;
    let generation = client_cm.connections.read().await[&peer_id].generation;
    let says = |what: &str| {
        let what = vec![what.to_string()];
        Identity::new(
            peer_id.clone(),
            "Peer".to_string(),
            crate::device::types::DeviceType::Phone,
            what.clone(),
            what,
        )
    };
    for (what, generation, is_current) in [
        ("kdeconnect.ping", generation, true),
        ("kdeconnect.old", generation - 1, false),
    ] {
        let identity = says(what);
        let recorded = client_cm.record_capabilities_if_current(&identity, generation);
        assert_eq!(recorded.await, is_current);
    }
    let recorded = client_cm.peer_incoming_capabilities(&peer_id).await;
    assert_eq!(recorded.expect("recorded"), ["kdeconnect.ping"]);
}

/// A subsequent empty-caps identity (legitimate or hostile) must NOT wipe
/// capabilities already learned — same non-empty-both guard as
/// `Device::apply_capability_update`.
#[tokio::test]
async fn test_record_peer_capabilities_empty_update_does_not_erase_known_caps() {
    let (client_cm, server_cm, peer_id, _t) = setup_gated_pair().await;

    client_cm
        .record_peer_capabilities(
            &peer_id,
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;
    // A hostile or legitimately-empty follow-up identity must be a no-op.
    client_cm.record_peer_capabilities(&peer_id, &[], &[]).await;

    let packet = Packet::ping();
    client_cm
        .send_packet(&peer_id, &packet)
        .await
        .expect("previously-known capabilities must survive an empty update");

    let received = server_cm
        .recv_packet(&peer_id)
        .await
        .expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.ping");
}

/// Proves the PRODUCTION wiring, not just the gate's logic: a real
/// `connect_to_device` identity exchange populates `peer_capabilities`
/// from the remote identity's advertised `incomingCapabilities`, and
/// `send_packet` gates on it immediately afterward with no test-only
/// setup step.
#[tokio::test]
async fn test_capability_gating_wired_from_real_identity_exchange() {
    // TWO separate certificate managers, one per party. `tls_connect` /
    // `tls_accept` present the manager's fixed-path OWN cert (own.crt /
    // own.key) as the party's identity — sharing ONE manager between both
    // sides of a real handshake would make the remote peer's TLS client
    // cert carry OUR own CN instead of its own, since `connect_to_device`
    // already calls `ensure_own_certificate(our_id, ...)` on whatever
    // manager it holds.
    let our_temp = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(our_temp.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let peer_temp = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager_peer = Arc::new(CertificateManager::new(peer_temp.path().to_path_buf()));
    cert_manager_peer
        .init()
        .expect("Value expected to be present");

    let our_id = "wiring-our-device-aaaaaaaaaaaaaaaa";
    let remote_id = "wiring-remote-device-aaaaaaaaaaaa";

    let cm = ConnectionManager::new(cert_manager.clone()).expect("Value expected to be present");
    cm.set_device_identity(our_id, "Our Device");
    let our_identity = cm.get_identity().expect("Value expected to be present");

    // The remote peer advertises ONLY kdeconnect.ping as an incoming
    // capability — it never asked for kdeconnect.mousepad.request.
    let remote_identity = Identity::new(
        remote_id.to_string(),
        "Remote Device".to_string(),
        crate::device::types::DeviceType::Phone,
        vec!["kdeconnect.ping".to_string()],
        vec!["kdeconnect.ping".to_string()],
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Value expected to be present");
    let addr = listener.local_addr().expect("Value expected to be present");

    let remote_handle = tokio::spawn(async move {
        let (tcp_stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        let mut buf_reader = tokio::io::BufReader::new(tcp_stream);
        use tokio::io::AsyncBufReadExt;
        let mut line = Vec::new();
        buf_reader
            .read_until(b'\n', &mut line)
            .await
            .expect("Value expected to be present");
        let _ = PacketSerializer::deserialize(&line).expect("Value expected to be present");

        // `connect_to_device` (outbound.rs) dials expecting the PEER to
        // drive TLS as the client and plays TLS SERVER itself (reversed-
        // role convention: whoever initiated TCP is the TLS server). This
        // test's remote peer is on the other end of that dial, so it
        // takes the TLS CLIENT role via `tls_connect`.
        let (tls_stream, _peer_cert) =
            super::tls::tls_connect(cert_manager_peer, remote_id, buf_reader.into_inner())
                .await
                .expect("Value expected to be present");

        // connect_to_device writes ITS OWN encrypted identity onto the
        // stream immediately after the handshake, before reading ours —
        // that must be drained first or it's what the later read below
        // sees instead of the ping.
        let mut tls_reader = tokio::io::BufReader::new(tls_stream);
        let mut our_identity_line = Vec::new();
        tls_reader
            .read_until(b'\n', &mut our_identity_line)
            .await
            .expect("Value expected to be present");
        let our_encrypted_identity = PacketSerializer::deserialize(&our_identity_line)
            .expect("Value expected to be present");
        assert!(our_encrypted_identity.is_identity());

        let resp = remote_identity
            .to_packet()
            .expect("Value expected to be present");
        let resp_bytes = PacketSerializer::serialize(&resp).expect("Value expected to be present");
        use tokio::io::AsyncWriteExt;
        tls_reader
            .get_mut()
            .write_all(&resp_bytes)
            .await
            .expect("Value expected to be present");
        tls_reader
            .get_mut()
            .flush()
            .await
            .expect("Value expected to be present");

        // Read (and discard) whatever the sends below actually put on the
        // wire — only kdeconnect.ping should ever arrive.
        let mut received_line = Vec::new();
        tls_reader
            .read_until(b'\n', &mut received_line)
            .await
            .expect("Value expected to be present");
        PacketSerializer::deserialize(&received_line).expect("Value expected to be present")
    });

    let (device_id, _remote_identity, _generation) = cm
        .connect_to_device(&our_identity, addr, None)
        .await
        .expect("Value expected to be present");
    assert_eq!(device_id, remote_id);

    // Refused: the real identity exchange above never advertised this.
    let unsupported = Packet::new(
        "kdeconnect.mousepad.request".to_string(),
        serde_json::json!({}),
    );
    cm.send_packet(&device_id, &unsupported)
        .await
        .expect_err("production wiring must gate on the exchanged identity's capabilities");

    // Allowed: it was advertised.
    cm.send_packet(&device_id, &Packet::ping())
        .await
        .expect("kdeconnect.ping was advertised by the real identity exchange");

    let received = remote_handle.await.expect("Value expected to be present");
    assert_eq!(received.packet_type, "kdeconnect.ping");
}

// -- T1 (OpenProject #172): the 32 MiB steady-state cap is not pinned.
//
// `read_steady_line` counts the DELIMITER against the cap: the check is
// `buf.len() + take > max_len`, and `take` includes the trailing `\n`.
// So a line of exactly `MAX_STEADY_PACKET_SIZE` bytes INCLUDING the newline
// is the largest legal one, and one byte more is skipped.

/// A buffered reader over `data`. It hands `read_steady_line` the slice
/// in chunks of its default buffer size, as a socket reader would.
fn steady_reader(data: &[u8]) -> BufReader<&[u8]> {
    BufReader::new(data)
}

/// A packet that keeps arriving may take longer than one that stalls.
#[tokio::test(start_paused = true)]
async fn test_a_slow_packet_is_read_and_a_stuck_one_is_not() {
    use tokio::io::AsyncWriteExt;
    for (parts, whole) in [(&["{", "}", "\n"][..], true), (&["{"][..], false)] {
        let (mut peer, ours) = tokio::io::duplex(64);
        let send = async {
            for part in parts {
                tokio::time::sleep(READ_WAIT - Duration::from_secs(1)).await;
                peer.write_all(part.as_bytes()).await.expect("works");
            }
        };
        let mut reader = BufReader::new(ours);
        let mut line = Vec::new();
        let read = read_steady_line(&mut reader, &mut line, 64);
        let ((), read) = tokio::join!(send, read);
        assert_eq!(matches!(read, Ok(SteadyLine::Line(3))), whole);
        assert_eq!(read.is_err(), !whole);
    }
}

#[tokio::test]
async fn test_steady_line_returns_one_mib_line_whole() {
    let mut data = vec![b'a'; 1024 * 1024];
    data.push(b'\n');
    let mut reader = steady_reader(&data);
    let mut buf = Vec::new();

    match read_steady_line(&mut reader, &mut buf, MAX_STEADY_PACKET_SIZE)
        .await
        .expect("Value expected to be present")
    {
        SteadyLine::Line(n) => assert_eq!(n, 1024 * 1024 + 1),
        SteadyLine::OversizeSkipped => panic!("a 1 MiB line must not be skipped"),
        SteadyLine::Eof => panic!("a 1 MiB line must not read as EOF"),
    }
    assert_eq!(buf.len(), 1024 * 1024 + 1);
    assert_eq!(buf[buf.len() - 1], b'\n');
    assert!(buf[..buf.len() - 1].iter().all(|&b| b == b'a'));
}

#[tokio::test]
async fn test_steady_line_at_cap_including_newline_is_returned_whole() {
    // The cap itself is 32 MiB (landevicelink.cpp:19, LanLink.java:46). The
    // other two tests in this group take the constant as the limit, so
    // without this the constant could be any value above 1 MiB and they
    // would all still pass.
    assert_eq!(
        MAX_STEADY_PACKET_SIZE,
        32 * 1024 * 1024,
        "the steady-state cap is 32 MiB"
    );

    // Exactly MAX_STEADY_PACKET_SIZE bytes WITH the delimiter is legal: the
    // cap rejects only what EXCEEDS it.
    let mut data = vec![b'a'; MAX_STEADY_PACKET_SIZE - 1];
    data.push(b'\n');
    let mut reader = steady_reader(&data);
    let mut buf = Vec::new();

    match read_steady_line(&mut reader, &mut buf, MAX_STEADY_PACKET_SIZE)
        .await
        .expect("Value expected to be present")
    {
        SteadyLine::Line(n) => assert_eq!(n, MAX_STEADY_PACKET_SIZE),
        SteadyLine::OversizeSkipped => panic!("a line at the cap must not be skipped"),
        SteadyLine::Eof => panic!("a line at the cap must not read as EOF"),
    }
    assert_eq!(buf.len(), MAX_STEADY_PACKET_SIZE);
    assert_eq!(buf[buf.len() - 1], b'\n');
}

#[tokio::test]
async fn test_steady_line_one_byte_over_cap_is_skipped_and_reader_resyncs() {
    // One byte over the cap (delimiter included): the line is consumed and
    // DISCARDED, and the NEXT line in the same reader still comes back whole
    // — the link must survive a peer's oversized packet.
    let mut data = vec![b'a'; MAX_STEADY_PACKET_SIZE];
    data.push(b'\n');
    data.extend_from_slice(b"next line\n");
    let mut reader = steady_reader(&data);
    let mut buf = Vec::new();

    match read_steady_line(&mut reader, &mut buf, MAX_STEADY_PACKET_SIZE)
        .await
        .expect("Value expected to be present")
    {
        SteadyLine::OversizeSkipped => {}
        SteadyLine::Line(n) => panic!("an over-cap line must be skipped, got a line of {n} bytes"),
        SteadyLine::Eof => panic!("an over-cap line must not read as EOF"),
    }
    assert!(
        buf.is_empty(),
        "a skipped line must leave nothing in the caller's buffer"
    );

    match read_steady_line(&mut reader, &mut buf, MAX_STEADY_PACKET_SIZE)
        .await
        .expect("Value expected to be present")
    {
        SteadyLine::Line(n) => assert_eq!(n, b"next line\n".len()),
        SteadyLine::OversizeSkipped => panic!("the reader must resync on the next line"),
        SteadyLine::Eof => panic!("the reader must resync on the next line"),
    }
    assert_eq!(buf, b"next line\n");
}

/// protocol-4: a peer address the daemon cannot read must not skip the
/// LAN-only check. The check used to run only when `peer_addr()` returned
/// `Ok`, so an unreadable address let the connection through unexamined.
/// The connection must be refused instead.
#[tokio::test]
async fn test_accept_incoming_refuses_an_unreadable_peer_address() {
    let (cm, _temp) = setup();

    // An unconnected TCP socket: `peer_addr()` fails with ENOTCONN.
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )
    .expect("Value expected to be present");
    socket
        .set_nonblocking(true)
        .expect("Value expected to be present");
    let std_stream: std::net::TcpStream = socket.into();
    let stream = tokio::net::TcpStream::from_std(std_stream).expect("Value expected to be present");
    assert!(
        stream.peer_addr().is_err(),
        "an unconnected socket must not have a readable peer address"
    );

    let err = cm
        .accept_incoming(stream)
        .await
        .expect_err("an unreadable peer address must refuse the connection");
    assert!(
        err.to_string().contains("Cannot read the peer address"),
        "unexpected error: {err}"
    );
}
