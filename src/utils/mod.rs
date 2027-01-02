//! Utility modules for Rust Connect

pub(crate) mod backoff;
pub mod deferred_logs;
pub mod errors;
pub(crate) mod file_url;
pub(crate) mod https;
pub(crate) mod in_order;
pub(crate) mod json_file;
pub(crate) mod kept_files;
pub(crate) mod lock_file;
pub mod log_recorder;
pub mod logging;
pub(crate) mod outside;
pub(crate) mod overlay;
pub(crate) mod portal;
pub(crate) mod replace_file;
pub(crate) mod screens;
#[cfg(test)]
pub mod test_support;
pub(crate) mod unique_file;
pub(crate) mod wayland;
pub(crate) mod x11;

/// Render a panic's payload as a message.
pub mod panic;

/// Test-only helper: capture the crate's `tracing` output inside a scope.
#[cfg(any(test, feature = "test-helpers"))]
pub mod log_capture;

// Re-export commonly used types
pub use errors::{Error, Result};
pub use logging::{init_logging, init_logging_from_env, LogFormat};
