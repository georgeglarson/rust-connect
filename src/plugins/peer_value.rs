//! One policy for a value a peer sends that cannot be used.
//!
//! A key that is absent (or null) is not a bad value: each plugin keeps
//! its own meaning for absence. A key that is present with the wrong type
//! or out of range is handled by what the value is for:
//!
//! - It drives an action on this machine (input, a file, a command, a
//!   mount, a change of state): [`action`] refuses the whole packet. Nothing
//!   in a refused packet is acted on, so a plugin reads every action value
//!   before it acts on any of them.
//! - It is only shown or recorded: [`display`] warns and returns `None`,
//!   and the caller substitutes the default it uses when the key is absent.

use serde_json::Value;
use tracing::warn;

use crate::utils::errors::{Error, Result};

/// Read an action value. Absent or null: `Ok(None)`. Unusable: a warning
/// naming the device and key, and `Err(InvalidPacket)` for the caller to
/// return, which refuses the packet.
pub(crate) fn action<'a, T>(
    device_id: &str,
    body: &'a Value,
    key: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match read(value) {
            Some(read) => Ok(Some(read)),
            None => {
                warn!(
                    device_id = %device_id,
                    key = ?key,
                    value = %value,
                    event = "peer_value_refused",
                    "Refusing a packet: a value it would act on is unusable"
                );
                Err(Error::InvalidPacket(format!(
                    "unusable value for {key}: {value}"
                )))
            }
        },
    }
}

/// Read a display-only value. Absent, null or unusable: `None`, with a
/// warning naming the device and key when it was unusable.
pub(crate) fn display<'a, T>(
    device_id: &str,
    body: &'a Value,
    key: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Option<T> {
    match body.get(key) {
        None | Some(Value::Null) => None,
        Some(value) => {
            let read = read(value);
            if read.is_none() {
                warn!(
                    device_id = %device_id,
                    key = ?key,
                    value = %value,
                    event = "peer_value_defaulted",
                    "A value the peer sent is unusable; using the default"
                );
            }
            read
        }
    }
}

/// Deserialize a body whose fields drive an action. Any unusable field
/// refuses the packet, with a warning naming the device and the field.
pub(crate) fn action_body<T: serde::de::DeserializeOwned>(
    device_id: &str,
    body: &Value,
) -> Result<T> {
    serde_path_to_error::deserialize(body).map_err(|e| {
        let key = e.path().to_string();
        warn!(
            device_id = %device_id,
            key = ?key,
            error = %e.inner(),
            event = "peer_value_refused",
            "Refusing a packet: a value it would act on is unusable"
        );
        Error::InvalidPacket(format!("unusable value at {key}: {}", e.inner()))
    })
}

/// Deserialize a display-only body. Each top-level field that cannot be
/// used is dropped, with a warning naming the device and the field, so
/// the struct's default for that field applies. A field with no default
/// (a required one) cannot be dropped: then the packet is refused, as it
/// is when that field is absent.
pub(crate) fn display_body<T: serde::de::DeserializeOwned>(
    device_id: &str,
    body: &Value,
) -> Result<T> {
    let mut current = body.clone();
    loop {
        let error = match serde_path_to_error::deserialize::<_, T>(&current) {
            Ok(read) => return Ok(read),
            Err(error) => error,
        };
        let key = match error.path().iter().next() {
            Some(serde_path_to_error::Segment::Map { key }) => Some(key.clone()),
            _ => None,
        };
        let dropped = match (key, current.as_object_mut()) {
            (Some(key), Some(fields)) => fields.remove(&key).map(|value| (key, value)),
            _ => None,
        };
        match dropped {
            Some((key, value)) => warn!(
                device_id = %device_id,
                key = ?key,
                value = %value,
                event = "peer_value_defaulted",
                "A value the peer sent is unusable; using the default"
            ),
            None => {
                let key = error.path().to_string();
                warn!(
                    device_id = %device_id,
                    key = ?key,
                    error = %error.inner(),
                    event = "peer_value_refused",
                    "Refusing a packet: a value it needs is unusable"
                );
                return Err(Error::InvalidPacket(format!(
                    "unusable value at {key}: {}",
                    error.inner()
                )));
            }
        }
    }
}

