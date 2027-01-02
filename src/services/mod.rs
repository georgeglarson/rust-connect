//! Services module
//!
//! Single Responsibility: High-level orchestration of protocol components.

mod address_changes;
pub(crate) mod bluetooth;
pub mod broadcast_fallback;
pub(crate) mod browsers;
pub mod computer_type;
pub mod connection_orchestrator;
pub(crate) mod desktop_login;
pub(crate) mod device_popups;
pub mod device_removal;
pub mod device_settings;
pub mod discovery_coordinator;
mod discovery_handlers;
pub mod finding;
pub(crate) mod folder_chooser;
pub mod input_devices;
pub mod network_watcher;
pub(crate) mod own_battery;
pub(crate) mod own_calls;
pub(crate) mod own_lock;
pub(crate) mod pairing;
pub(crate) mod phone_players;
pub mod plugin_init;
pub mod plugin_switch;
pub mod report;
pub mod service_manager;
pub mod shortcuts;
pub(crate) mod stay_away;
pub(crate) mod tray;
pub mod update_check;
pub mod web_page;
