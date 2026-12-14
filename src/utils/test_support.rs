//! Test-only helpers
//!
//! Single Responsibility: the fixtures tests share — the filesystem
//! tricks that make a file undeletable (and notice when the process is
//! not subject to permission bits), and a live loopback link to a peer.

use std::path::Path;

/// Set a directory's mode. Used to make the files inside it
/// undeletable, and to put the directory back afterwards.
pub(crate) fn set_dir_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .expect("directory metadata")
        .permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(path, perms).expect("set directory mode");
}

/// Write a program a test is going to run. Another process does the
/// writing: a test on another thread can start a program at any moment,
/// its child holds a copy of every file this process has open until it
/// execs, and Linux refuses to run a file that is open for writing
/// ("Text file busy").
pub(crate) fn write_program(path: &Path, text: &str) {
    use std::io::Write;
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("start the writer");
    let mut stdin = writer.stdin.take().expect("its input");
    stdin.write_all(text.as_bytes()).expect("write the program");
    drop(stdin);
    assert!(writer.wait().expect("the writer").success());
}

/// True when this process can still write into a directory whose mode
/// forbids it — root ignores the mode, so a test that relies on the
/// mode being enforced has to stand down.
pub(crate) fn bypasses_readonly_dir() -> bool {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().to_path_buf();
    set_dir_mode(&path, 0o500);
    let writable = std::fs::write(path.join("probe"), b"probe").is_ok();
    set_dir_mode(&path, 0o700);
    writable
}

/// A ConnectionManager holding a live in-process TLS link over loopback
/// to `peer_id`, so `get_peer_addr(peer_id)` hands out 127.0.0.1. The
/// handle keeps the far end alive; the TempDir holds the certificates.
pub(crate) async fn live_link(
    our_id: &str,
    peer_id: &str,
) -> (
    std::sync::Arc<crate::protocol::ConnectionManager>,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
) {
    use crate::protocol::{CertificateManager, ConnectionManager};
    use std::sync::Arc;

    let temp = tempfile::TempDir::new().expect("tempdir");
    let certs = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
    certs.init().expect("init certificates");
    let server_cm = Arc::new(ConnectionManager::new(certs.clone()).expect("server cm"));
    server_cm.set_device_identity(our_id, "Us");
    let client_cm = Arc::new(ConnectionManager::new(certs).expect("client cm"));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("listener addr");

    let server = server_cm.clone();
    let accepted_peer = peer_id.to_string();
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept the link");
        server
            .accept_test(accepted_peer, stream)
            .await
            .expect("accept_test");
        std::future::pending::<()>().await;
    });

    client_cm
        .connect(&peer_id.to_string(), addr)
        .await
        .expect("connect the link");
    (client_cm, handle, temp)
}

/// A computer called `id` that is connected to nothing.
pub(crate) fn lone_end(
    id: &str,
) -> (
    std::sync::Arc<crate::protocol::ConnectionManager>,
    tempfile::TempDir,
) {
    use crate::protocol::{CertificateManager, ConnectionManager};
    use std::sync::Arc;

    let folder = tempfile::tempdir().expect("tempdir");
    let certs = Arc::new(CertificateManager::new(folder.path().to_path_buf()));
    certs.init().expect("init certificates");
    certs
        .ensure_own_certificate(id, "A computer")
        .expect("a certificate");
    let cm = Arc::new(ConnectionManager::new(certs).expect("cm"));
    cm.set_device_identity(id, "A computer");
    (cm, folder)
}

/// Like [`live_link`], but the far end's ConnectionManager is handed back
/// too, so a test can read what was sent over the link
/// (`recv_packet(peer_id)` on the far end).
pub(crate) async fn live_link_pair(
    our_id: &str,
    peer_id: &str,
) -> (
    std::sync::Arc<crate::protocol::ConnectionManager>,
    std::sync::Arc<crate::protocol::ConnectionManager>,
    tempfile::TempDir,
) {
    live_link_pair_at(our_id, peer_id, std::net::Ipv4Addr::LOCALHOST.into()).await
}

/// The same with the far end at `address`, listening as the daemon does.
pub(crate) async fn live_link_pair_at(
    our_id: &str,
    peer_id: &str,
    address: std::net::IpAddr,
) -> (
    std::sync::Arc<crate::protocol::ConnectionManager>,
    std::sync::Arc<crate::protocol::ConnectionManager>,
    tempfile::TempDir,
) {
    use crate::protocol::{CertificateManager, ConnectionManager};
    use std::sync::Arc;

    let temp = tempfile::TempDir::new().expect("tempdir");
    let certs = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
    certs.init().expect("init certificates");
    let far_end = Arc::new(ConnectionManager::new(certs.clone()).expect("far-end cm"));
    far_end.set_device_identity(our_id, "Us");
    let near_end = Arc::new(ConnectionManager::new(certs).expect("near-end cm"));

    let listener = crate::protocol::address::listen(0).await.expect("listen");
    let port = listener.local_addr().expect("listener addr").port();
    let addr = (address, port).into();
    let peer = peer_id.to_string();
    let accept = async {
        let (stream, _) = listener.accept().await.expect("accept the link");
        far_end
            .accept_test(peer.clone(), stream)
            .await
            .expect("accept_test");
    };
    let connect = async {
        near_end
            .connect(&peer, addr)
            .await
            .expect("connect the link");
    };
    tokio::join!(accept, connect);
    (near_end, far_end, temp)
}

