//! Utility modules for Rust Connect

pub mod deferred_logs;
pub mod errors;
pub mod logging;
#[cfg(test)]
pub mod test_support;
#[cfg(test)]
pub(crate) mod test_log_capture;

/// Test-only helper: capture the crate's `tracing` output inside a scope.
#[cfg(any(test, feature = "test-helpers"))]
pub mod log_capture;

// Re-export commonly used types
pub use errors::{Error, Result};
pub use logging::{init_logging, init_logging_from_env, LogFormat};
