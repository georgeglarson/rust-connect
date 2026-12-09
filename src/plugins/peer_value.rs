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

/// What the peer sent, for a warning or an error. Numbers and booleans
/// are named as they are; strings, lists and objects only by kind: a
/// string can be a password, and can carry line breaks into the log.
pub(crate) fn kind(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(_) => "a string".to_string(),
        Value::Array(_) => "a list".to_string(),
        Value::Object(_) => "an object".to_string(),
    }
}

/// A serde error, told without the value in it: serde's messages quote
/// the offending value ("invalid type: string \"…\""), which can be a
/// typed keystroke or a secret. A missing field names only the field.
fn serde_reason(error: &serde_json::Error) -> String {
    let message = error.to_string();
    if message.starts_with("missing field") {
        message
    } else {
        "not the expected type or range".to_string()
    }
}

/// Warn that a packet is refused for an unusable `key`, naming the device,
/// and return the error that refuses it. `what` describes the value; see
/// [`kind`].
pub(crate) fn refuse(device_id: &str, key: &str, what: &str) -> Error {
    warn!(
        device_id = %device_id,
        key = ?key,
        value = %what,
        event = "peer_value_refused",
        "Refusing a packet: a value it needs is unusable"
    );
    Error::InvalidPacket(format!("unusable value for {key:?}: {what}"))
}

/// Read an action value. Absent or null: `Ok(None)`. Unusable: a warning
/// naming the device and key, and `Err(InvalidPacket)` for the caller to
/// return, which refuses the packet.
pub(crate) fn action<'a, T>(
    device_id: &str,
    body: &'a Value,
    key: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>> {
    // A body that is not an object has no keys at all; reading each key
    // as absent would act on defaults the peer never sent.
    if !body.is_object() {
        return Err(refuse(device_id, "body", &kind(body)));
    }
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match read(value) {
            Some(read) => Ok(Some(read)),
            None => Err(refuse(device_id, key, &kind(value))),
        },
    }
}

/// Like [`action`], for a secret: a refusal names the value's type only
/// (a password sent as a number must not be written to the log).
pub(crate) fn secret<'a, T>(
    device_id: &str,
    body: &'a Value,
    key: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>> {
    if !body.is_object() {
        return Err(refuse(device_id, "body", &kind(body)));
    }
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match read(value) {
            Some(read) => Ok(Some(read)),
            None => Err(refuse(device_id, key, type_name(value))),
        },
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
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
                    value = %kind(value),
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
    // Serde reads a JSON list into a struct by position; a body must be
    // an object with named fields.
    if !body.is_object() {
        return Err(refuse(device_id, "body", &kind(body)));
    }
    // Null is absence: a field sent as null is read as if it were not
    // sent (its default, or "missing" when it is required).
    let mut body = body.clone();
    if let Some(fields) = body.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    serde_path_to_error::deserialize(&body)
        .map_err(|e| refuse(device_id, &e.path().to_string(), &serde_reason(e.inner())))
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
    match read_display::<T>(body) {
        Ok((read, defaulted)) => {
            warn_defaulted(device_id, &defaulted);
            Ok(read)
        }
        Err((key, what)) => Err(refuse(device_id, &key, &what)),
    }
}

/// Read one entry of a display-only list the way [`display_body`] reads a
/// body, but an entry that cannot be read is dropped with a
/// `peer_value_defaulted` warning: the packet is not refused, only that
/// entry is lost.
pub(crate) fn display_entry<T: serde::de::DeserializeOwned>(
    device_id: &str,
    list: &str,
    entry: &Value,
) -> Option<T> {
    match read_display::<T>(entry) {
        Ok((read, defaulted)) => {
            warn_defaulted(device_id, &defaulted);
            Some(read)
        }
        Err((key, what)) => {
            warn!(
                device_id = %device_id,
                key = ?list,
                field = ?key,
                value = %what,
                event = "peer_value_defaulted",
                "An entry the peer sent is unusable; leaving it out"
            );
            None
        }
    }
}

fn warn_defaulted(device_id: &str, defaulted: &[(String, String)]) {
    for (key, what) in defaulted {
        warn!(
            device_id = %device_id,
            key = ?key,
            value = %what,
            event = "peer_value_defaulted",
            "A value the peer sent is unusable; using the default"
        );
    }
}