/// Pin the certificate the device presents on its live link, as pairing it
/// does.
pub(crate) async fn pin_link(cm: &crate::protocol::ConnectionManager, device_id: &str) {
    let cert = cm.get_peer_certificate(&device_id.to_string()).await;
    cm.cert_manager
        .store_peer_certificate(device_id, &cert.expect("a certificate"))
        .expect("pin");
}

/// One more live link out of `cm`, the near end: a far end that answers
/// as `peer_id` and shares `cm`'s certificates, the way
/// [`live_link_pair`] does. The near end is the client, so `cm` needs no
/// identity; `our_id` is what the far end's certificate is made for, when
/// the shared certificates have none yet. What the far end receives is
/// read with `recv_packet(peer_id)` on it. The handle keeps the far end's
/// listener alive; abort it when the test is done.
pub(crate) async fn link_from(
    cm: &std::sync::Arc<crate::protocol::ConnectionManager>,
    our_id: &str,
    peer_id: &str,
) -> (
    std::sync::Arc<crate::protocol::ConnectionManager>,
    tokio::task::JoinHandle<()>,
) {
    use crate::protocol::ConnectionManager;
    use std::sync::Arc;

    let far_end = Arc::new(ConnectionManager::new(cm.cert_manager.clone()).expect("far-end cm"));
    far_end.set_device_identity(our_id, "Us");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("listener addr");
    let peer = peer_id.to_string();
    let server = far_end.clone();
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept the link");
        server.accept_test(peer, stream).await.expect("accept_test");
        std::future::pending::<()>().await;
    });

    cm.connect(&peer_id.to_string(), addr)
        .await
        .expect("connect the link");
    (far_end, handle)
}

/// A plugin that records, per device, every hook it is called through.
/// `connected()` / `disconnected()` / `handled()` list the devices each
/// hook fired for, in call order; `on_connected` answers two packets.
pub(crate) struct HookRecorder {
    name: String,
    incoming: Vec<String>,
    connected: std::sync::Mutex<Vec<String>>,
    disconnected: std::sync::Mutex<Vec<String>>,
    handled: std::sync::Mutex<Vec<String>>,
    /// The two lifecycle hooks in one list, so their order relative to
    /// each other is on record: `true` for a connect, `false` for a
    /// disconnect.
    lifecycle: std::sync::Mutex<Vec<bool>>,
    /// How long `on_disconnected` takes before it is on record. Zero
    /// unless a test asks for a teardown that takes time.
    disconnect_delay: std::time::Duration,
}

impl HookRecorder {
    pub(crate) fn new(name: &str, incoming: &[&str]) -> Self {
        Self {
            name: name.to_string(),
            incoming: incoming.iter().map(|s| s.to_string()).collect(),
            connected: std::sync::Mutex::new(Vec::new()),
            disconnected: std::sync::Mutex::new(Vec::new()),
            handled: std::sync::Mutex::new(Vec::new()),
            lifecycle: std::sync::Mutex::new(Vec::new()),
            disconnect_delay: std::time::Duration::ZERO,
        }
    }

    /// A plugin whose teardown takes `delay`: `on_disconnected` is on
    /// record only once that time has passed, the way a plugin that
    /// unmounts something has let go of it only at the end.
    pub(crate) fn with_disconnect_delay(mut self, delay: std::time::Duration) -> Self {
        self.disconnect_delay = delay;
        self
    }

    fn recorded(list: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
        list.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn connected(&self) -> Vec<String> {
        Self::recorded(&self.connected)
    }

    pub(crate) fn disconnected(&self) -> Vec<String> {
        Self::recorded(&self.disconnected)
    }

    pub(crate) fn handled(&self) -> Vec<String> {
        Self::recorded(&self.handled)
    }

    /// The lifecycle hook that fired last: `Some(true)` when the device
    /// last connected, `Some(false)` when it last disconnected, `None`
    /// when neither fired.
    pub(crate) fn last_hook_connected(&self) -> Option<bool> {
        self.lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .copied()
    }

    fn record_lifecycle(&self, connected: bool) {
        self.lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(connected);
    }
}

#[async_trait::async_trait]
impl crate::plugins::Plugin for HookRecorder {
    fn name(&self) -> &str {
        &self.name
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        self.incoming.clone()
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        Vec::new()
    }

    async fn handle_packet(
        &self,
        device_id: &str,
        _packet: crate::protocol::types::Packet,
    ) -> crate::utils::errors::Result<Option<Vec<crate::protocol::types::Packet>>> {
        self.handled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(device_id.to_string());
        Ok(None)
    }

    fn on_connected(&self, device_id: &str) -> Vec<crate::protocol::types::Packet> {
        self.connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(device_id.to_string());
        self.record_lifecycle(true);
        vec![
            crate::protocol::types::Packet::ping(),
            crate::protocol::types::Packet::new(
                "kdeconnect.hooked".to_string(),
                serde_json::json!({}),
            ),
        ]
    }

    async fn on_disconnected(&self, device_id: &str) {
        if !self.disconnect_delay.is_zero() {
            tokio::time::sleep(self.disconnect_delay).await;
        }
        self.disconnected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(device_id.to_string());
        self.record_lifecycle(false);
    }
}
