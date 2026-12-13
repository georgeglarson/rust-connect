//! How a device is
//!
//! Single Responsibility: kdeconnect-kde's battery, connectivity report,
//! lock and telephony plugins.

use async_trait::async_trait;
use zbus::fdo;

use super::object::{differing, one, Asked, Member, Object, Properties, Said, Value};
use super::{done, Of};
use crate::api::extractors::ApiJson;
use crate::api::handlers;
use crate::api::types::LockDeviceRequest;
use Member::{Method, Property, Setting, Signal};

pub(super) struct Battery(pub(super) Of);

#[async_trait]
impl Object for Battery {
    const NAME: &'static str = "org.kde.kdeconnect.device.battery";
    const MEMBERS: &'static [Member] = &[
        Property("charge", "i"),
        Property("isCharging", "b"),
        Property("hasBattery", "b"),
        Property("iconName", "s"),
        Signal("refreshed", "bi"),
    ];

    async fn properties(&self) -> Properties {
        let battery = self.0.state.plugins.battery.get_battery(&self.0.id);
        let (charge, charging) = battery.map_or((-1, false), |b| (b.current_charge, b.is_charging));
        vec![
            ("charge", Value::from(charge)),
            ("isCharging", Value::from(charging)),
            ("hasBattery", Value::from(charge >= 0)),
            ("iconName", Value::from(battery_icon(charge, charging))),
        ]
    }

    async fn call(&self, method: &str, _: Asked) -> fdo::Result<Option<Value>> {
        Err(fdo::Error::UnknownMethod(method.into()))
    }

    fn changed(_: &Properties, now: &Properties) -> Vec<Said> {
        refreshed(now, "isCharging", "charge")
    }
}

/// batteryplugin.cpp, iconName.
fn battery_icon(charge: i32, charging: bool) -> String {
    let level = match charge {
        ..0 => return "battery-missing-symbolic".to_string(),
        0..10 => "empty",
        10..25 => "caution",
        25..50 => "low",
        50..75 => "good",
        75.. => "full",
    };
    let charging = if charging { "-charging" } else { "" };
    format!("battery-{level}{charging}-symbolic")
}

/// The signal of that name, which says both.
fn refreshed(now: &Properties, first: &str, second: &str) -> Vec<Said> {
    let value = |name| one(now, name).and_then(super::object::copy);
    let says = [value(first), value(second)].into_iter().flatten();
    vec![("refreshed", says.collect())]
}

pub(super) struct Connectivity(pub(super) Of);

#[async_trait]
impl Object for Connectivity {
    const NAME: &'static str = "org.kde.kdeconnect.device.connectivity_report";
    const MEMBERS: &'static [Member] = &[
        Property("cellularNetworkType", "s"),
        Property("cellularNetworkStrength", "i"),
        Property("iconName", "s"),
        Property("subscriptionsJson", "s"),
        Signal("refreshed", "si"),
    ];

    async fn properties(&self) -> Properties {
        let sims = self.0.state.plugins.connectivity.sims(&self.0.id);
        let sims = sims.unwrap_or_default();
        // Of two that are as good, the first.
        let best = sims.iter().rev().max_by_key(|sim| sim.signal_strength);
        let best = best.map(|sim| (sim.network_type.as_str(), sim.signal_strength));
        let (network, strength) = best.unwrap_or(("", -1));
        let all: Vec<_> = sims
            .iter()
            .map(|sim| {
                serde_json::json!({
                    "name": sim.name.as_deref().unwrap_or_default(),
                    "networkType": sim.network_type,
                    "signalStrength": sim.signal_strength,
                    "iconName": signal_icon(&sim.network_type, sim.signal_strength),
                })
            })
            .collect();
        vec![
            ("cellularNetworkType", Value::from(network.to_string())),
            ("cellularNetworkStrength", Value::from(strength)),
            ("iconName", Value::from(signal_icon(network, strength))),
            (
                "subscriptionsJson",
                Value::from(serde_json::Value::from(all).to_string()),
            ),
        ]
    }

    async fn call(&self, method: &str, _: Asked) -> fdo::Result<Option<Value>> {
        Err(fdo::Error::UnknownMethod(method.into()))
    }

    fn changed(_: &Properties, now: &Properties) -> Vec<Said> {
        refreshed(now, "cellularNetworkType", "cellularNetworkStrength")
    }
}

/// connectivity_reportplugin.cpp, iconNameFor.
fn signal_icon(network: &str, strength: i32) -> String {
    let bars = match strength {
        ..0 => "off",
        0 => "0",
        1 => "20",
        2 => "60",
        3 => "80",
        4 => "100",
        5.. => "available",
    };
    let network = match network {
        "5G" | "LTE" | "HSPA" | "UMTS" | "EDGE" | "GPRS" => {
            format!("-{}", network.to_ascii_lowercase())
        }
        _ => String::new(),
    };
    format!("network-mobile-{bars}{network}")
}

