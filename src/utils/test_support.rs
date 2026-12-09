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
    use crate::protocol::{CertificateManager, ConnectionManager};
    use std::sync::Arc;

    let temp = tempfile::TempDir::new().expect("tempdir");
    let certs = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
    certs.init().expect("init certificates");
    let far_end = Arc::new(ConnectionManager::new(certs.clone()).expect("far-end cm"));
    far_end.set_device_identity(our_id, "Us");
    let near_end = Arc::new(ConnectionManager::new(certs).expect("near-end cm"));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("listener addr");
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
