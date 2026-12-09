//! Capture the log lines a test's code under test emits.
//!
//! Test-only: compiled with `cfg(test)` alone, never into a shipped
//! build. Exists so a test that asserts on a log line does not have to
//! install its own subscriber.

use std::io::Write;
use std::sync::{Arc, Mutex};

use tracing::subscriber::DefaultGuard;

/// A writer that appends everything written to it to a shared buffer.
#[derive(Clone)]
struct BufferWriter(Arc<Mutex<String>>);

impl Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self.0.lock().expect("log buffer lock");
        guard.push_str(&String::from_utf8_lossy(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A capture session: install it, run the code under test, then read
/// back what was logged.
///
/// The subscriber is installed for the current thread, so the code under
/// test must run on the thread that started the capture.
pub struct LogCapture {
    buffer: Arc<Mutex<String>>,
    _guard: DefaultGuard,
}

impl LogCapture {
    /// Start capturing. Everything logged on this thread until the
    /// capture is dropped is collected.
    pub fn start() -> Self {
        let buffer = Arc::new(Mutex::new(String::new()));
        let writer = BufferWriter(buffer.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            buffer,
            _guard: guard,
        }
    }

    /// The log lines collected so far.
    pub fn logs(&self) -> String {
        let guard = self.buffer.lock().expect("log buffer lock");
        guard.clone()
    }
}