pub(super) struct Lock(pub(super) Of);

impl Lock {
    async fn set_locked(&self, locked: bool) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        let action = if locked { "lock" } else { "unlock" }.to_string();
        done(handlers::lock_device(state, device, ApiJson(LockDeviceRequest { action })).await)
    }
}

#[async_trait]
impl Object for Lock {
    const NAME: &'static str = "org.kde.kdeconnect.device.lockdevice";
    const MEMBERS: &'static [Member] = &[
        Setting("isLocked", "b"),
        Method("setLocked", "b", ""),
        Signal("lockedChanged", "b"),
    ];

    async fn properties(&self) -> Properties {
        let locked = self.0.state.plugins.lock.is_locked(&self.0.id).await;
        vec![("isLocked", Value::from(locked == Some(true)))]
    }

    async fn set(&self, _: &str, value: Value) -> fdo::Result<()> {
        let locked = value == Value::from(true);
        self.set_locked(locked).await.map(drop)
    }

    async fn call(&self, _: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        self.set_locked(asked.flag(0)).await
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = differing(before, now, &[("isLocked", "lockedChanged")]);
        told.into_iter()
            .map(|(s, value)| (s, vec![value]))
            .collect()
    }
}

pub(super) struct VirtualMonitor(pub(super) Of);

#[async_trait]
impl Object for VirtualMonitor {
    const NAME: &'static str = "org.kde.kdeconnect.device.virtualmonitor";
    const MEMBERS: &'static [Member] = &[
        Property("active", "b"),
        Property("isVirtualMonitorAvailable", "b"),
        Property("lastError", "s"),
        Method("requestVirtualMonitor", "", "b"),
        Method("stop", "", ""),
        Signal("activeChanged", ""),
    ];

    async fn properties(&self) -> Properties {
        let status = self.0.state.plugins.virtualmonitor.status(&self.0.id);
        vec![
            ("active", Value::from(status.active)),
            ("isVirtualMonitorAvailable", Value::from(status.available)),
            (
                "lastError",
                Value::from(status.last_error.unwrap_or_default()),
            ),
        ]
    }

    /// What asked reads `lastError` when it could not be started.
    async fn call(&self, method: &str, _: Asked) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        if method == "stop" {
            return done(handlers::stop_virtual_monitor(state, device).await);
        }
        let started = handlers::start_virtual_monitor(state, device).await;
        Ok(Some(Value::from(started.is_ok())))
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = differing(before, now, &[("active", "activeChanged")]);
        told.into_iter().map(|(s, _)| (s, Vec::new())).collect()
    }
}

/// It only says that there is a call: `callReceived`, of
/// [`PluginEvent::TelephonyUpdate`](crate::plugins::events::PluginEvent).
pub(super) struct Telephony;

impl Telephony {
    pub(super) const CALL: &'static str = "callReceived";
}

#[async_trait]
impl Object for Telephony {
    const NAME: &'static str = "org.kde.kdeconnect.device.telephony";
    const MEMBERS: &'static [Member] = &[Signal(Self::CALL, "sss")];

    async fn call(&self, method: &str, _: Asked) -> fdo::Result<Option<Value>> {
        Err(fdo::Error::UnknownMethod(method.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_those_of_kde_connect() {
        for (charge, charging, icon) in [
            (-1, true, "battery-missing-symbolic"),
            (0, false, "battery-empty-symbolic"),
            (9, true, "battery-empty-charging-symbolic"),
            (10, false, "battery-caution-symbolic"),
            (25, false, "battery-low-symbolic"),
            (50, false, "battery-good-symbolic"),
            (74, true, "battery-good-charging-symbolic"),
            // As recorded from kdeconnect-kde.
            (83, true, "battery-full-charging-symbolic"),
        ] {
            assert_eq!(battery_icon(charge, charging), icon);
        }
        for (network, strength, icon) in [
            ("LTE", -1, "network-mobile-off-lte"),
            ("", 0, "network-mobile-0"),
            ("CDMA", 2, "network-mobile-60"),
            ("GPRS", 4, "network-mobile-100-gprs"),
            ("5G", 5, "network-mobile-available-5g"),
            // As recorded.
            ("LTE", 3, "network-mobile-80-lte"),
            ("5G", 1, "network-mobile-20-5g"),
        ] {
            assert_eq!(signal_icon(network, strength), icon);
        }
    }
}
