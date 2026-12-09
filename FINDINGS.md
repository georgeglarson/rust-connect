# FINDINGS — OpenProject #172, LOW audit findings in plugins (+ three housekeeping items)

Base: `main` at `f7ee747`. Fourteen commits, one per item (plus one commit for the
test-only log-capture helper the log assertions need, and one for the positive
controls that keep those assertions from passing vacuously).

## What changed

**plugins-1 — sftp port.** `src/plugins/sftp/mod.rs`: the peer's `port` was read
with `as u16`, so 70000 became 4464 and the sshfs mount went to a port the phone
never offered. `handle_packet` now returns
`Err(Error::InvalidPacket("sftp port out of range: {value}"))` for a port that
does not fit; an absent port still reads as 1740.

**plugins-3, plugins-4 — digitizer.** `src/plugins/digitizer.rs`: the peer's `x`
and `y` and the session's `width` and `height` were read with `as i32`, so
`i32::MAX + 1` wrapped to `i32::MIN` and the clamp into the session bounds
turned the wrap into a plausible coordinate (or, for the dimensions, a negative
size that silently skipped the session start). Peer integers now go through
`i32::try_from`; a value that does not fit makes `handle_packet` return
`Err(Error::InvalidPacket("digitizer {field} out of range: {value}"))`.
`build_digitizer_events` now returns `Result` so the refusal can travel out of
it. An absent field still reads as absent.

**plugins-10 — connectivity.** `src/plugins/connectivity.rs`: `signalStrength`
was read with `as i32`; it now goes through `i32::try_from` and an
out-of-range value makes `handle_packet` return
`Err(Error::InvalidPacket("connectivity signalStrength out of range: {value}"))`.
An absent `signalStrength` still reads as 0.

**plugins-9 — keymap buffer.** `src/plugins/shareinputdevices/ei.rs`:
`build_xkb_state` allocated `vec![0u8; size]` from the compositor's claim before
it looked at the fd. The `File` is built first, its length is read with
`metadata()`, and a size beyond that length is refused with
`Error::Xkb { size, err: "keymap size {size} exceeds the fd's length {len}" }`
before anything is allocated.

**plugins-11 — contacts timestamp.** `src/plugins/contacts.rs`: a uid whose
timestamp field was present but not a timestamp became the same empty default
as a uid the phone never gave a timestamp for. `parse_uids_timestamps` now
warns (`contacts_timestamp_invalid`) for the present-but-unreadable case and
stays silent for the absent one; the stored default is unchanged.

**plugins-12 — share batch totals.** `src/plugins/share.rs`: a `numberOfFiles`
the peer sent that does not fit in u32 became 0 without a word.
`parse_batch_totals` now reports the rejection (`BatchTotals` grows a
`rejected` flag) and `record_batch_totals` warns once
(`share_batch_totals_invalid`) when it is set. The value still reads as 0.

**plugins-13 — notification payload info.** `src/plugins/notification.rs`: a
`payloadTransferInfo` that does not parse was dropped with `.ok()?`, so the
notification was shown without its icon and nobody could tell why. The parse
failure is now warned (`notification_payload_info_invalid`) and the icon is
still skipped.

**plugins-14 — remotecommands lock poison.** `src/plugins/remotecommands.rs`:
both state readers used `.read().ok()`, so a poisoned lock read as "this device
has no commands" — the same answer as a device that has not sent a list yet.
Both now warn (`remotecommands_lock_poisoned`) and keep the empty answer.

**plugins-15 — MPRIS metadata conversions.** `src/plugins/mpris/zbus_backend.rs`:
a metadata field the player sent that does not convert, and a property the
player would not hand over at all, both read as the default without a word.
Both now say so at debug level (`mpris_property_unreadable`) — debug, not warn,
because local players emit odd metadata routinely. An absent property stays
silent and every default is unchanged.

**plugins-g3 — portal activation id.** `src/plugins/shareinputdevices/portal.rs`:
a missing or mistyped `activation_id` (or `barrier_id`) became 0, which is the
same answer as a portal that sent 0. Both are now reported
(`portal_activation_id_invalid`, `portal_barrier_id_invalid`) and the 0 is kept.
The decoding moves into `activated_u32`, which the signal handler calls with the
session handle, so the warning can name the session.

**plugins-c6 — stale allows.** The eight item-level
`#[allow(clippy::expect_used)]` attributes listed in the brief decorated items
that hold no `expect()` call; all eight are removed. No allow is kept.

**device ids: ASCII only.** `src/protocol/crypto.rs`: `validate_device_id` used
`is_alphanumeric`, which also accepts Unicode letters, so a device id carrying
one passed validation even though `DeviceInfo.kt`'s alphabet is
`[a-zA-Z0-9_-]`. The charset check now uses `is_ascii_alphanumeric`.

**plugins-c7 — registry hook panics.** `src/plugins/registry.rs`: the packet
router catches a plugin's panic around `handle_packet`; the registry's own
fan-outs did not, so a plugin that panicked in a lifecycle hook unwound out of
`notify_connected` / `notify_disconnected` / `handle_packet` and killed the
whole dispatch. Each per-plugin hook call is now caught the same way the router
catches one: a panic is logged (`plugin_hook_panicked`, naming the plugin and
the hook) and the loop continues with the next plugin. A panicking
`on_connected` contributes no packets; a panicking `handle_packet` counts as a
failed handler. The panic-payload rendering moves to `src/utils/panic.rs` so
the router and the registry say the same thing about the same panic.

## How it was verified

PLACEHOLDER

## Critique — blunt

PLACEHOLDER
