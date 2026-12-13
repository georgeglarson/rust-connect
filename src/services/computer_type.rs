//! What kind of computer this is
//!
//! Single Responsibility: find out, for the icon other devices show.

use std::time::Duration;

use crate::device::DeviceType;

const HOSTNAMED: &str = "org.freedesktop.hostname1";
/// systemd-hostnamed starts when it is asked. A bus that does not answer is not waited for.
const ANSWER: Duration = Duration::from_secs(2);

pub async fn computer_type() -> DeviceType {
    // What Plasma runs as, then what the hardware says (kdeconnect-kde
    // kdeconnectconfig.cpp, `deviceType`).
    let plasma = std::env::var("PLASMA_PLATFORM").unwrap_or_default();
    if let Some(kind) = plasma_type(&plasma) {
        return kind;
    }
    let chassis = match tokio::time::timeout(ANSWER, chassis()).await {
        Ok(Ok(chassis)) => chassis,
        Ok(Err(e)) => {
            tracing::debug!(error = %e, event = "chassis_unknown", "Could not ask what kind of computer this is");
            String::new()
        }
        Err(_) => {
            tracing::debug!(
                event = "chassis_unknown",
                "No answer to what kind of computer this is"
            );
            String::new()
        }
    };
    chassis_type(&chassis)
}

async fn chassis() -> zbus::Result<String> {
    let bus = zbus::Connection::system().await?;
    let hostnamed = zbus::Proxy::new(&bus, HOSTNAMED, "/org/freedesktop/hostname1", HOSTNAMED);
    hostnamed.await?.get_property("Chassis").await
}

fn plasma_type(platforms: &str) -> Option<DeviceType> {
    let is = |platform| platforms.split(':').any(|p| p == platform);
    [
        ("phone", DeviceType::Phone),
        ("tablet", DeviceType::Tablet),
        ("mediacenter", DeviceType::Tv),
    ]
    .into_iter()
    .find_map(|(platform, kind)| is(platform).then_some(kind))
}

fn chassis_type(chassis: &str) -> DeviceType {
    match chassis {
        "laptop" | "convertible" => DeviceType::Laptop,
        "tablet" => DeviceType::Tablet,
        "handset" => DeviceType::Phone,
        _ => DeviceType::Desktop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_of_computer() {
        for (chassis, kind) in [
            ("laptop", DeviceType::Laptop),
            ("convertible", DeviceType::Laptop),
            ("tablet", DeviceType::Tablet),
            ("handset", DeviceType::Phone),
            ("desktop", DeviceType::Desktop),
            ("vm", DeviceType::Desktop),
            ("", DeviceType::Desktop),
        ] {
            assert_eq!(chassis_type(chassis), kind, "{chassis}");
        }
        assert_eq!(plasma_type("mediacenter"), Some(DeviceType::Tv));
        assert_eq!(plasma_type("phone:handset"), Some(DeviceType::Phone));
        assert_eq!(plasma_type("tablet"), Some(DeviceType::Tablet));
        assert_eq!(plasma_type("desktop"), None);
        assert_eq!(plasma_type(""), None);
    }
}
