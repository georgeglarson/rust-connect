//! Panic payload rendering.
//!
//! Single Responsibility: turn the payload a panic carries into a
//! message that fits in a log line.
//!
//! Both the packet router and the plugin registry catch a plugin's
//! panic so the fan-out survives it; this is the one place that knows
//! how to say what the panic was.

use std::any::Any;

/// The message a panicked task left behind.
///
/// A panic's payload is a `Box<dyn Any>`: usually a `&str` or a
/// `String`, occasionally something else entirely.
///
/// The text is escaped (`{:?}` of the string, so a newline cannot start a
/// log line of its own) and capped at `MAX_PANIC_MESSAGE_CHARS`.
pub fn payload_message(payload: Box<dyn Any + Send>) -> String {
    let raw = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned());
    let Some(raw) = raw else {
        return "unknown panic payload".to_string();
    };
    let escaped = raw.escape_debug().to_string();
    if escaped.chars().count() > MAX_PANIC_MESSAGE_CHARS {
        let cut: String = escaped.chars().take(MAX_PANIC_MESSAGE_CHARS).collect();
        format!("{cut}…")
    } else {
        escaped
    }
}

/// How much of a panic message reaches the log.
pub const MAX_PANIC_MESSAGE_CHARS: usize = 512;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn a_str_payload_becomes_its_message() {
        let payload: Box<dyn Any + Send> = Box::new("boom");
        assert_eq!(payload_message(payload), "boom");
    }

    #[test]
    fn a_string_payload_becomes_its_message() {
        let payload: Box<dyn Any + Send> = Box::new("boom".to_string());
        assert_eq!(payload_message(payload), "boom");
    }

    #[test]
    fn a_payload_stays_on_one_bounded_line() {
        let payload: Box<dyn Any + Send> = Box::new(format!("a\nb{}", "x".repeat(2000)));
        let message = payload_message(payload);
        assert!(!message.contains('\n'), "the newline is escaped");
        assert!(message.starts_with("a\\nb"));
        assert!(message.chars().count() <= MAX_PANIC_MESSAGE_CHARS + 1);
    }

    #[test]
    fn an_unknown_payload_still_has_a_message() {
        let payload: Box<dyn Any + Send> = Box::new(42u8);
        assert_eq!(payload_message(payload), "unknown panic payload");
    }
}
