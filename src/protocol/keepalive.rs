//! TCP keepalive configuration
//!
//! Single Responsibility: Configure TCP keepalive on streams.

use socket2::SockRef;
use std::time::Duration;
use tokio::net::TcpStream;
use tracing::warn;

/// TCP_KEEPIDLE (Linux): seconds of idle time before the first keepalive
/// probe. Named so callers deriving a bounded "dead link must surface
/// within N seconds" deadline (the fault suite, `tests/fault_suite.rs`)
/// reference the actual production value instead of re-hardcoding it — a
/// future tuning change here must widen/narrow those deadlines with it,
/// never silently invalidate them.
pub const KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
/// TCP_KEEPINTVL (Linux): seconds between probes once idle.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// TCP_KEEPCNT (Linux): probes sent before the kernel gives up on the peer.
pub const KEEPALIVE_RETRIES: u32 = 3;
/// TCP_USER_TIMEOUT (Linux): bounds how long unacknowledged data may sit
/// before the kernel fails the socket outright (kdeconnectd BUG 476747).
pub const TCP_USER_TIMEOUT: Duration = Duration::from_secs(30);

/// Configures TCP keepalive on a stream.
/// On Linux: 30s idle, 10s interval, 3 retries.
/// On other platforms: OS defaults.
pub fn configure_keepalive(stream: &TcpStream) {
    apply_keepalive(&SockRef::from(stream));
}

/// Apply the keepalive options to `sock_ref`.
///
/// Split out of `configure_keepalive` so the failure path is reachable:
/// a TCP socket accepts every option, an AF_UNIX socket rejects all of
/// them, and a rejected option must be reported rather than dropped.
fn apply_keepalive(sock_ref: &SockRef) {
    if let Err(e) = sock_ref.set_keepalive(true) {
        report_option_failure("SO_KEEPALIVE", &e);
    }
    #[cfg(target_os = "linux")]
    {
        if let Err(e) = sock_ref.set_tcp_keepalive(
            &socket2::TcpKeepalive::new()
                .with_time(KEEPALIVE_IDLE)
                .with_interval(KEEPALIVE_INTERVAL)
                .with_retries(KEEPALIVE_RETRIES),
        ) {
            report_option_failure("TCP_KEEPIDLE", &e);
        }
        if let Err(e) = sock_ref.set_tcp_user_timeout(Some(TCP_USER_TIMEOUT)) {
            report_option_failure("TCP_USER_TIMEOUT", &e);
        }
    }
}

/// Report a keepalive option the socket refused. A dropped `setsockopt`
/// error means the link can die without the daemon ever noticing.
fn report_option_failure(option: &str, error: &std::io::Error) {
    warn!(
        option = option,
        error = %error,
        event = "keepalive_option_failed",
        "Could not set a TCP keepalive option; a dead idle link may go unnoticed"
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    /// A writer that appends to a shared buffer, so a test can read back
    /// the log lines the scope under test emitted.
    #[derive(Clone)]
    struct BufferWriter(std::sync::Arc<std::sync::Mutex<String>>);

    impl std::io::Write for BufferWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let mut guard = self.0.lock().expect("log buffer lock");
            guard.push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Run `f` with a subscriber that collects the log lines it emits.
    fn capture_logs(f: impl FnOnce()) -> String {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let writer = BufferWriter(buffer.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let guard = buffer.lock().expect("log buffer lock");
        guard.clone()
    }

    /// Assert via the socket that configure_keepalive actually applies the
    /// options — this is the test that would have caught "the module existed
    /// but was never called on the inbound path" being silently re-broken by
    /// a refactor of the function itself.
    #[tokio::test]
    async fn test_configure_keepalive_sets_socket_options() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");
        let stream = TcpStream::connect(addr)
            .await
            .expect("Value expected to be present");

        configure_keepalive(&stream);

        let sock_ref = SockRef::from(&stream);
        assert!(
            sock_ref.keepalive().expect("Value expected to be present"),
            "SO_KEEPALIVE must be on"
        );
        #[cfg(target_os = "linux")]
        {
            assert_eq!(
                sock_ref
                    .tcp_keepalive_time()
                    .expect("Value expected to be present"),
                KEEPALIVE_IDLE,
                "TCP_KEEPIDLE must be 30s (kdeconnectd BUG 476747)"
            );
            assert_eq!(
                sock_ref
                    .tcp_keepalive_interval()
                    .expect("Value expected to be present"),
                KEEPALIVE_INTERVAL,
                "TCP_KEEPINTVL must be 10s"
            );
            assert_eq!(
                sock_ref
                    .tcp_keepalive_retries()
                    .expect("Value expected to be present"),
                KEEPALIVE_RETRIES,
                "TCP_KEEPCNT must be 3"
            );
            assert_eq!(
                sock_ref
                    .tcp_user_timeout()
                    .expect("Value expected to be present"),
                Some(TCP_USER_TIMEOUT),
                "TCP_USER_TIMEOUT must bound unacknowledged keepalive probes"
            );
        }
    }

    /// A socket that rejects the keepalive options (an AF_UNIX socket has
    /// no TCP keepalive at all) must be reported, not swallowed: a dropped
    /// `setsockopt` error means a half-dead link stays "connected" until
    /// something else notices.
    #[cfg(unix)]
    #[test]
    fn test_keepalive_option_failures_are_reported() {
        let socket =
            std::os::unix::net::UnixDatagram::unbound().expect("Value expected to be present");
        let sock_ref = SockRef::from(&socket);

        let logs = capture_logs(|| apply_keepalive(&sock_ref));

        assert!(
            logs.contains("keepalive_option_failed"),
            "a rejected keepalive option must be reported, got: {logs}"
        );
        assert!(
            logs.contains("option="),
            "the failing option must be named, got: {logs}"
        );
    }
}