/// An integer that fits in i32.
pub(crate) fn as_i32(value: &Value) -> Option<i32> {
    value.as_i64().and_then(|v| i32::try_from(v).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::log_capture::{capture_logs, has_event};
    use serde_json::json;

    const DEVICE: &str = "peervalue-aaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn action_reads_absent_null_and_good_values() {
        let body = json!({"n": null, "b": true});
        assert_eq!(
            action(DEVICE, &body, "missing", Value::as_bool).expect("test value"),
            None
        );
        assert_eq!(
            action(DEVICE, &body, "n", Value::as_bool).expect("test value"),
            None
        );
        assert_eq!(
            action(DEVICE, &body, "b", Value::as_bool).expect("test value"),
            Some(true)
        );
    }

    #[test]
    fn action_refuses_an_unusable_value_and_names_the_device() {
        let body = json!({"b": "yes"});
        let mut result = None;
        let lines = capture_logs(|| result = Some(action(DEVICE, &body, "b", Value::as_bool)));
        assert!(matches!(result, Some(Err(Error::InvalidPacket(_)))));
        assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
        assert!(lines.join("\n").contains(DEVICE), "{lines:?}");
    }

    #[test]
    fn display_defaults_an_unusable_value_with_a_warning() {
        let body = json!({"s": 5, "ok": "x"});
        let mut result = Some("set");
        let lines = capture_logs(|| result = display(DEVICE, &body, "s", Value::as_str));
        assert_eq!(result, None);
        assert!(has_event(&lines, "peer_value_defaulted"), "{lines:?}");
        assert!(lines.join("\n").contains(DEVICE), "{lines:?}");
        let quiet = capture_logs(|| {
            assert_eq!(display(DEVICE, &body, "ok", Value::as_str), Some("x"));
            assert_eq!(display(DEVICE, &body, "missing", Value::as_str), None);
        });
        assert!(!has_event(&quiet, "peer_value_defaulted"), "{quiet:?}");
    }

    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct Shown {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        count: u32,
    }

    #[test]
    fn display_body_drops_each_unusable_optional_field() {
        let body = json!({"id": "a", "title": 5, "count": "x"});
        let mut result = None;
        let lines = capture_logs(|| result = Some(display_body::<Shown>(DEVICE, &body)));
        assert_eq!(
            result.expect("test value").expect("test value"),
            Shown {
                id: "a".into(),
                title: None,
                count: 0
            }
        );
        let defaulted = lines
            .iter()
            .filter(|l| l.contains("peer_value_defaulted"))
            .count();
        assert_eq!(defaulted, 2, "one warning per dropped field: {lines:?}");
        assert!(lines.join("\n").contains(DEVICE), "{lines:?}");
    }

    #[test]
    fn display_body_refuses_an_unusable_required_field() {
        let body = json!({"id": 7, "title": "t"});
        let mut result = None;
        let lines = capture_logs(|| result = Some(display_body::<Shown>(DEVICE, &body)));
        assert!(matches!(result, Some(Err(Error::InvalidPacket(_)))));
        assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
    }

    #[test]
    fn action_body_refuses_any_unusable_field() {
        let body = json!({"id": "a", "count": "x"});
        let mut result = None;
        let lines = capture_logs(|| result = Some(action_body::<Shown>(DEVICE, &body)));
        assert!(matches!(result, Some(Err(Error::InvalidPacket(_)))));
        assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
        assert!(lines.join("\n").contains("count"), "{lines:?}");
    }

    #[test]
    fn as_i32_refuses_values_outside_i32() {
        assert_eq!(as_i32(&json!(7)), Some(7));
        assert_eq!(as_i32(&json!(i64::from(i32::MAX) + 1)), None);
        assert_eq!(as_i32(&json!("7")), None);
    }
}
