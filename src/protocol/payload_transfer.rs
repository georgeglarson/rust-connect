//! Payload transfer for file sharing
//!
//! Single Responsibility: Handle binary payload transfers over separate
//! TLS connections on dynamic ports (1739-1764), as specified by the
//! KDE Connect protocol.
//!
//! The sender opens a TCP listener on a random port in the transfer range,
//! advertises the port in `payloadTransferInfo`, and the receiver connects
//! to receive the binary payload.
//!
//! Payloads are TLS, not plaintext (Android `LanLink.java`: the accepted
//! socket is wrapped with `convertToSslSocket` in server mode against the
//! trusted-device context). The sender/listener is the TLS SERVER and the
//! receiver is the TLS client, with the same TOFU fingerprint pinning as
//! the main link. The receiver reads exactly `payloadSize` bytes — never
//! to EOF — so a malicious or buggy sender cannot fill the disk.

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info, warn};

use crate::protocol::connection::tls;
use crate::protocol::crypto::CertificateManager;
use crate::utils::errors::{Error, Result};

const TRANSFER_MIN_PORT: u16 = 1739;
const TRANSFER_MAX_PORT: u16 = 1764;
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// How long the sender waits for the receiver to connect to the
/// advertised transfer port before giving up. Aligned to kde's
/// `CompositeUploadJob` timer (`compositeuploadjob.cpp:35-37` —
/// `m_timeout.setInterval(30000)`; `:231-242` `timeoutTriggered()` closes
/// the listening port and fails the job) rather than android's 10s
/// (`LanLink.java#200`): kde is the desktop reference, and this is a
/// desktop-peer daemon like it. The prior 300s left a wedged sender
/// holding a transfer slot 10x longer than either reference (parity-
/// checklist.md § Payload transfers, gap 2).
const ACCEPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const IO_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Follows a transfer, and can end it.
#[derive(Clone, Default)]
pub struct Watch {
    /// Told how many bytes were moved, each time some were.
    pub moved: Option<std::sync::Arc<dyn Fn(u64) + Send + Sync>>,
    pub cancel: tokio_util::sync::CancellationToken,
}

fn cancelled() -> Error {
    Error::ConnectionError("The transfer was cancelled".to_string())
}

