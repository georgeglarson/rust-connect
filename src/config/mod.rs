//! Configuration Management
//!
//! This module handles application configuration.
//! - api_key: The API key file (read, generate, persist)
//! - computer: What is set for this computer while the daemon runs
//! - settings: Configuration loading and validation only

pub(crate) mod api_key;
pub mod computer;
pub mod settings;