/// The reading behind [`display_body`] and [`display_entry`], logging
/// nothing: the value read and the fields defaulted to read it, or the
/// key and description of what made it unreadable.
#[allow(clippy::type_complexity)]
fn read_display<T: serde::de::DeserializeOwned>(
    body: &Value,
) -> std::result::Result<(T, Vec<(String, String)>), (String, String)> {
    if !body.is_object() {
        return Err(("body".to_string(), kind(body)));
    }
    let mut current = body.clone();
    // Reported only once the body is read: a packet refused for a required
    // field reports the refusal, not defaults it never applied.
    let mut defaulted: Vec<(String, String)> = Vec::new();
    loop {
        let error = match serde_path_to_error::deserialize::<_, T>(&current) {
            Ok(read) => return Ok((read, defaulted)),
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
            // Null is absence: dropped quietly, as if it were not sent.
            Some((_, Value::Null)) => {}
            Some((key, value)) => defaulted.push((key, kind(&value))),
            None => return Err((error.path().to_string(), serde_reason(error.inner()))),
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
    fn action_refuses_a_body_that_is_not_an_object() {
        for body in [json!(["port", 22]), json!("x"), json!(5)] {
            let mut result = None;
            let lines =
                capture_logs(|| result = Some(action(DEVICE, &body, "port", Value::as_u64)));
            assert!(
                matches!(result, Some(Err(Error::InvalidPacket(_)))),
                "{body}"
            );
            assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
        }
    }

    #[test]
    fn refusals_name_the_kind_never_the_value_and_escape_the_key() {
        let body = json!({"password": ["hunter2"], "pin": "hunter3", "evil\nkey": 5});
        let mut errors = Vec::new();
        let lines = capture_logs(|| {
            errors.push(action(DEVICE, &body, "password", Value::as_str).expect_err("refused"));
            errors.push(action(DEVICE, &body, "pin", Value::as_u64).expect_err("refused"));
            errors.push(action(DEVICE, &body, "evil\nkey", Value::as_str).expect_err("refused"));
        });
        let text = format!(
            "{}\n{errors:?}\n{}",
            lines.join("\n"),
            errors
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(
            !text.contains("hunter2") && !text.contains("hunter3"),
            "{text}"
        );
        assert!(
            !text.contains("evil\nkey"),
            "a raw line break from the key: {text}"
        );
        assert!(text.contains("a list"), "{text}");
    }

    #[test]
    fn typed_body_refusals_do_not_quote_the_value() {
        let body = json!({"id": "a", "count": "typed secret"});
        let mut result = None;
        let lines = capture_logs(|| result = Some(action_body::<Shown>(DEVICE, &body)));
        let error = result.expect("ran").expect_err("refused").to_string();
        let text = format!("{}\n{error}", lines.join("\n"));
        assert!(!text.contains("typed secret"), "{text}");
        assert!(text.contains("count"), "the field is named: {text}");
    }

    #[test]
    fn display_body_refusal_reports_no_defaults() {
        let body = json!({"id": 7, "title": 5});
        let mut result = None;
        let lines = capture_logs(|| result = Some(display_body::<Shown>(DEVICE, &body)));
        assert!(matches!(result, Some(Err(Error::InvalidPacket(_)))));
        assert!(!has_event(&lines, "peer_value_defaulted"), "{lines:?}");
    }

    #[test]
    fn display_body_treats_null_as_absent() {
        let body = json!({"id": "a", "count": null});
        let mut result = None;
        let lines = capture_logs(|| result = Some(display_body::<Shown>(DEVICE, &body)));
        assert_eq!(result.expect("ran").expect("read").count, 0);
        assert!(!has_event(&lines, "peer_value_defaulted"), "{lines:?}");
    }

    #[test]
    fn as_i32_refuses_values_outside_i32() {
        assert_eq!(as_i32(&json!(7)), Some(7));
        assert_eq!(as_i32(&json!(i64::from(i32::MAX) + 1)), None);
        assert_eq!(as_i32(&json!("7")), None);
    }
}
