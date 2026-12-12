//! The strict barrier-`position` decoder the four shareinputdevices
//! portal fakes share.
//!
//! The portal spec declares a barrier's `position` as the struct
//! `(iiii)`. Mutter decodes it with `g_variant_get(position, "(iiii)",
//! ...)` (meta-input-capture-session.c:890) and refuses an `ai` array
//! — the shape upstream kdeconnect-kde sends
//! (inputcapturesession.cpp:230), which works on KDE only because
//! Qt's demarshaller does not check aggregate type
//! (qdbusdemarshaller.cpp:340-353).
//!
//! One copy of the rule, so the four fakes cannot drift apart.

use std::collections::HashMap;
use zbus::wire::OwnedVariant;

/// The barrier `position` decoded as the spec's `(iiii)` struct —
/// `None` when the value arrived as anything else.
///
/// The SIGNATURE is checked BEFORE the decode: zvariant's tuple
/// conversion takes the struct's fields with `remove(0)` and never
/// counts them (zvariant-5.15.1 structure.rs:331-337), so a
/// three-field struct PANICS the decode and a five-field struct
/// passes it. The signature is the fact the portal checks —
/// `g_variant_get(position, "(iiii)", ...)`
/// (meta-input-capture-session.c:890) refuses anything else.
pub(crate) fn decode_spec_position(v: &OwnedVariant) -> Option<(i32, i32, i32, i32)> {
    if v.value_signature() != "(iiii)" {
        return None;
    }
    <(i32, i32, i32, i32)>::try_from(v.clone()).ok()
}

/// The ids of the barriers whose `position` is NOT the spec's
/// `(i32, i32, i32, i32)` struct.
///
/// Mutter refuses those and reports them in `failed_barriers`; the
/// fake does the same, so the harness is a faithful oracle for
/// portal acceptance instead of an always-agreeing stub.
pub(crate) fn barriers_failed_by_position_shape(
    barriers: &[HashMap<String, OwnedVariant>],
) -> Vec<u32> {
    let mut failed = Vec::new();
    for entry in barriers {
        let position_ok = entry
            .get("position")
            .and_then(decode_spec_position)
            .is_some();
        if position_ok {
            continue;
        }
        if let Some(id) = entry
            .get("barrier_id")
            .and_then(|v| u32::try_from(v.clone()).ok())
        {
            failed.push(id);
        }
    }
    failed
}