/// Copy until the end of `reader`. One that takes hours is fine as long as
/// it moves: only a side that does nothing for `idle_timeout` ends it.
async fn copy_with_idle_timeout<R, W>(
    reader: &mut R,
    writer: &mut W,
    operation: &str,
    idle_timeout: std::time::Duration,
    watch: &Watch,
) -> Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let copy = async {
        let mut buffer = vec![0_u8; 128 * 1024];
        let mut copied = 0_u64;
        loop {
            let read = tokio::time::timeout(idle_timeout, reader.read(&mut buffer))
                .await
                .map_err(|_| {
                    Error::ConnectionTimeout(format!("Timed out waiting for payload {operation}"))
                })?
                .map_err(|e| {
                    Error::io(
                        format!("Failed to read payload during {operation}: {e}"),
                        None,
                    )
                })?;
            if read == 0 {
                return Ok(copied);
            }
            tokio::time::timeout(idle_timeout, writer.write_all(&buffer[..read]))
                .await
                .map_err(|_| {
                    Error::ConnectionTimeout(format!(
                        "Timed out writing payload during {operation}"
                    ))
                })?
                .map_err(|e| {
                    Error::io(
                        format!("Failed to write payload during {operation}: {e}"),
                        None,
                    )
                })?;
            copied += read as u64;
            if let Some(moved) = &watch.moved {
                moved(read as u64);
            }
        }
    };
    tokio::select! {
        biased;
        () = watch.cancel.cancelled() => Err(cancelled()),
        copied = copy => copied,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PayloadTransferInfo {
    /// Sender's address. Optional on the wire: Android may send a
    /// `{port}`-only `payloadTransferInfo`, in which case the receiver falls
    /// back to the peer address of the existing link (the sender is
    /// necessarily the connected peer).
    #[serde(default)]
    pub ip: Option<String>,
    pub port: u16,
    #[serde(rename = "availableStreams", default)]
    pub available_streams: usize,
    #[serde(rename = "totalStreams", default)]
    pub total_streams: usize,
}

/// The address a receive dials: the link's peer IP, with its scope id, and
/// the port the transfer announced. A link-local IPv6 peer is reachable
/// only through the interface its scope id names.
fn dial_target(link_peer: SocketAddr, port: u16) -> SocketAddr {
    match link_peer {
        SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_none() => SocketAddr::V6(
            std::net::SocketAddrV6::new(*v6.ip(), port, 0, v6.scope_id()),
        ),
        other => SocketAddr::new(other.ip().to_canonical(), port),
    }
}

pub struct PayloadTransfer {
    cert_manager: std::sync::Arc<CertificateManager>,
    device_id: String,
    /// The peer address of the device's established link. A receive dials
    /// only its IP: the transfer address comes from the peer, and without
    /// the check a paired phone could point the daemon at any host on the
    /// LAN.
    link_peer: Option<SocketAddr>,
    watch: Watch,
}

impl PayloadTransfer {
    pub fn new(cert_manager: std::sync::Arc<CertificateManager>, device_id: String) -> Self {
        Self {
            cert_manager,
            device_id,
            link_peer: None,
            watch: Watch::default(),
        }
    }

    pub fn with_watch(mut self, watch: Watch) -> Self {
        self.watch = watch;
        self
    }

    /// Set the peer address of the device's established link; its IP is
    /// the only address a receive will dial. With none set, every receive
    /// is refused.
    pub fn with_link_peer(mut self, peer: Option<SocketAddr>) -> Self {
        self.link_peer = peer;
        self
    }

    /// Log a refused transfer address, naming the device, and build the
    /// error to return.
    fn refuse_address(&self, transfer_ip: &str, reason: String) -> Error {
        warn!(
            device_id = %self.device_id,
            transfer_ip = ?transfer_ip,
            link_ip = ?self.link_peer.map(|peer| peer.ip()),
            reason = ?reason,
            event = "payload_transfer_address_refused",
            "Refusing a payload transfer address"
        );
        Error::ConnectionError(reason)
    }

    async fn connect_receiver(
        &self,
        transfer_info: &PayloadTransferInfo,
    ) -> Result<tls::TlsStream> {
        tokio::select! {
            biased;
            () = self.watch.cancel.cancelled() => Err(cancelled()),
            stream = self.connect_to_sender(transfer_info) => stream,
        }
    }

    /// Have the sender know at once that its file is not wanted: it sees
    /// the connection end.
    pub async fn refuse(&self, transfer_info: &PayloadTransferInfo) -> Result<()> {
        self.dial(transfer_info).await.map(drop)
    }

    async fn dial(&self, transfer_info: &PayloadTransferInfo) -> Result<TcpStream> {
        let ip = transfer_info.ip.as_deref().ok_or_else(|| {
            Error::ConnectionError(
                "Payload transfer info has no address (no ip, no peer fallback)".to_string(),
            )
        })?;
        // Parse the ip and port SEPARATELY and build the SocketAddr: a bare
        // IPv6 literal ("::1") is valid `ip` text (the link peer-address
        // fallback produces exactly that) but "ip:port" string interpolation
        // is not — "[addr]:port" bracketing is what SocketAddr::new adds.
        let ip: std::net::IpAddr = match ip.parse::<std::net::IpAddr>() {
            // An IPv4-mapped IPv6 address is checked, and dialled, as the
            // IPv4 address it names.
            Ok(ip) => ip.to_canonical(),
            Err(e) => {
                return Err(self.refuse_address(ip, format!("Invalid transfer address: {e}")));
            }
        };
        // The peer names the address, so it is the peer's choice — not
        // ours. Apply the same LAN-only rule the inbound link applies
        // (Android tcpPacketReceived) before dialling it.
        if !crate::protocol::is_private_address(&ip) {
            return Err(self.refuse_address(
                &ip.to_string(),
                format!("Refusing payload transfer to a non-local IP: {ip}"),
            ));
        }
        // And only the phone itself: the address must be the one its
        // established link comes from.
        let Some(link_peer) = self.link_peer.filter(|link| link.ip().to_canonical() == ip) else {
            return Err(self.refuse_address(
                &ip.to_string(),
                format!(
                    "Refusing payload transfer to {ip}: not the address of {}'s link",
                    self.device_id
                ),
            ));
        };
        let addr = dial_target(link_peer, transfer_info.port);

        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
            .await
            .map_err(|_| {
                Error::ConnectionTimeout("Timed out connecting to payload transfer".to_string())
            })?
            .map_err(|e| {
                Error::ConnectionError(format!("Failed to connect to payload transfer: {}", e))
            })
    }

    async fn connect_to_sender(
        &self,
        transfer_info: &PayloadTransferInfo,
    ) -> Result<tls::TlsStream> {
        let tcp_stream = self.dial(transfer_info).await?;
        // TLS client role, same TOFU pin as the main link (the sender is a
        // paired device whose fingerprint is on file).
        let (tls_stream, _peer_cert) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tls::tls_connect(self.cert_manager.clone(), &self.device_id, tcp_stream),
        )
        .await
        .map_err(|_| {
            Error::ConnectionTimeout("Timed out establishing payload TLS".to_string())
        })??;
        Ok(tls_stream)
    }

    async fn receive_into(
        &self,
        tls_stream: tls::TlsStream,
        mut file: tokio::fs::File,
        payload_size: u64,
        dest_path: &std::path::Path,
    ) -> Result<u64> {
        // Read EXACTLY payload_size bytes. `io::copy` to EOF would let a
        // sender write unboundedly to disk.
        let mut limited = tls_stream.take(payload_size);
        let bytes_written = match copy_with_idle_timeout(
            &mut limited,
            &mut file,
            "receive",
            IO_IDLE_TIMEOUT,
            &self.watch,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(e);
            }
        };

        if bytes_written < payload_size {
            drop(file);
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(Error::ConnectionError(format!(
                "Payload truncated: expected {} bytes, got {} — partial file deleted",
                payload_size, bytes_written
            )));
        }

        if let Err(error) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(Error::io(
                format!("Failed to flush received payload: {error}"),
                Some(format!("{dest_path:?}")),
            ));
        }

        info!(
            bytes = bytes_written,
            path = ?dest_path,
            event = "payload_received",
            "Received payload file over TLS"
        );

        Ok(bytes_written)
    }

    /// Receive a payload at one exact path, refusing any existing entry.
    pub async fn receive_file(
        &self,
        transfer_info: &PayloadTransferInfo,
        payload_size: u64,
        dest_path: &std::path::Path,
    ) -> Result<u64> {
        let file = crate::utils::unique_file::create_destination(dest_path).await?;
        let tls_stream = match self.connect_receiver(transfer_info).await {
            Ok(stream) => stream,
            Err(error) => {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(error);
            }
        };
        self.receive_into(tls_stream, file, payload_size, dest_path).await
    }

    /// Receive a user-facing download without overwriting. Filename
    /// collisions are resolved atomically as `name (N).ext`; symlinks are
    /// existing entries and therefore skipped rather than followed.
    pub async fn receive_file_unique(
        &self,
        transfer_info: &PayloadTransferInfo,
        payload_size: u64,
        desired_path: &std::path::Path,
    ) -> Result<(u64, std::path::PathBuf)> {
        let (file, destination) =
            crate::utils::unique_file::create_unique_destination(desired_path).await?;
        let tls_stream = match self.connect_receiver(transfer_info).await {
            Ok(stream) => stream,
            Err(error) => {
                drop(file);
                let _ = tokio::fs::remove_file(&destination).await;
                return Err(error);
            }
        };
        let bytes = self.receive_into(tls_stream, file, payload_size, &destination).await?;
        Ok((bytes, destination))
    }

    /// Receive an endless-stream payload (`payloadSize: -1`,
    /// `core/networkpacket.h:85`) with no declared byte count: read until
    /// the sender's clean TLS EOF instead of an exact `.take(N)`. Bounded
    /// by `max_bytes` regardless — a stream that never ends can't fill the
    /// disk. This is an intentional DIVERGENCE from upstream:
    /// `filetransferjob.cpp:108-122` has no incomplete-file check for a
    /// stream and keeps reading (and keeps) whatever arrives, unbounded;
    /// this project's standing DoS posture (`max_file_size_bytes` already
    /// caps every other transfer) applies here too — see
    /// parity-checklist.md gap 7's documented divergence. A peer that
    /// keeps sending past `max_bytes` gets an error and the partial file
    /// deleted, same failure shape as a truncated known-size transfer.
    async fn receive_into_streaming(
        &self,
        tls_stream: tls::TlsStream,
        mut file: tokio::fs::File,
        max_bytes: u64,
        dest_path: &std::path::Path,
    ) -> Result<u64> {
        // Read one byte past the cap: a peer that stops EXACTLY at
        // max_bytes (clean EOF) must be told apart from one still sending
        // — capping the reader at max_bytes itself would silently accept
        // the (max_bytes+1)-th byte as "not there yet".
        let probe_limit = max_bytes.saturating_add(1);
        let mut limited = tls_stream.take(probe_limit);
        let bytes_written = match copy_with_idle_timeout(
            &mut limited,
            &mut file,
            "receive",
            IO_IDLE_TIMEOUT,
            &self.watch,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(e);
            }
        };

        if bytes_written > max_bytes {
            drop(file);
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(Error::ConnectionError(format!(
                "Endless-stream payload exceeded the {} byte cap — partial file deleted",
                max_bytes
            )));
        }

        if let Err(error) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(Error::io(
                format!("Failed to flush received payload: {error}"),
                Some(format!("{dest_path:?}")),
            ));
        }

        info!(
            bytes = bytes_written,
            path = ?dest_path,
            event = "payload_received_stream",
            "Received endless-stream payload over TLS (clean EOF)"
        );

        Ok(bytes_written)
    }

    /// Streaming counterpart to `receive_file`: no declared size, refuses
    /// any existing destination entry.
    pub async fn receive_file_streaming(
        &self,
        transfer_info: &PayloadTransferInfo,
        max_bytes: u64,
        dest_path: &std::path::Path,
    ) -> Result<u64> {
        let file = crate::utils::unique_file::create_destination(dest_path).await?;
        let tls_stream = match self.connect_receiver(transfer_info).await {
            Ok(stream) => stream,
            Err(error) => {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(error);
            }
        };
        self.receive_into_streaming(tls_stream, file, max_bytes, dest_path).await
    }

    /// Streaming counterpart to `receive_file_unique`: no declared size,
    /// collision-resolved destination path.
    pub async fn receive_file_unique_streaming(
        &self,
        transfer_info: &PayloadTransferInfo,
        max_bytes: u64,
        desired_path: &std::path::Path,
    ) -> Result<(u64, std::path::PathBuf)> {
        let (file, destination) =
            crate::utils::unique_file::create_unique_destination(desired_path).await?;
        let tls_stream = match self.connect_receiver(transfer_info).await {
            Ok(stream) => stream,
            Err(error) => {
                drop(file);
                let _ = tokio::fs::remove_file(&destination).await;
                return Err(error);
            }
        };
        let bytes = self.receive_into_streaming(tls_stream, file, max_bytes, &destination).await?;
        Ok((bytes, destination))
    }

    /// `local_ip` is our address on the link to the receiving device
    /// (`ConnectionManager::get_local_addr`), which is what the receiver
    /// dials back to. A route probe was used before (2026-09-02 audit, D3)
    /// and picked the default-route address — wrong under a VPN exit node.
    pub async fn send_file(
        &self,
        file_path: &std::path::Path,
        local_ip: std::net::IpAddr,
    ) -> Result<(PayloadTransferInfo, tokio::task::JoinHandle<Result<()>>)> {
        let file_size = tokio::fs::metadata(file_path)
            .await
            .map_err(|e| Error::io(format!("Cannot read file metadata: {}", e), None))?
            .len();
        let file = tokio::fs::File::open(file_path)
            .await
            .map_err(|e| Error::io(format!("Cannot open file for transfer: {}", e), None))?;
        self.send_from(file, file_size, local_ip).await
    }

    /// Send the first `size` bytes of `reader`, as they come. Fewer are an
    /// error, here and for the receiver.
    pub async fn send_from(
        &self,
        reader: impl AsyncRead + Send + Unpin + 'static,
        size: u64,
        local_ip: std::net::IpAddr,
    ) -> Result<(PayloadTransferInfo, tokio::task::JoinHandle<Result<()>>)> {
        let listener = self.find_free_port().await?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| Error::ConnectionError(format!("Cannot get listener address: {}", e)))?;

        let transfer_info = PayloadTransferInfo {
            ip: Some(local_ip.to_string()),
            port: local_addr.port(),
            available_streams: 1,
            total_streams: 1,
        };

        let cert_manager = self.cert_manager.clone();
        let device_id = self.device_id.clone();
        let watch = self.watch.clone();
        let cancel = watch.cancel.clone();
        let mut reader = reader.take(size);
        let send = async move {
            match tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await {
                Ok(Ok((tcp_stream, _addr))) => {
                    debug!(
                        event = "payload_receiver_connected",
                        "Payload receiver connected"
                    );
                    // TLS server role (LanLink.java convertToSslSocket server
                    // mode): the receiver is a paired device and must present
                    // its cert.
                    let (mut stream, _peer_cert) = tokio::time::timeout(
                        CONNECT_TIMEOUT,
                        tls::tls_accept(cert_manager, Some(&device_id), tcp_stream),
                    )
                    .await
                    .map_err(|_| {
                        Error::ConnectionTimeout("Timed out establishing payload TLS".to_string())
                    })??;
                    let bytes_sent = copy_with_idle_timeout(
                        &mut reader,
                        &mut stream,
                        "send",
                        IO_IDLE_TIMEOUT,
                        &watch,
                    )
                    .await?;
                    if bytes_sent < size {
                        return Err(Error::ConnectionError(format!(
                            "Only {bytes_sent} of {size} bytes were there to send"
                        )));
                    }
                    tokio::time::timeout(CONNECT_TIMEOUT, stream.flush())
                        .await
                        .map_err(|_| {
                            Error::ConnectionTimeout("Timed out flushing payload".to_string())
                        })?
                        .map_err(|e| Error::io(format!("Failed to flush payload: {}", e), None))?;
                    // Send the TLS close_notify alert instead of just letting
                    // the socket drop. Without it a receiver sees "peer
                    // closed connection without sending TLS close_notify"
                    // (rustls's truncation-attack guard) instead of a clean
                    // EOF. A Known-size receive never noticed — its `.take(N)`
                    // is satisfied before the connection close matters — but
                    // the payloadSize=-1 endless-stream receive (gap 7) has
                    // no declared length and depends entirely on a genuine
                    // clean EOF to know the sender is done. Best-effort: the
                    // payload itself already transferred, so a shutdown
                    // hiccup here is logged, not fatal.
                    match tokio::time::timeout(CONNECT_TIMEOUT, stream.shutdown()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => debug!(
                            error = %e,
                            event = "payload_send_shutdown_failed",
                            "Failed to cleanly shut down payload TLS stream (payload already sent)"
                        ),
                        Err(_) => debug!(
                            event = "payload_send_shutdown_timeout",
                            "Timed out shutting down payload TLS stream (payload already sent)"
                        ),
                    }
                    info!(
                        bytes = bytes_sent,
                        event = "payload_sent",
                        "Sent payload file over TLS"
                    );
                    Ok(())
                }
                Ok(Err(e)) => Err(Error::ConnectionError(format!(
                    "Failed to accept payload connection: {}",
                    e
                ))),
                Err(_) => Err(Error::ConnectionTimeout(
                    "Timed out waiting for payload receiver".to_string(),
                )),
            }
        };
        let handle = tokio::spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(cancelled()),
                sent = send => sent,
            }
        });

        Ok((transfer_info, handle))
    }

    async fn find_free_port(&self) -> Result<TcpListener> {
        for port in TRANSFER_MIN_PORT..=TRANSFER_MAX_PORT {
            match TcpListener::bind(format!("0.0.0.0:{}", port)).await {
                Ok(listener) => {
                    debug!(
                        port = port,
                        event = "transfer_port_bound",
                        "Bound transfer port"
                    );
                    return Ok(listener);
                }
                Err(_) => continue,
            }
        }
        Err(Error::ConnectionError(
            "No free ports in transfer range 1739-1764".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn setup() -> (PayloadTransfer, TempDir) {
        let temp_dir = TempDir::new().expect("Value expected to be present");
        let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
        cert_manager.init().expect("Value expected to be present");
        cert_manager
            .ensure_certificate("test-deviceaaaaaaaaaaaaaaaaaaaaa", "Test")
            .expect("Value expected to be present");
        let transfer =
            PayloadTransfer::new(cert_manager, "test-deviceaaaaaaaaaaaaaaaaaaaaa".to_string());
        (transfer, temp_dir)
    }

    /// D3 (2026-09-02 audit): the advertised transfer address is the
    /// caller-supplied link address, never a route probe.
    #[tokio::test]
    async fn test_send_file_advertises_the_given_local_ip() {
        let (transfer, temp) = setup();
        let path = temp.path().join("payload.bin");
        std::fs::write(&path, b"hello").expect("write");
        let (info, handle) = transfer
            .send_file(&path, "127.0.0.1".parse().expect("ip"))
            .await
            .expect("send_file");
        assert_eq!(info.ip.as_deref(), Some("127.0.0.1"));
        handle.abort();
    }

    #[test]
    fn test_payload_transfer_info_serialization() {
        let info = PayloadTransferInfo {
            ip: Some("192.168.1.1".to_string()),
            port: 1740,
            available_streams: 1,
            total_streams: 1,
        };
        let json = serde_json::to_string(&info).expect("Serialization of known types cannot fail");
        assert!(json.contains("192.168.1.1"));
        assert!(json.contains("1740"));
        assert!(json.contains("availableStreams"));
        assert!(json.contains("totalStreams"));
    }

    #[test]
    fn test_payload_transfer_info_deserialization() {
        let json = r#"{"ip":"10.0.0.1","port":1750,"availableStreams":1,"totalStreams":1}"#;
        let info: PayloadTransferInfo =
            serde_json::from_str(json).expect("Value expected to be present");
        assert_eq!(info.ip.as_deref(), Some("10.0.0.1"));
        assert_eq!(info.port, 1750);
        assert_eq!(info.available_streams, 1);
        assert_eq!(info.total_streams, 1);
    }

    /// F-2: Android may send a `{port}`-only payloadTransferInfo; it must
    /// parse (ip resolved later from the link's peer address). `port` stays
    /// required.
    #[test]
    fn test_payload_transfer_info_port_only_deserialization() {
        let json = r#"{"port":1740}"#;
        let info: PayloadTransferInfo =
            serde_json::from_str(json).expect("port-only payloadTransferInfo must parse");
        assert_eq!(info.ip, None);
        assert_eq!(info.port, 1740);
        assert_eq!(info.available_streams, 0);
        assert_eq!(info.total_streams, 0);

        let no_port = r#"{"ip":"10.0.0.1"}"#;
        assert!(
            serde_json::from_str::<PayloadTransferInfo>(no_port).is_err(),
            "port remains required"
        );
    }

    #[tokio::test]
    async fn test_find_free_port_succeeds() {
        let (transfer, _temp) = setup();
        let listener = transfer.find_free_port().await;
        assert!(listener.is_ok());
        let port = listener
            .expect("Value expected to be present")
            .local_addr()
            .expect("Value expected to be present")
            .port();
        assert!((TRANSFER_MIN_PORT..=TRANSFER_MAX_PORT).contains(&port));
    }

    #[tokio::test]
    async fn test_send_file_returns_transfer_info() {
        let (transfer, temp) = setup();
        let file_path = temp.path().join("test.txt");
        tokio::fs::write(&file_path, b"hello world")
            .await
            .expect("Value expected to be present");

        let result = transfer
            .send_file(&file_path, "127.0.0.1".parse().expect("ip"))
            .await;
        assert!(result.is_ok());
        let (info, handle) = result.expect("Value expected to be present");
        assert_eq!(info.available_streams, 1);
        assert_eq!(info.total_streams, 1);
        assert!(info.port >= TRANSFER_MIN_PORT && info.port <= TRANSFER_MAX_PORT);

        handle.abort();
    }

    /// Gap 2 (parity-checklist.md § Payload transfers): pins the value
    /// itself. kde's CompositeUploadJob timer is 30000ms
    /// (compositeuploadjob.cpp:36); rust-connect matches kde, the desktop
    /// reference, rather than android's 10s.
    #[test]
    fn test_accept_timeout_matches_kde_desktop_reference() {
        assert_eq!(ACCEPT_TIMEOUT, std::time::Duration::from_secs(30));
    }

    /// Gap 2 behavioral: a sender with nobody connecting must time out at
    /// (approximately) the configured bound, not hang forever and not sit
    /// at the old 300s bound. Time-paused so the test doesn't burn 30 real
    /// seconds; tokio's paused-clock auto-advance fast-forwards through
    /// the real TcpListener::accept() (which never resolves — nothing
    /// connects) once nothing else in the runtime can make progress,
    /// exactly the scenario `tokio::time::timeout` around a stalled I/O
    /// future is meant to be tested under.
    #[tokio::test(start_paused = true)]
    async fn test_accept_times_out_at_the_new_bound_not_the_old_one() {
        let (transfer, temp) = setup();
        let file_path = temp.path().join("test.txt");
        tokio::fs::write(&file_path, b"hello")
            .await
            .expect("write test file");

        let (_info, handle) = transfer
            .send_file(&file_path, "127.0.0.1".parse().expect("ip"))
            .await
            .expect("send_file must set up the listener");
        // Nobody connects to the advertised port — the spawned task's
        // accept() call must eventually time out on its own.
        let started = tokio::time::Instant::now();
        let result = handle.await.expect("send task must not panic");
        let elapsed = started.elapsed();

        assert!(
            result.is_err(),
            "an accept with nobody connecting must time out, not hang forever"
        );
        // A generous margin over the 30s bound, but nowhere near the old
        // 300s one — this is what actually distinguishes "fixed" from
        // "still 300s" under a paused clock, where a wrong-but-internally-
        // consistent bound would otherwise pass trivially.
        assert!(
            elapsed <= std::time::Duration::from_secs(35),
            "accept must time out within ~30s (kde compositeuploadjob.cpp:36), \
             not the old 300s bound; elapsed {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn test_send_file_nonexistent_fails() {
        let (transfer, _temp) = setup();
        let result = transfer
            .send_file(
                std::path::Path::new("/nonexistent/file.txt"),
                "127.0.0.1".parse().expect("ip"),
            )
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_receive_file_invalid_address_fails() {
        let (transfer, _temp) = setup();
        let info = PayloadTransferInfo {
            ip: Some("not-an-ip".to_string()),
            port: 1740,
            available_streams: 1,
            total_streams: 1,
        };
        let dest = std::path::Path::new("/tmp/test_recv.txt");
        let result = transfer.receive_file(&info, 1024, dest).await;
        assert!(result.is_err());
    }

    /// protocol-c2: the payload leg dials the address the PEER names, so
    /// it needs the same LAN-only rule the inbound link applies. Without
    /// it a paired phone could point the transfer at any host on the
    /// internet and have the daemon connect to it.
    #[tokio::test]
    async fn test_receive_file_refuses_a_non_local_transfer_address() {
        let (transfer, temp) = setup();
        let info = PayloadTransferInfo {
            // TEST-NET-1 (RFC 5737): routable-looking, but not local.
            ip: Some("192.0.2.1".to_string()),
            port: 1740,
            available_streams: 1,
            total_streams: 1,
        };
        let dest = temp.path().join("payload.bin");
        let err = transfer
            .receive_file(&info, 1024, &dest)
            .await
            .expect_err("a non-local transfer address must be refused");
        assert!(
            err.to_string().contains("non-local"),
            "unexpected error: {err}"
        );
        assert!(
            !dest.exists(),
            "a refused transfer must not leave a file behind"
        );
    }

    /// A bare IPv6 literal in payloadTransferInfo — exactly what the link
    /// peer-address fallback stores (`addr.ip().to_string()`) — must parse.
    /// "ip:port" string interpolation is not valid SocketAddr text for IPv6;
    /// SocketAddr::new adds the brackets.
    #[tokio::test]
    async fn test_receive_file_bare_ipv6_literal_parses() {
        let (transfer, _temp) = setup();
        // Hermetic port: bind then close, so nothing is listening there no
        // matter what other tests are doing.
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("Value expected to be present");
        let port = listener
            .local_addr()
            .expect("Value expected to be present")
            .port();
        drop(listener);
        let info = PayloadTransferInfo {
            ip: Some("::1".to_string()),
            port,
            available_streams: 1,
            total_streams: 1,
        };
        let dest = std::path::Path::new("/tmp/test_recv_v6.bin");
        let err = transfer
            .receive_file(&info, 1024, dest)
            .await
            .expect_err("nothing useful listens on the port, but the address must parse");
        assert!(
            !err.to_string().contains("Invalid transfer address"),
            "bare IPv6 literal must build a SocketAddr, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_receive_file_unwritable_destination_fails() {
        let (transfer, _temp) = setup();
        let info = PayloadTransferInfo {
            ip: Some("127.0.0.1".to_string()),
            port: 1740,
            available_streams: 1,
            total_streams: 1,
        };
        let dest = std::path::Path::new("/proc/1/nonexistent_file.txt");
        let result = transfer.receive_file(&info, 1024, dest).await;
        assert!(
            result.is_err(),
            "Should fail when destination path is not writable"
        );
    }

    #[tokio::test]
    async fn test_send_file_directory_as_path_sets_up_listener() {
        let (transfer, _temp) = setup();
        let result = transfer
            .send_file(
                std::path::Path::new("/tmp"),
                "127.0.0.1".parse().expect("ip"),
            )
            .await;
        assert!(
            result.is_ok(),
            "send_file should succeed in setting up listener even for directory"
        );
        let (info, handle) = result.expect("Value expected to be present");
        assert!(info.port >= TRANSFER_MIN_PORT && info.port <= TRANSFER_MAX_PORT);
        handle.abort();
    }

    #[tokio::test]
    async fn test_copy_timeout_resets_when_progress_is_made() {
        let (mut sender, mut reader) = tokio::io::duplex(64);
        let producer = tokio::spawn(async move {
            for chunk in [b"one".as_slice(), b"two".as_slice(), b"three".as_slice()] {
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                sender.write_all(chunk).await.unwrap();
            }
        });
        let mut output = Vec::new();

        let copied = copy_with_idle_timeout(
            &mut reader,
            &mut output,
            "test",
            std::time::Duration::from_millis(60),
            &Watch::default(),
        )
        .await
        .expect("continuous progress must outlive the single idle window");
        producer.await.unwrap();

        assert_eq!(copied, 11);
        assert_eq!(output, b"onetwothree");
    }

    #[tokio::test]
    async fn a_transfer_is_followed_and_can_be_cancelled() {
        let moved = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let seen = moved.clone();
        let watch = Watch {
            moved: Some(std::sync::Arc::new(move |bytes| {
                seen.fetch_add(bytes, std::sync::atomic::Ordering::SeqCst);
            })),
            ..Watch::default()
        };
        let (mut source, mut reader) = tokio::io::duplex(64);
        let cancel = watch.cancel.clone();
        let copy = tokio::spawn(async move {
            let idle = std::time::Duration::from_secs(60);
            copy_with_idle_timeout(&mut reader, &mut tokio::io::sink(), "t", idle, &watch).await
        });
        source.write_all(&[0; 1000]).await.expect("write");
        while moved.load(std::sync::atomic::Ordering::SeqCst) < 1000 {
            tokio::task::yield_now().await;
        }
        assert!(!copy.is_finished());
        cancel.cancel();
        assert!(copy.await.expect("join").is_err());
    }

}

#[cfg(test)]
mod tls_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    //! P5 conformance: payloads travel over mutually-authenticated TLS with
    //! TOFU pinning, and the receiver reads exactly payloadSize bytes.

    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::TempDir;

    const SENDER_ID: &str = "sender-device-aaaaaaaaaaaaaaaaaaaaa";
    const RECEIVER_ID: &str = "receiver-device-aaaaaaaaaaaaaaaaaaa";

    /// Two cert managers that trust each other like paired devices do.
    fn paired_pair() -> (
        Arc<CertificateManager>,
        Arc<CertificateManager>,
        TempDir,
        TempDir,
    ) {
        let t_a = TempDir::new().expect("tempdir");
        let t_b = TempDir::new().expect("tempdir");
        let cm_a = Arc::new(CertificateManager::new(t_a.path().to_path_buf()));
        let cm_b = Arc::new(CertificateManager::new(t_b.path().to_path_buf()));
        cm_a.init().expect("init");
        cm_b.init().expect("init");
        cm_a.ensure_own_certificate(SENDER_ID, "Sender")
            .expect("own");
        cm_b.ensure_own_certificate(RECEIVER_ID, "Receiver")
            .expect("own");

        // Cross-store peer certs (TOFU, as after pairing).
        let (a_pem, _) = cm_a.load_own_certificate().expect("load");
        let (b_pem, _) = cm_b.load_own_certificate().expect("load");
        let a_der = openssl::x509::X509::from_pem(&a_pem)
            .expect("pem")
            .to_der()
            .expect("der");
        let b_der = openssl::x509::X509::from_pem(&b_pem)
            .expect("pem")
            .to_der()
            .expect("der");
        cm_a.store_peer_certificate(RECEIVER_ID, &b_der)
            .expect("store");
        cm_b.store_peer_certificate(SENDER_ID, &a_der)
            .expect("store");

        (cm_a, cm_b, t_a, t_b)
    }

    async fn roundtrip(content: &[u8], declared_size: u64) -> (Result<u64>, Vec<u8>, PathBuf) {
        let (cm_a, cm_b, t_a, t_b) = paired_pair();

        let src = t_a.path().join("src.bin");
        tokio::fs::write(&src, content).await.expect("write src");

        let sender = PayloadTransfer::new(cm_a, RECEIVER_ID.to_string());
        let (mut info, send_handle) = sender
            .send_file(&src, "127.0.0.1".parse().expect("ip"))
            .await
            .expect("send_file");
        info.ip = Some("127.0.0.1".to_string()); // loopback for the test

        let dest = t_b.path().join("dest.bin");
        let receiver = PayloadTransfer::new(cm_b, SENDER_ID.to_string())
            .with_link_peer(Some("127.0.0.1:1716".parse().expect("addr")));
        let result = receiver.receive_file(&info, declared_size, &dest).await;

        let send_result = tokio::time::timeout(std::time::Duration::from_secs(5), send_handle)
            .await
            .expect("send task join");
        // A truncated read closes early; the sender's copy may then fail —
        // that's fine and not what we're asserting here.
        let _ = send_result;

        let got = tokio::fs::read(&dest).await.unwrap_or_default();
        (result, got, dest)
    }

    /// Dial a receive at `transfer_ip` while the device's link is at
    /// `link_ip`. A spawned acceptor on the transfer address records a dial
    /// and drops the connection (so the TLS handshake ends at once); it is
    /// aborted once `receive_file` returns, and the flag says whether the
    /// dial happened.
    async fn dial_with_link(
        transfer_ip: &str,
        link_ip: Option<&str>,
    ) -> (Result<u64>, bool, Vec<String>) {
        let (_cm_a, cm_b, _t_a, t_b) = paired_pair();
        let listener =
            std::net::TcpListener::bind((transfer_ip, 0)).expect("bind the transfer address");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        // Accept and drop at once: a dial then fails its TLS handshake on
        // EOF straight away instead of waiting out the handshake timeout.
        let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
        let dialled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let acceptor = {
            let dialled = dialled.clone();
            tokio::spawn(async move {
                if let Ok((stream, _)) = listener.accept().await {
                    dialled.store(true, std::sync::atomic::Ordering::SeqCst);
                    drop(stream);
                }
            })
        };
        let info = PayloadTransferInfo {
            ip: Some(transfer_ip.to_string()),
            port,
            available_streams: 0,
            total_streams: 0,
        };
        let receiver = PayloadTransfer::new(cm_b, SENDER_ID.to_string())
            .with_link_peer(link_ip.map(|ip| SocketAddr::new(ip.parse().expect("ip"), 1716)));
        let dest = t_b.path().join("dest.bin");
        let mut result = None;
        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            result = Some(receiver.receive_file(&info, 16, &dest).await);
        })
        .await;
        acceptor.abort();
        let dialled = dialled.load(std::sync::atomic::Ordering::SeqCst);
        (result.expect("receive ran"), dialled, lines)
    }

    #[tokio::test]
    async fn test_receive_refuses_an_address_other_than_the_link_peer() {
        // 127.0.0.2 is on the LAN (loopback), so only the link check stops it.
        let (result, dialled, lines) = dial_with_link("127.0.0.2", Some("127.0.0.1")).await;
        assert!(
            result.is_err(),
            "a foreign transfer address must be refused"
        );
        assert!(!dialled, "the foreign address must never be dialled");
        assert!(
            crate::utils::log_capture::has_event(&lines, "payload_transfer_address_refused"),
            "the refusal is logged: {lines:?}"
        );
        assert!(
            lines.join("\n").contains(SENDER_ID),
            "the warning names the device: {lines:?}"
        );
    }

    #[tokio::test]
    async fn test_receive_refuses_when_the_device_has_no_link() {
        let (result, dialled, _lines) = dial_with_link("127.0.0.1", None).await;
        assert!(result.is_err(), "no link address means no dial");
        assert!(!dialled, "nothing is dialled without a link address");
    }

    #[tokio::test]
    async fn test_receive_dials_the_link_peer_written_as_ipv4_mapped_ipv6() {
        // A dual-stack link reports its peer as ::ffff:a.b.c.d; the phone
        // names the same host as a.b.c.d.
        let (_result, dialled, lines) = dial_with_link("127.0.0.1", Some("::ffff:127.0.0.1")).await;
        assert!(dialled, "the link peer's own address is dialled: {lines:?}");
    }

    #[tokio::test]
    async fn test_receive_dials_an_ipv4_mapped_transfer_address_of_the_link_peer() {
        // The port-only fallback writes a dual-stack link's address as
        // ::ffff:a.b.c.d; the LAN check must see the IPv4 address in it.
        let (_result, dialled, lines) = dial_with_link("::ffff:127.0.0.1", Some("127.0.0.1")).await;
        assert!(dialled, "the mapped link address is dialled: {lines:?}");
    }

    #[tokio::test]
    async fn test_non_lan_transfer_address_refusal_names_the_device() {
        let (_cm_a, cm_b, _t_a, t_b) = paired_pair();
        let info = PayloadTransferInfo {
            ip: Some("8.8.8.8".to_string()),
            port: 1739,
            available_streams: 0,
            total_streams: 0,
        };
        let receiver = PayloadTransfer::new(cm_b, SENDER_ID.to_string())
            .with_link_peer(Some("127.0.0.1:1716".parse().expect("addr")));
        let dest = t_b.path().join("dest.bin");
        let mut result = None;
        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            result = Some(receiver.receive_file(&info, 16, &dest).await);
        })
        .await;
        assert!(result.expect("ran").is_err());
        assert!(
            crate::utils::log_capture::has_event(&lines, "payload_transfer_address_refused")
                && lines.join("\n").contains(SENDER_ID),
            "a non-LAN refusal is logged with the device: {lines:?}"
        );
    }

    #[tokio::test]
    async fn test_tls_payload_roundtrip_exact_bytes() {
        let content: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let (result, got, _dest) = roundtrip(&content, content.len() as u64).await;
        assert_eq!(result.expect("receive"), content.len() as u64);
        assert_eq!(got, content, "TLS payload must arrive byte-identical");
    }

    #[tokio::test]
    async fn test_receive_reads_exactly_payload_size_not_eof() {
        // Sender transmits MORE than the declared payloadSize; the receiver
        // must stop at the declared size (disk-fill DoS fix).
        let content = vec![0xABu8; 4096];
        let (result, got, _dest) = roundtrip(&content, 1024).await;
        assert_eq!(result.expect("receive"), 1024);
        assert_eq!(got.len(), 1024, "must read exactly payloadSize bytes");
        assert!(got.iter().all(|&b| b == 0xAB));
    }

    #[tokio::test]
    async fn test_truncated_payload_errors_and_deletes_partial() {
        // Sender transmits FEWER bytes than declared; the receive must fail
        // and the partial file must be removed.
        let content = vec![0xCDu8; 512];
        let (result, _got, dest) = roundtrip(&content, 2048).await;
        assert!(result.is_err(), "truncated payload must error");
        assert!(
            !dest.exists(),
            "partial file must be deleted after truncation"
        );
    }

    /// Gap 7 (parity-checklist.md § Payload transfers, vk #998 Task 2.3):
    /// the streaming receive path — no declared size, read to clean EOF,
    /// bounded by `max_bytes`.
    async fn roundtrip_streaming(
        content: &[u8],
        max_bytes: u64,
    ) -> (Result<u64>, Vec<u8>, PathBuf) {
        let (cm_a, cm_b, t_a, t_b) = paired_pair();

        let src = t_a.path().join("src.bin");
        tokio::fs::write(&src, content).await.expect("write src");

        let sender = PayloadTransfer::new(cm_a, RECEIVER_ID.to_string());
        let (mut info, send_handle) = sender
            .send_file(&src, "127.0.0.1".parse().expect("ip"))
            .await
            .expect("send_file");
        info.ip = Some("127.0.0.1".to_string());

        let dest = t_b.path().join("dest.bin");
        let receiver = PayloadTransfer::new(cm_b, SENDER_ID.to_string())
            .with_link_peer(Some("127.0.0.1:1716".parse().expect("addr")));
        let result = receiver
            .receive_file_streaming(&info, max_bytes, &dest)
            .await;

        let send_result = tokio::time::timeout(std::time::Duration::from_secs(5), send_handle)
            .await
            .expect("send task join");
        let _ = send_result;

        let got = tokio::fs::read(&dest).await.unwrap_or_default();
        (result, got, dest)
    }

    #[tokio::test]
    async fn test_streaming_receive_clean_eof_lands_complete_byte_identical() {
        let content: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let (result, got, _dest) = roundtrip_streaming(&content, /* max_bytes */ 1024 * 1024).await;
        assert_eq!(
            result.expect("streaming receive must succeed on clean EOF"),
            content.len() as u64
        );
        assert_eq!(
            got, content,
            "endless-stream payload must arrive byte-identical on clean EOF"
        );
    }

    #[tokio::test]
    async fn test_streaming_receive_exactly_at_cap_succeeds() {
        // The peer stops EXACTLY at max_bytes with a clean EOF — this must
        // NOT be treated as "exceeded the cap" (off-by-one guard).
        let content = vec![0x11u8; 4096];
        let (result, got, _dest) = roundtrip_streaming(&content, 4096).await;
        assert_eq!(result.expect("exactly-at-cap must succeed"), 4096);
        assert_eq!(got.len(), 4096);
    }

    #[tokio::test]
    async fn test_streaming_receive_exceeding_cap_errors_and_deletes_partial() {
        // A stream that keeps sending past max_bytes must be cut off,
        // erred, and its partial file deleted — our standing DoS posture
        // beats upstream's keep-the-extra behavior (filetransferjob.cpp
        // has no cap for the -1 case at all).
        let content = vec![0x22u8; 4096];
        let (result, _got, dest) = roundtrip_streaming(&content, 1024).await;
        assert!(
            result.is_err(),
            "a stream exceeding the cap must error, not silently truncate"
        );
        assert!(
            !dest.exists(),
            "partial file must be deleted when the stream exceeds the cap"
        );
    }

    /// A link-local link peer keeps its scope id in the dial: without it
    /// the kernel cannot tell which interface fe80:: is on.
    #[test]
    fn test_a_link_local_peer_is_dialled_with_its_scope_id() {
        let link: SocketAddr = "[fe80::1%3]:1716".parse().expect("addr");
        match dial_target(link, 4000) {
            SocketAddr::V6(v6) => {
                assert_eq!(
                    v6.ip(),
                    &"fe80::1".parse::<std::net::Ipv6Addr>().expect("ip")
                );
                assert_eq!(v6.port(), 4000);
                assert_eq!(v6.scope_id(), 3);
            }
            other => panic!("dialled {other}"),
        }
    }

    /// An IPv4 link, or one written as IPv4-mapped IPv6, is dialled as
    /// IPv4.
    #[test]
    fn test_an_ipv4_link_peer_is_dialled_as_ipv4() {
        for link in ["192.168.1.5:1716", "[::ffff:192.168.1.5]:1716"] {
            let link: SocketAddr = link.parse().expect("addr");
            assert_eq!(
                dial_target(link, 4000),
                "192.168.1.5:4000".parse::<SocketAddr>().expect("addr")
            );
        }
    }
}
