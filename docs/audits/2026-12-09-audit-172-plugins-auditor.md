# FINDINGS — rust-connect, area: `src/plugins/` (OpenProject #172)

## What changed

Nothing. This is a read-only audit of `src/plugins/` at base `main` e61076e. No source,
test, configuration or dependency file was modified. The only file added by this change is
this `FINDINGS.md`.

Scope note: everything below is production code. Test modules (`#[cfg(test)] mod …`),
`#[cfg(test)]`-gated methods, `tests/` and `*_tests.rs` files are excluded and are not
listed anywhere in the appendix.

---

## Findings

| id | file:line | part | class | severity | what fails and what the user or phone sees | call chain / evidence (file:line each step) | smallest fix |
|---|---|---|---|---|---|---|---|
| plugins-1 | src/plugins/sftp/mod.rs:927 | C | CAST-TRUNCATES (peer input) | MEDIUM | The desktop dials the phone's SFTP server on the wrong port. A phone advertising `port: 65536` is dialled on port **0**; `port: 70000` is dialled on port **4464**; `port: 4294967296` is dialled on port **0** again. The user sees the mount fail with an sshfs error naming a port they never asked for, and if anything unrelated is listening on the truncated port the desktop mounts that instead, silently. | peer body `port` (u64) → src/plugins/sftp/mod.rs:927 `packet.body.get("port").and_then(\|v\| v.as_u64())` → src/plugins/sftp/mod.rs:931 `.unwrap_or(1740) as u16` → src/plugins/sftp/mod.rs:983-991 `SftpConnectionInfo { port, .. }` → src/plugins/sftp/mod.rs:388 `port: info.port` (MountRequest) → src/plugins/sftp/mounter.rs:206-207 `OsString::from("-p")` + `req.port.to_string()` → `sshfs -p <truncated>`. The only field validation, `validate_sshfs_fields` (src/plugins/sftp/mod.rs:795-812), checks `user` and `path` and never the port. Truncation values computed and printed in "How it was verified". | propagate with `?` — `u16::try_from(port)` and reject the credentials packet on overflow; the router logs the error with the device id (src/protocol/router.rs:143-152). |
| plugins-2 | src/plugins/sftp/mod.rs:487, 636 | B | SWALLOWED | MEDIUM | A failed unmount is thrown away and the daemon then reports the mount as gone. `cleanup_device` drops the `UnmountOutcome::Failed(stderr)` and sets the state to `MountState::Unmounted` anyway, so the UI says "unmounted" while the phone's filesystem is still mounted under `…/mounts/sftp-<device>`; the next session mounts over it. Nothing anywhere records that the unmount failed — the function's own doc comment at src/plugins/sftp/mod.rs:513-515 promises "failures are logged, not returned" and the code does not keep that promise. | src/plugins/sftp/mod.rs:479 `cleanup_device` → src/plugins/sftp/mod.rs:486 `let (outcome, leftover) = self.unmount_via_mounter_tracked(mp).await` → src/plugins/sftp/mod.rs:487 `let _ = outcome;` → src/plugins/sftp/mod.rs:507 `self.set_mount_state(device_id, MountState::Unmounted)`. src/plugins/sftp/mod.rs:298-322 `unmount_via_mounter_tracked` returns `Ok(UnmountOutcome::Failed(stderr))` without logging. src/plugins/sftp/mod.rs:633-636 is the same drop on the credential-rotation path. The failure text exists at src/plugins/sftp/mounter.rs:340 `Failed(format_truncated(&output.stderr))`. | log at warn with the error and the ids involved — `warn!(device_id, path, error = %stderr, event = "sftp_unmount_failed")` before the state is set to `Unmounted`. |
| plugins-3 | src/plugins/digitizer.rs:160, 164 | C | CAST-TRUNCATES (peer input) | MEDIUM | The pen/eraser lands at the wrong place on the tablet. The phone sends `x: 4294967296` (2³²) and the desktop emits `ABS_X = 0` — the far left edge — instead of the clamped right edge; `x: 2147483648` (2³¹) emits `ABS_X = 0` as well, because the i64→i32 cast wraps to −2147483648 and the clamp floors it at 0. The user's stroke is drawn from the wrong origin. | peer body `x`/`y` → src/plugins/digitizer.rs:157-160 `body.get("x").and_then(\|v\| v.as_i64()).map(\|v\| (v as i32).clamp(0, width - 1))` (and :161-164 for `y`) → src/plugins/digitizer.rs:304-307 `build_digitizer_events(body, session.width, session.height)` → src/plugins/digitizer.rs:221-235 `InputEvent::new(AbsoluteAxisCode::ABS_X.0, x)` → src/plugins/digitizer.rs:309 `session.device.emit(&events)`. The `DigitizerEvent` struct (src/plugins/digitizer.rs:37-40) declares `x: Option<i32>`, but the handler parses the raw body as i64, so nothing constrains the wire value. | propagate with `?` — `i32::try_from(v)` and drop the coordinate (and log at warn with the device id) rather than truncating it. |
| plugins-4 | src/plugins/digitizer.rs:282, 283, 284, 288 | C | CAST-TRUNCATES (peer input) | MEDIUM | The digitizer's virtual tablet is created with the wrong geometry. `width: 4294969216` (2³²+1920) is truncated to 1920 and accepted, so the desktop builds an `ABS_X` axis whose maximum is 1919 (src/plugins/digitizer.rs:96) while the phone believes its canvas is 4294969216 wide; every subsequent coordinate the phone sends is clamped into a 1920-pixel strip. `width: 2147483748` truncates to −100 and the session is silently not created at all (src/plugins/digitizer.rs:293). | peer body `width`/`height`/`resolutionX`/`resolutionY` → src/plugins/digitizer.rs:282-291 `.unwrap_or(0) as i32` (the `as i32` sits on lines 287 and 291) → src/plugins/digitizer.rs:293 `if width > 0 && height > 0` → src/plugins/digitizer.rs:295 `start_session(...)` → src/plugins/digitizer.rs:96 `(width - 1).clamp(0, 100000)` (the uinput `ABS_X` maximum) and :99 `resolution_x.clamp(0, 100000)`. | propagate with `?` — `i32::try_from(v)` for the four session fields and reject the session packet on overflow; the error surfaces through the router with the device id. |
| plugins-5 | src/plugins/findthisdevice.rs:265, 271 | B | SWALLOWED | MEDIUM | The phone asks the desktop to ring and the desktop stays silent. `pactl get-sink-mute` failing makes `unmute_default_sink` return `None`, which skips the unmute entirely; `pactl set-sink-mute @DEFAULT_SINK@ 0` failing leaves a muted sink muted. Either way the alarm plays into a muted default sink and the user hears nothing, and no log line says why. The phone's "find this device" simply does nothing on the desktop. | src/plugins/findthisdevice.rs:327 `let was_muted = Self::unmute_default_sink().await;` → src/plugins/findthisdevice.rs:261-265 `pactl get-sink-mute` `.ok()?` → `None`; src/plugins/findthisdevice.rs:270-275 `pactl set-sink-mute @DEFAULT_SINK@ 0` with the `Result` dropped on line 271 → src/plugins/findthisdevice.rs:329-335 the alarm is spawned regardless → the player exits successfully, so src/plugins/findthisdevice.rs:341-342 reports `true` ("played"). | log at warn with the error and the ids involved — log the `pactl` exit status and stderr at src/plugins/findthisdevice.rs:265 and :271 (the sink name is the id). |
| plugins-6 | src/plugins/findthisdevice.rs:282 | B | SWALLOWED | MEDIUM | The desktop's audio is left unmuted after the alarm. The restore `pactl set-sink-mute @DEFAULT_SINK@ 1` result is dropped, so if it fails the sink stays unmuted for the rest of the session and the user gets music they did not ask for, with no log entry and no way to tell that the restore was the thing that failed. | src/plugins/findthisdevice.rs:337-339 `if let Some(was_muted) = was_muted { Self::restore_mute(was_muted).await; }` → src/plugins/findthisdevice.rs:279-287 `pactl set-sink-mute @DEFAULT_SINK@ 1` with the `Result` dropped on line 282. | log at warn with the error and the ids involved — log the `pactl` exit status and stderr at src/plugins/findthisdevice.rs:282. |
| plugins-7 | src/plugins/pausemusic.rs:341 | B | SWALLOWED | MEDIUM | After a phone call ends, the system stays muted. The plugin mutes the sinks itself when the call starts (src/plugins/pausemusic.rs:288-295), and on hang-up it calls `set_muted(name, false)` and throws the result away. If that call fails the sink stays muted, and because the record of what we muted is deleted before the calls (src/plugins/pausemusic.rs:322-328) there is no retry and no way to know later which sink is stuck. The user has no sound until they fix it by hand. | src/plugins/pausemusic.rs:421 `self.unmute_for(device_id).await;` → src/plugins/pausemusic.rs:322-328 the `muted` record is removed → src/plugins/pausemusic.rs:340-342 `let _ = backend.set_muted(name, false).await;`. The mute side, src/plugins/pausemusic.rs:292, checks `.is_ok()` and only records what it actually muted. | log at warn with the error and the ids involved — the sink name and the device id — at src/plugins/pausemusic.rs:341. |
| plugins-8 | src/plugins/systemvolume/mod.rs:918 | B | SWALLOWED | MEDIUM | A desktop-to-desktop peer's volume sliders never appear. The "request the peer's sink list" packet is sent with the result discarded, and the device is then marked as synced (line 920), so the request is never retried for the life of the connection. Nothing is logged — although the sibling `send_packet` three lines above (src/plugins/systemvolume/mod.rs:904-911) *is* logged with `systemvolume_initial_list_failed`, so the omission looks like an oversight rather than a decision. | src/plugins/systemvolume/mod.rs:876 `sync_peers` → src/plugins/systemvolume/mod.rs:913-919 `let _ = cm.send_packet(&dev, &req).await;` → src/plugins/systemvolume/mod.rs:920 `synced.insert(dev);` (no retry: the loop skips synced devices at :888-890). | log at warn with the error and the ids involved — copy the `systemvolume_initial_list_failed` shape from src/plugins/systemvolume/mod.rs:904-911. |
| plugins-9 | src/plugins/shareinputdevices/ei.rs:982 | A | PANIC-REACHABLE (allocation) | MEDIUM | `vec![0u8; size]` asks the allocator for `size` bytes *before* any read is attempted. `size` is an unvalidated `u32` from the compositor's EIS `device_keymap` event, so a compositor that reports `size = 4294967295` makes the daemon try to allocate 4 GiB; Rust's allocation-error handler aborts the process rather than unwinding, so the daemon dies. The value is not network input — it arrives over the local EI socket the portal handed us — so the brief's "peer input" definition does not cover it, but the code path has no bound at all. | src/plugins/shareinputdevices/ei.rs:581-590 `EiEvent::DeviceAdded(device)` → `build_xkb_state(&keymap.fd, keymap.size)` → src/plugins/shareinputdevices/ei.rs:966 `fn build_xkb_state(fd: &OwnedFd, size: u32)` → src/plugins/shareinputdevices/ei.rs:982 `let mut buf = vec![0u8; size as usize];` (the read at :987 happens afterwards, so a short file is caught but a huge `size` is not). | propagate with `?` — bound `size` before the allocation (a keymap is kilobytes; a few MiB is already generous) and return the existing `Error::Xkb { size, err }` variant at src/plugins/shareinputdevices/ei.rs:255-257. |
| plugins-10 | src/plugins/connectivity.rs:89 | C | CAST-TRUNCATES (peer input) | LOW | The signal strength shown for the phone is the wrong number. `signalStrength: 4294967296` is stored as 0 and `signalStrength: 2147483648` as −2147483648. The user sees a bogus bar count in the API and the UI; nothing else consumes the value. | peer body `signalStrengths.<sub>.signalStrength` → src/plugins/connectivity.rs:89-92 `info.get("signalStrength").and_then(\|v\| v.as_i64()).unwrap_or(0) as i32` (the `as i32` is on line 92) → src/plugins/connectivity.rs:108-116 stored in `ConnectivityReport` → src/plugins/connectivity.rs:45-49 served by `get_report`. | propagate with `?` — `i32::try_from(v)` and drop the report (or store the i64) so the field is either right or absent. |
| plugins-11 | src/plugins/contacts.rs:158 | B | DEFAULT-MASKS | LOW | A contact whose timestamp the phone omitted (or sent as something other than a string/number) is stored with the **empty string** as its timestamp. Later code compares that empty string against the previously stored one to decide whether the contact changed, so a missing timestamp is indistinguishable from a real one and can cause one redundant vCard re-fetch, or none at all. | peer body `{"uids": [...], "<uid>": <timestamp>}` → src/plugins/contacts.rs:145-148 `timestamp_string` accepts only a String or a Number → src/plugins/contacts.rs:157-159 `out.insert(uid.to_string(), ts.unwrap_or_default())` → src/plugins/contacts.rs:358-366 `prev != Some(ts) \|\| !has_vcard` decides the re-fetch → src/plugins/contacts.rs:373 `state.timestamps = reported;` stores the empty string as the contact's timestamp. | keep the default but log — warn at src/plugins/contacts.rs:158 with the uid when the timestamp is missing or not a string/number, so the empty value is visible instead of silent. |
| plugins-12 | src/plugins/share.rs:50 | B | DEFAULT-MASKS | LOW | A batch-progress counter of zero is reported for a real batch. `numberOfFiles: 4294967296` (2³²) does not fit in the `u32` the wire type uses, so `u32::try_from` fails and the count becomes **0** — the same value a peer sends to mean "no files". The phone's progress event says "0 files" for a batch that is in fact enormous. | peer body `numberOfFiles` → src/plugins/share.rs:42-53 `parse_batch_totals` → src/plugins/share.rs:49-51 `number_of_files.and_then(\|n\| u32::try_from(n).ok()).unwrap_or(0)` → src/plugins/share.rs:252-279 `record_batch_totals` → src/plugins/share.rs:275-279 broadcast as `PluginEvent::ShareProgress { number_of_files, .. }`. `total_payload_size` on line 52 is a `u64` and is not truncated. | keep the default but log — warn at src/plugins/share.rs:50 with the device id and the rejected value, so "0 files" is distinguishable from "the peer sent an unrepresentable count". |
| plugins-13 | src/plugins/notification.rs:449 | B | SWALLOWED | LOW | The notification arrives but its icon never does, and nothing says why. A phone that sends a malformed `payloadTransferInfo` object has the whole icon transfer skipped; the desktop notification is posted without an icon and no log line names the parse failure. | peer body `payloadTransferInfo` → src/plugins/notification.rs:756-760 the icon hash is validated first → src/plugins/notification.rs:441-447 the payload size is checked → src/plugins/notification.rs:448-449 `serde_json::from_value(packet.payload_transfer_info.clone()?).ok()?` → the `None` reaches src/plugins/notification.rs:762 `let icon_path = match icon_hash.as_deref() { Some(hash) => self.receive_icon(device_id, hash, &packet).await, None => None };` and is never logged. | log at warn with the error and the ids involved — log the `serde_json` error, the device id and the payload hash at src/plugins/notification.rs:449. |
| plugins-14 | src/plugins/remotecommands.rs:46, 53 | B | DEFAULT-MASKS | LOW | A poisoned lock reads as "this device has no remote commands" and "this device cannot add commands". The peer's command list is written into the map at src/plugins/remotecommands.rs:168-173; if the lock is ever poisoned, both getters return the empty/negative answer instead of the real state, and the API serves that as fact. Every other plugin in this area recovers a poisoned lock with `unwrap_or_else(\|e\| e.into_inner())` — these two are the only places that do not. | src/plugins/remotecommands.rs:43-48 `get_commands` → `.read().ok()` → `None`; src/plugins/remotecommands.rs:50-56 `can_add_command` → `.read().ok()` → `false`; the peer-populated maps are written at src/plugins/remotecommands.rs:168-173. | keep the default but log — warn at src/plugins/remotecommands.rs:46 and :53 with the device id when the lock is poisoned, so "this device has no commands" is distinguishable from "the lock is poisoned". |
| plugins-15 | src/plugins/mpris/zbus_backend.rs:182, 206, 211, 212, 219, 273, 664 | B | DEFAULT-MASKS | LOW | A failing MPRIS read becomes an empty now-playing card. When the `Metadata` property read fails the whole map becomes empty, so the phone receives `title`, `artist`, `album`, `url` all empty strings and `length` of −1 — indistinguishable from "this player has no metadata". The same pattern blanks the player's identity (the display name) and the album-art lookup. The values come from the local session bus, not from the network, so the exposure is a local MPRIS app rather than a peer. | src/plugins/mpris/zbus_backend.rs:201-247 `read_state` → :206 `player.metadata().await.unwrap_or_default()` → :178-183 `meta_string` (`:181` `String::try_from(..).ok()`, `:182` `.unwrap_or_default()`) → :210-213 the artist list → :217-220 the length becomes −1 → src/plugins/mpris/mod.rs:609-635 `now_playing_answer` puts the empty fields into the body the phone receives. The identity: src/plugins/mpris/zbus_backend.rs:272-273 `root.identity().await.unwrap_or_default()`. The album art: src/plugins/mpris/zbus_backend.rs:664 `proxy.metadata().await.unwrap_or_default()`. | keep the default but log — log the D-Bus error at warn with the player's service name before falling back to the empty map, so a bus glitch is visible rather than silently blanking the card. |

Severity notes: no site in this area reached **HIGH** (a peer crashing the daemon, or wrong state
written to disk). The reason is structural: the packet router catches a panicking plugin
per handler and turns it into an `Err` instead of unwinding out of the link
(src/protocol/router.rs:120-176), and every plugin that turns peer data into a size or an
index does so through a checked conversion, a clamp, or an explicit cap. The findings above
are the residue that survives both guards.

---

## Appendix: every site

One line per site. `GUARDED` = the invariant holds for every possible peer or disk input.
`INTENDED` / `HANDLED-ELSEWHERE` / `SWALLOWED` / `DEFAULT-MASKS` = the Part B classes.
`CAST-OK` = the cast is exact or saturating for every value that can reach it.
`CAST-TRUNCATES` = the cast is lossy and the loss changes behaviour (Part C finding).
`PANIC-REACHABLE` = some input breaks the invariant.

### A1 — the panic sites listed in the brief (19, in list order)

```
src/plugins/contacts.rs:189            GUARDED  line[..colon] — colon comes from str::find(':') (line 186); ':' is one byte, so the index is a char boundary.
src/plugins/contacts.rs:199            GUARDED  line[colon+1..] — the byte after an ASCII ':' is the next char boundary.
src/plugins/mousepad.rs:490            GUARDED  c.chars().next() — c.len() == 1 (line 486) means exactly one one-byte ASCII char, so next() is Some.
src/plugins/mpris/mod.rs:424            GUARDED  parts[parts.len()-2] — guarded by parts.len() > 1 (line 423).
src/plugins/mpris/mod.rs:628            GUARDED  body["loopStatus"] = … — body is the serde_json::json! object built at line 610, so the str-key IndexMut cannot panic.
src/plugins/mpris/mod.rs:631            GUARDED  body["shuffle"] = … — same object.
src/plugins/mpris/mod.rs:634            GUARDED  body["volume"] = … — same object.
src/plugins/mpris/mod.rs:888            GUARDED  list[pos] = info.clone() — pos comes from .position() over the same Vec (lines 884-886), so pos < list.len().
src/plugins/mpris/zbus_backend.rs:470   GUARDED  seeked_stream.as_mut().expect("select precondition") — tokio::select! evaluates the `if seeked_stream.is_some()` precondition first and disables the branch when it is false (tokio-1.54.1/src/macros/select.rs:631-636 and :696-699); the expect lives in the async block body, which is never polled while the branch is disabled. Nothing else in the select! body sets seeked_stream to None (only the branch's own handler at line 487 does, after the select completes).
src/plugins/runcommand.rs:450          GUARDED  &chunk[..n.min(room)] — n <= chunk.len() (8192) by the Read contract; room = MAX_OUTPUT_SIZE.saturating_sub(buf.len()) (line 448), so n.min(room) <= 8192.
src/plugins/sendnotifications.rs:150   GUARDED  body["text"] = … — body is the serde_json::json! object built at line 140.
src/plugins/sftp/mod.rs:213            GUARDED  state.expect("matched just above") — the arm is `Some(MountState::Mounted) | Some(MountState::Mounting)`, so state is Some here.
src/plugins/sftp/mod.rs:217            GUARDED  state.expect("matched just above") — the arm is `Some(MountState::Failed(_))`.
src/plugins/sftp/mounter.rs:355         GUARDED  s[..end] — end is walked down to a char boundary (lines 351-354); 0 is always a boundary, so the loop cannot underflow.
src/plugins/share.rs:411               GUARDED  map.get(device_id).expect("inserted above") — the key was inserted on line 407 of the same map.
src/plugins/shareinputdevices/portal.rs:923  GUARDED  self.ei_fd.take().expect(…) — a one-shot take; the single production caller is src/plugins/shareinputdevices/mod.rs:1210, which moves the fd into the EI receiver.
src/plugins/shareinputdevices/portal.rs:1231 GUARDED  INPUT_CAPTURE_IFACE.try_into().expect("iface parse") — a compile-time constant valid D-Bus interface name (portal.rs:123).
src/plugins/systemvolume/backend.rs:511 GUARDED  &s[..end] — end comes from s.find('\'') (line 510); '\'' is one byte, so the index is a char boundary.
src/plugins/systemvolume/backend.rs:512 GUARDED  &s[end+1..] — the byte after an ASCII quote is the next char boundary.
```

### A2 — the additional Part A greps (duration arithmetic, capacity, length subtraction, `#[allow]`)

Three of the length-subtraction hits are the same lines as sites listed elsewhere and are
classified there only: `src/plugins/mpris/mod.rs:424` (A1) and `src/plugins/digitizer.rs:160`
and `:164` (C).

```
src/plugins/clipboard.rs:598                    GUARDED  backoff * 2 — a local Duration, capped at WATCHER_MAX_BACKOFF (30 s) by the same statement, so the multiply cannot overflow.
src/plugins/systemvolume/mod.rs:350             GUARDED  backoff * 2 — same shape, capped at MAX_BACKOFF (30 s) by the same statement.
src/plugins/mpris/zbus_backend.rs:784           GUARDED  backoff_ms * 2 — a local u64 capped at backoff_max_ms by the same statement.
src/plugins/notification/shown_memory.rs:302    GUARDED  now + DEDUPE_SHADOW_TTL — a 24 h constant added to an Instant; no overflow.
src/plugins/notification/shown_memory.rs:354    GUARDED  now + DEDUPE_SHADOW_TTL — same.
src/plugins/notification/shown_memory/persist.rs:123  GUARDED  now_unix + DEDUPE_SHADOW_TTL.as_secs() — a u64 plus an 86400 s constant.
src/plugins/notification/shown_memory/persist.rs:141  GUARDED  now_unix + entry.expires.duration_since(now).as_secs() — the added span is bounded by the 24 h TTL that set entry.expires.
src/plugins/notification/shown_memory/persist.rs:171  GUARDED  entry.expires_unix - now_unix — the disk-supplied expiry is tested `> now_unix` at line 159, so the u64 subtraction cannot underflow.
src/plugins/notification/shown_memory/persist.rs:184  GUARDED  now + Duration::from_secs(remaining) — remaining is min()-ed with the 24 h TTL at line 171.
src/plugins/shareinputdevices/portal.rs:319     GUARDED  tokio::time::Instant::now() + timeout — timeout is a caller constant (5 s at portal.rs:659, 727, 763, 1578, 1602).
src/plugins/sftp/mod.rs:643                     GUARDED  self.mount_timeout.as_secs_f64() — the safe direction (Duration to f64); the value only formats a log message.
src/plugins/runcommand.rs:400                  GUARDED  pid as libc::pid_t — a u32 child pid; Linux caps pids far below i32::MAX.
src/plugins/mousepad.rs:387                     GUARDED  Vec::with_capacity(mod_keys.len() * 2 + 2) — mod_keys is the fixed four-entry modifier set (mousepad.rs:318-331), so the capacity is at most 10.
src/plugins/shareinputdevices/ei.rs:982        PANIC-REACHABLE  vec![0u8; size] allocates `size` bytes before the read at line 987; size is an unbounded u32 from the compositor's EIS DeviceAdded event (ei.rs:581-590) — see plugins-9.
src/plugins/runcommand.rs:431                  GUARDED  Vec::with_capacity(MAX_OUTPUT_SIZE) — a 64 KiB constant.
src/plugins/notification.rs:234                GUARDED  VecDeque::with_capacity(MAX_NOTIFICATION_HISTORY) — a constant.
src/plugins/notification.rs:256                GUARDED  VecDeque::with_capacity(MAX_NOTIFICATION_HISTORY) — a constant.
src/plugins/shareinputdevices/portal.rs:287     GUARDED  HashMap::with_capacity(self.pairs.len()) — the size of a local map.
src/plugins/shareinputdevices/mod.rs:202        GUARDED  Vec::with_capacity(any_match.len()) — the size of a local vector.
src/plugins/telephony.rs:183                   GUARDED  log.len() - MAX_CALLS_PER_DEVICE — guarded by `log.len() > MAX_CALLS_PER_DEVICE` (line 182).
src/plugins/sms.rs:200                         GUARDED  thread.len() - MAX_SMS_MESSAGES_PER_THREAD — guarded at line 199.
src/plugins/notification/shown_memory.rs:447   GUARDED  entries.len() - SHADOW_CAP_PER_DEVICE — guarded by the early return at line 443.
src/plugins/contacts.rs:261                    GUARDED  total_vcard_bytes + len - old_bytes — total_vcard_bytes is the sum over the stored contacts (recomputed at contacts.rs:375) and so is >= old_bytes; the intermediate sum is bounded by max_bytes (64 MiB) plus one packet.
src/plugins/telephony.rs:84                    GUARDED  a stale `#[allow(clippy::expect_used)]`: get_calls holds no unwrap/expect (the lock is recovered with unwrap_or_else at line 86).
src/plugins/sms.rs:92                          GUARDED  a stale allow: get_threads holds no unwrap/expect.
src/plugins/sms.rs:116                         GUARDED  a stale allow: get_thread holds no unwrap/expect.
src/plugins/connectivity.rs:45                 GUARDED  a stale allow: get_report holds no unwrap/expect.
src/plugins/mpris/mod.rs:805                   GUARDED  a stale allow: get_players holds no unwrap/expect.
src/plugins/mpris/mod.rs:811                   GUARDED  a stale allow: all_players holds no unwrap/expect.
src/plugins/mpris/mod.rs:828                   GUARDED  a stale allow: handle_remote_update holds no unwrap/expect.
src/plugins/sftp/mod.rs:179                    GUARDED  a stale allow: with_connection_manager holds no unwrap/expect.
src/plugins/mousepad.rs:489                    GUARDED  the one live allow — it covers the expect at mousepad.rs:490 (see A1).
```

### B1 — the discard sites listed in the brief (52, in list order)

```
src/plugins/clipboard.rs:380               INTENDED  best-effort kill of a wl-paste child whose stdout was not piped; the spawn failure is what the caller reports (line 381).
src/plugins/clipboard.rs:403               INTENDED  best-effort kill of the watcher child on exit; the child may already be gone.
src/plugins/findthisdevice.rs:121          INTENDED  the request body is ignored upstream (findthisdeviceplugin.cpp:25); the comment says so.
src/plugins/findthisdevice.rs:271          SWALLOWED  the pactl set-sink-mute 0 result is dropped — see plugins-5.
src/plugins/findthisdevice.rs:282          SWALLOWED  the pactl set-sink-mute 1 restore result is dropped — see plugins-6.
src/plugins/mpris/zbus_backend.rs:304      INTENDED  a send on the backend event channel; it fails only when the receiver is gone at shutdown.
src/plugins/mpris/zbus_backend.rs:343      INTENDED  the same channel send.
src/plugins/mpris/zbus_backend.rs:468      INTENDED  the same channel send.
src/plugins/mpris/zbus_backend.rs:474      INTENDED  the same channel send.
src/plugins/mpris/zbus_backend.rs:749      INTENDED  the same channel send (player removals after a bus restart).
src/plugins/mpris/zbus_backend.rs:751      INTENDED  the same channel send (BackendLost).
src/plugins/notification.rs:369            INTENDED  best-effort removal of an evicted icon file.
src/plugins/notification.rs:409            INTENDED  best-effort removal of an over-cap icon file.
src/plugins/notification.rs:689            INTENDED  best-effort removal of a disconnected device's cached icons.
src/plugins/notification/shown_memory.rs:135  INTENDED  OnceLock::set fails only when the path was already set; the doc at lines 132-133 says a later call is ignored.
src/plugins/notification/shown_store.rs:95   INTENDED  best-effort removal of the temp file; the real write error is returned on line 96.
src/plugins/notification/shown_store.rs:100  INTENDED  best-effort removal of the temp file after a failed rename; the rename error is returned on line 101.
src/plugins/pausemusic.rs:341              SWALLOWED  the un-mute call result is dropped — see plugins-7.
src/plugins/pausemusic.rs:597              INTENDED  the comment at lines 594-595 says the player may already be gone — resuming is best-effort by design.
src/plugins/plugin.rs:20                   INTENDED  the default trait implementation ignores the device id.
src/plugins/plugin.rs:28                   INTENDED  the default trait implementation ignores the device id.
src/plugins/runcommand.rs:404              INTENDED  best-effort kill of the direct child after the process-group kill.
src/plugins/runcommand.rs:405              INTENDED  best-effort reap of the child.
src/plugins/screensaver_inhibit.rs:387    INTENDED  the plugin declares no packet types; the arguments are deliberately unused.
src/plugins/screensaver_inhibit.rs:452    INTENDED  best-effort SimulateUserActivity after the un-inhibit; the un-inhibit failure itself is logged at line 448.
src/plugins/sftp/mod.rs:335                INTENDED  the leftover unmount task's result is not needed; the mount lock is released on drop.
src/plugins/sftp/mod.rs:487                SWALLOWED  the unmount outcome is dropped — see plugins-2.
src/plugins/sftp/mod.rs:584                INTENDED  best-effort removal of the now-empty mount directory; the comment says so.
src/plugins/sftp/mod.rs:636                SWALLOWED  the unmount outcome is dropped — see plugins-2.
src/plugins/share.rs:570                   INTENDED  best-effort removal of a half-written staging file after the logged write error (line 569).
src/plugins/share.rs:578                   INTENDED  the same, after the logged flush error (line 577).
src/plugins/shareinputdevices/barrier.rs:156  INTENDED  the barrier id is not read by the planner; the parameter keeps the wire shape explicit (the comment says so).
src/plugins/shareinputdevices/ei.rs:452    INTENDED  a send on the wire channel; it fails only when the receiver is gone.
src/plugins/shareinputdevices/ei.rs:535    INTENDED  a send on the disconnect channel.
src/plugins/shareinputdevices/ei.rs:631    INTENDED  a send on the wire channel.
src/plugins/shareinputdevices/ei.rs:656    INTENDED  a send on the wire channel.
src/plugins/shareinputdevices/ei.rs:669    INTENDED  a send on the wire channel.
src/plugins/shareinputdevices/ei.rs:681    INTENDED  a send on the wire channel.
src/plugins/shareinputdevices/ei.rs:786    INTENDED  a send on the wire channel.
src/plugins/shareinputdevices/ei.rs:913    INTENDED  a send on the wire channel, on the queued-event replay path.
src/plugins/shareinputdevices/mod.rs:1027  INTENDED  the event device id is not needed by the re-evaluation.
src/plugins/shareinputdevices/mod.rs:1303  INTENDED  a oneshot send; the comment at lines 1297-1302 says a send after the receiver gave up is a no-op.
src/plugins/shareinputdevices/mod.rs:1304  INTENDED  the same oneshot send.
src/plugins/shareinputdevices/mod.rs:1879  INTENDED  an unused clone kept alive by the spawned structural hook.
src/plugins/shareinputdevices/mod.rs:1880  INTENDED  the same unused clone.
src/plugins/shareinputdevices/mod.rs:1881  INTENDED  the same unused clone.
src/plugins/shareinputdevices/portal.rs:873  INTENDED  dropping the shutdown sender to end the session; the portal Close call follows.
src/plugins/systemvolume/backend.rs:186    INTENDED  best-effort kill of the pactl subscribe child.
src/plugins/systemvolume/backend.rs:417    INTENDED  best-effort kill of the pactl subscribe child on EOF.
src/plugins/systemvolume/backend.rs:596    INTENDED  a send on the backend event channel.
src/plugins/systemvolume/mod.rs:340       INTENDED  the select! exit value is unused; the supervisor restarts with a backoff.
src/plugins/systemvolume/mod.rs:918       SWALLOWED  the sink-list request send result is dropped — see plugins-8.
```

### B2 — the additional Part B grep hits (64 production hits)

```
src/plugins/runcommand.rs:254                     INTENDED  serde_json::to_string of a HashMap<String, CommandEntry> cannot fail; the "{}" fallback is unreachable.
src/plugins/telephony.rs:87                      INTENDED  an empty call list is the normal state for a device that has not called.
src/plugins/pausemusic.rs:328                    INTENDED  an empty service list means "we paused nothing"; the empty case is logged at line 431.
src/plugins/pausemusic.rs:429                    INTENDED  an empty service list means "nothing to resume"; the empty case is logged at line 431.
src/plugins/sms.rs:103                           INTENDED  an empty address list for a thread with no messages.
src/plugins/sms.rs:122                           INTENDED  an empty message list for an unknown thread.
src/plugins/notification.rs:449                  SWALLOWED  a malformed peer payloadTransferInfo silently drops the icon — see plugins-13.
src/plugins/notification.rs:686                  INTENDED  an empty hash list means the device has no cached icons.
src/plugins/screensaver_inhibit.rs:433           HANDLED-ELSEWHERE  the proxy failure is logged at src/plugins/screensaver_inhibit.rs:307 ("screensaver_inhibit_failed").
src/plugins/findthisdevice.rs:265                SWALLOWED  the pactl get-sink-mute failure is dropped — see plugins-5.
src/plugins/remotecommands.rs:46                SWALLOWED  a poisoned lock reads as "no commands" — see plugins-14.
src/plugins/remotecommands.rs:53                SWALLOWED  a poisoned lock reads as "cannot add commands" — see plugins-14.
src/plugins/share.rs:50                          SWALLOWED  an unrepresentable peer file count becomes 0 — see plugins-12.
src/plugins/share.rs:397                         HANDLED-ELSEWHERE  the global-transfer permit failure is logged at src/plugins/share.rs:757-762 ("share_transfer_limit").
src/plugins/share.rs:416                         HANDLED-ELSEWHERE  the per-device permit failure is logged at the same place (src/plugins/share.rs:757-762).
src/plugins/notification/shown_store.rs:179      HANDLED-ELSEWHERE  an unset XDG_RUNTIME_DIR is warned about at src/plugins/notification/shown_store.rs:181-185 ("notification_memory_unavailable").
src/plugins/mpris/mod.rs:808                     INTENDED  an empty player list for a device that has reported none.
src/plugins/mpris/zbus_backend.rs:181            DEFAULT-MASKS  a non-string metadata value becomes "" — see plugins-15.
src/plugins/mpris/zbus_backend.rs:182            DEFAULT-MASKS  the "" that results — see plugins-15.
src/plugins/mpris/zbus_backend.rs:194            INTENDED  the doc at lines 185-187 says a string-typed trackid from a non-conforming player is tolerated.
src/plugins/mpris/zbus_backend.rs:196            INTENDED  the same tolerated non-conforming trackid.
src/plugins/mpris/zbus_backend.rs:206            DEFAULT-MASKS  a failed metadata read becomes an empty map — see plugins-15.
src/plugins/mpris/zbus_backend.rs:211            DEFAULT-MASKS  a non-list artist becomes "" — see plugins-15.
src/plugins/mpris/zbus_backend.rs:212            DEFAULT-MASKS  the "" that results — see plugins-15.
src/plugins/mpris/zbus_backend.rs:219            DEFAULT-MASKS  a mistyped length becomes "absent" (-1) — see plugins-15.
src/plugins/mpris/zbus_backend.rs:243            INTENDED  the grep hit is the COMMENT at line 243; the `.ok()` it names is at lines 245 and 246.
src/plugins/mpris/zbus_backend.rs:245            INTENDED  the comment at lines 243-244 says a player without the property reports None.
src/plugins/mpris/zbus_backend.rs:246            INTENDED  the same, for shuffle.
src/plugins/mpris/zbus_backend.rs:273            DEFAULT-MASKS  a failed identity read becomes an empty display name — see plugins-15.
src/plugins/mpris/zbus_backend.rs:565            INTENDED  an unknown display name has no state; the caller falls back to the cached state (src/plugins/mpris/mod.rs:1163-1169).
src/plugins/mpris/zbus_backend.rs:569            INTENDED  a proxy that cannot be built has no state; same fallback.
src/plugins/mpris/zbus_backend.rs:635            INTENDED  no metadata means no track id, which selects the documented seek-by-difference fallback (zbus_backend.rs:642-651).
src/plugins/mpris/zbus_backend.rs:659            INTENDED  an unknown player has no album art; upstream also returns silently (the module doc says so).
src/plugins/mpris/zbus_backend.rs:663            INTENDED  a proxy that cannot be built has no album art; same silence.
src/plugins/mpris/zbus_backend.rs:664            DEFAULT-MASKS  a failed metadata read becomes an empty map — see plugins-15.
src/plugins/mpris/zbus_backend.rs:678            INTENDED  a missing or unreadable art file means no art; the staleness check above it is what stops arbitrary file reads.
src/plugins/contacts.rs:114                      INTENDED  an empty contact list for a device that has synced none.
src/plugins/contacts.rs:158                      SWALLOWED  a missing peer timestamp becomes "" — see plugins-11.
src/plugins/shareinputdevices/portal.rs:1425     INTENDED  a portal zone_set that is not a u32 makes the staleness check skip; the portal's D-Bus types are fixed by its spec and it is a local service.
src/plugins/shareinputdevices/portal.rs:1478     INTENDED  a portal activation_id that is not a u32 falls back to 0; local, spec-fixed D-Bus value.
src/plugins/shareinputdevices/portal.rs:1482     INTENDED  a portal barrier_id that is not a u32 falls back to 0; local, spec-fixed D-Bus value.
src/plugins/shareinputdevices/portal.rs:1485     HANDLED-ELSEWHERE  a missing cursor position is warned about at src/plugins/shareinputdevices/portal.rs:1488-1491.
src/plugins/sftp/mounter.rs:89                   INTENDED  an unset PATH really does mean "no PATH"; `which` then finds nothing and the plugin reports its backend unavailable through is_backend_available.
src/plugins/mousepad.rs:334                      HANDLED-ELSEWHERE  the uinput builder failure is warned about at src/plugins/mousepad.rs:785-790 ("mousepad_uinput_unavailable").
src/plugins/mousepad.rs:337                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/mousepad.rs:350                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/mousepad.rs:352                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/mousepad.rs:496                      INTENDED  an unknown key name yields no key code and therefore no event; the peer asked for a key we do not have.
src/plugins/mousepad.rs:683                      HANDLED-ELSEWHERE  the absolute-device builder failure is warned about at src/plugins/mousepad.rs:847-854 ("mousepad_abs_uinput_unavailable").
src/plugins/mousepad.rs:694                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/mousepad.rs:699                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/mousepad.rs:704                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/mousepad.rs:706                      HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/presenter.rs:92                      HANDLED-ELSEWHERE  the uinput builder failure is warned about at src/plugins/presenter.rs:157-158.
src/plugins/presenter.rs:105                     HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/presenter.rs:111                     HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/presenter.rs:113                     HANDLED-ELSEWHERE  the same warn covers the whole builder chain.
src/plugins/notification/shown_memory/persist.rs:84  INTENDED  not an error drop: the Option is the path field of the log line and the error itself is reported on lines 85-90; on this path the path is always Some (save() returns Ok early when it is None).
src/plugins/sftp/mod.rs:960                      INTENDED  multiPaths is legitimately optional (upstream sends it only for multi-path transfers); the parsed list is stored and echoed and the mount uses `path`.
src/plugins/sftp/mod.rs:971                      INTENDED  pathNames is legitimately optional, for the same reason.
src/plugins/systemvolume/backend.rs:227          INTENDED  the doc at lines 221-223 says a missing PA daemon means "unknown default", not an error.
src/plugins/systemvolume/mod.rs:401               INTENDED  an empty sink list for a device that has reported none.
src/plugins/systemvolume/mod.rs:426               INTENDED  the default SinkState is the correct value for a sink we have not seen before.
src/plugins/systemvolume/mod.rs:765               INTENDED  local_sinks_handle() returns a FRESH lock around a snapshot (src/plugins/systemvolume/mod.rs:464-471), so it can never be poisoned and `.ok()` never fires.
```

### C — the cast sites listed in the brief (28, in list order)

```
src/plugins/clipboard.rs:593                             CAST-OK  backoff.as_millis() as u64 — a local Duration of at most 30 s.
src/plugins/connectivity.rs:89                           CAST-TRUNCATES  the peer signalStrength truncated i64->i32 — see plugins-10.
src/plugins/digitizer.rs:160                             CAST-TRUNCATES  the peer x truncated i64->i32 (plugins-3); `width - 1` itself is safe, because a session is created only when width > 0 (digitizer.rs:293).
src/plugins/digitizer.rs:164                             CAST-TRUNCATES  the peer y truncated i64->i32 (plugins-3); `height - 1` is safe for the same reason.
src/plugins/digitizer.rs:239                             CAST-OK  (pressure * 1023.0).clamp(0.0, 1023.0) as i32 — the clamp runs first, so the cast is exact for every finite peer pressure; serde_json cannot produce NaN or infinity.
src/plugins/digitizer.rs:282                             CAST-TRUNCATES  the peer width truncated i64->i32 — see plugins-4.
src/plugins/digitizer.rs:283                             CAST-TRUNCATES  the peer height truncated i64->i32 — see plugins-4.
src/plugins/digitizer.rs:284                             CAST-TRUNCATES  the peer resolutionX truncated i64->i32 — see plugins-4.
src/plugins/digitizer.rs:288                             CAST-TRUNCATES  the peer resolutionY truncated i64->i32 — see plugins-4.
src/plugins/mousepad.rs:600                               CAST-OK  the peer dx f64 -> i32; Rust's float-to-int `as` saturates, so it is defined for every input, and for every delta a peer can legitimately send it is the exact truncation upstream does (x11remoteinput.cpp:192-193).
src/plugins/mousepad.rs:601                               CAST-OK  the peer dy f64 -> i32, as above.
src/plugins/mousepad.rs:643                               CAST-OK  v.round().clamp(0.0, ABS_RANGE_MAX as f64) as i32 — the clamp bounds the value before the cast, so it is exact.
src/plugins/mpris/zbus_backend.rs:160                     CAST-OK  (volume * 100.0) as i64 — the value is the LOCAL MPRIS player's Volume property over the session bus, and the float-to-int cast saturates, so it is defined for every input.
src/plugins/mpris/zbus_backend.rs:168                     CAST-OK  the peer wire volume is clamped to 0..100 on this line before the cast, so the f64 is exact.
src/plugins/mpris/zbus_backend.rs:778                     CAST-OK  ran_for.as_millis() as u64 — a local elapsed time.
src/plugins/notification/shown_memory/persist.rs:199     CAST-OK  chrono::Utc::now().timestamp().max(0) as u64 — the max(0) makes the i64-to-u64 cast exact.
src/plugins/presenter.rs:78                              CAST-OK  total.round() as i32 — total is tested finite at line 75 and the float-to-int cast saturates; the comment at lines 67-73 records the reasoning.
src/plugins/sftp/mod.rs:927                               CAST-TRUNCATES  the peer port truncated u64->u16 — see plugins-1.
src/plugins/shareinputdevices/barrier.rs:56               CAST-OK  zone.width as i32 — the width comes from the local xdg-desktop-portal GetZones reply (portal.rs:377-382), i.e. local session-bus pixel dimensions, not a network peer and not disk.
src/plugins/shareinputdevices/barrier.rs:62               CAST-OK  zone.height as i32 — same source.
src/plugins/shareinputdevices/barrier.rs:69               CAST-OK  zone.width as i32 — same source.
src/plugins/shareinputdevices/barrier.rs:74               CAST-OK  zone.height as i32 — same source.
src/plugins/shareinputdevices/barrier.rs:169              CAST-OK  zone.width as i32 — same source.
src/plugins/shareinputdevices/barrier.rs:170              CAST-OK  zone.width as i32 — same source.
src/plugins/shareinputdevices/barrier.rs:175              CAST-OK  zone.height as i32 — same source.
src/plugins/shareinputdevices/barrier.rs:176              CAST-OK  zone.height as i32 — same source.
src/plugins/shareinputdevices/special_key.rs:64           CAST-OK  offset as i32 — offset is bounded by F_KEY_COUNT (12) on line 62, so the u32-to-i32 cast is exact.
src/plugins/systemvolume/mod.rs:345                       CAST-OK  backoff.as_millis() as u64 — a local Duration of at most 30 s.
```

---

## How it was verified

Everything below is a command that was actually run in this clone, or a source file that
was actually read. There is no "the tests cover it" claim: this audit changed no code, so
there is no failing-before/passing-after pair to show.

**1. The tree builds and the test binaries link (so every line number below is a real,
compiled line).**

```
$ cargo test --offline --no-run
   Compiling notify-rust v4.18.2
    Finished `test` profile [unoptimized + debuginfo] target(s) in 3m 49s
  Executable unittests src/lib.rs (.../target/debug/deps/rust_connect-029b5161f7cba709)
  Executable unittests src/main.rs (.../target/debug/deps/rust_connect-d57e93f46107dd92)
  Executable tests/api_integration.rs (...)
  ... (40 test executables in total)
[exited with code 0]
```

**2. The plugin unit tests pass on the audited tree** — so the code being audited is the
code that runs, not a broken tree.

```
$ cargo test --offline --lib plugins::
test plugins::screensaver_inhibit::tests::test_stale_inhibit_self_cleans_after_disconnect ... ok
test plugins::sftp::tests::handle_packet_takes_ip_from_the_live_link_not_the_packet ... ok
test plugins::sftp::tests::remount_abort_broadcasts_failed_state ... ok
test plugins::share::tests::test_resolve_transfer_info_port_only_uses_peer_addr ... ok
test plugins::sftp::tests::mount_reports_timeout_instead_of_hanging_on_dead_sshfs ... ok
test plugins::runcommand::tests::test_infinite_output_is_capped_and_killed ... ok
test plugins::runcommand::tests::test_timeout_kills_whole_process_group ... ok
test plugins::sftp::tests::startup_sweep_timeout_keeps_path_excluded_until_orphan_exits ... ok
test plugins::sftp::tests::disconnect_returns_at_timeout_on_hung_fusermount ... ok
test plugins::share::tests::test_payload_announced_but_port_never_opens ... ok
...
test result: ok. 688 passed; 0 failed; 0 ignored; 0 measured; 608 filtered out; finished in 2.56s
```

**3. The project's own clippy gate is clean on this tree** (`cargo clippy --all-targets
--all-features -- -D warnings`, the CI command at `.github/workflows/ci.yml:52`):

```
$ cargo clippy --offline --all-targets --all-features
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 2m 22s
[exited with code 0]
```

**4. The brief's 99 sites reproduced exactly**, which is what pins every line number in the
appendix. The lints the brief lists are *restriction* lints that this repository does not
enable (see the Critique), so the reproduction needs `--force-warn` — a plain `-W` is
overridden by the crate-level `#![allow(clippy::expect_used)]` at `src/lib.rs:2`, and the
inline `#[allow(clippy::cast_possible_wrap)]` at `src/plugins/shareinputdevices/special_key.rs:63`
swallows that one site.

```
$ cargo clippy --offline --lib --bins --message-format=short -- \
    --force-warn clippy::indexing_slicing --force-warn clippy::string_slice \
    --force-warn clippy::expect_used --force-warn clippy::unwrap_used \
    --force-warn clippy::let_underscore_must_use --force-warn clippy::let_underscore_untyped \
    --force-warn clippy::cast_possible_truncation --force-warn clippy::cast_possible_wrap \
    --force-warn clippy::cast_precision_loss --force-warn clippy::cast_sign_loss \
  | grep -E '^src/plugins' | sed 's/: warning:.*//' | cut -d: -f1,2 | sort -u
$ wc -l
99
```

The 99 `file:line` pairs that come back are exactly the 19 panic sites, the 52 discard
sites and the 28 cast sites the brief lists — same files, same line numbers, no extras and
none missing. Every line number cited in the appendix is therefore a line that this exact
tool run flags.

**5. Part B grep — every `.ok()` / `unwrap_or_default()` / `unwrap_or_else(|_|` in the area,
split into production and test-only.**

```
$ grep -rn '\.ok()\|unwrap_or_default()\|unwrap_or_else(|_|' src/plugins | wc -l
71
$ grep -rn '\.ok()\|unwrap_or_default()\|unwrap_or_else(|_|' src/plugins | cut -d: -f1 | sort | uniq -c | sort -rn
     19 src/plugins/mpris/zbus_backend.rs
     10 src/plugins/mousepad.rs
      5 src/plugins/share.rs
      4 src/plugins/shareinputdevices/portal.rs
      4 src/plugins/presenter.rs
      4 src/plugins/pausemusic.rs
      4 src/plugins/notification.rs
      3 src/plugins/systemvolume/mod.rs
      2 src/plugins/sms.rs
      2 src/plugins/sftp/mod.rs
      2 src/plugins/remotecommands.rs
      2 src/plugins/notification/shown_store.rs
      2 src/plugins/contacts.rs
      1 src/plugins/telephony.rs
      1 src/plugins/systemvolume/backend.rs
      1 src/plugins/sftp/mounter.rs
      1 src/plugins/screensaver_inhibit.rs
      1 src/plugins/runcommand.rs
      1 src/plugins/notification/shown_memory/persist.rs
      1 src/plugins/mpris/mod.rs
      1 src/plugins/findthisdevice.rs
```

71 hits; 7 of them are inside `#[cfg(test)]` items and are excluded
(`pausemusic.rs:240`, `pausemusic.rs:251`, `notification.rs:1007`, `notification.rs:1587`,
`notification/shown_store.rs:359`, `share.rs:1094`, `share.rs:1191`), leaving the 64
production hits listed in B2.

The `#[cfg(test)]` boundaries were established by listing every `#[cfg(...)]` attribute in
the area together with the item it guards:

```
$ for f in $(find src/plugins -name '*.rs'); do grep -n -A 3 '#\[cfg' "$f" | grep -E '(mod |fn |#\[cfg)'; done
```

which shows, per file, that e.g. `src/plugins/sftp/mod.rs` has its test module at line 1027
(so `sftp/mod.rs:960` and `:971` are production code), `src/plugins/systemvolume/mod.rs` has
its test module at 1075 (so `:401`, `:426` and `:765` are production code), and
`src/plugins/shareinputdevices/portal.rs` has only `mod release_cursor_position_tests` at
1652 (so `:1425`, `:1478`, `:1482` and `:1485` are production code).

**6. Part A pattern-5 grep — every `#[allow(clippy::unwrap_used)]` / `#[allow(clippy::expect_used)]`
in the area, and a scan for production `.unwrap()`.**

```
$ grep -rn 'allow(clippy::unwrap_used)\|allow(clippy::expect_used)' src/plugins
```

Production attributes: `telephony.rs:84`, `sms.rs:92`, `sms.rs:116`, `connectivity.rs:45`,
`mpris/mod.rs:805`, `mpris/mod.rs:811`, `mpris/mod.rs:828`, `sftp/mod.rs:179` (all stale —
none of those functions contains an `unwrap` or `expect`) and `mousepad.rs:489` (the one
live allow, covering the expect at `mousepad.rs:490`). Every other attribute in the grep
output sits inside a `#[cfg(test)]` module.

A separate scan for `.unwrap()` in production code found **none**:

```
$ for f in $(find src/plugins -name '*.rs'); do <python: list .unwrap() lines outside cfg(test) items>; done
(no output)
```

**7. Part C — a full cast scan, so the 28 listed sites are checked against every cast in the
area, not only the ones clippy named.**

```
$ grep -rn ' as i32\| as i64\| as u32\| as u64\| as usize\| as u8\| as u16\| as i16\| as f64\| as f32\| as u128\| as i128' src/plugins
```

That produced 50 hits; the 28 listed by the brief plus these extra production casts, all
read and classified: `share.rs:605` (`text.len() as u64`, a local length),
`screensaver_inhibit.rs:487/536/601/647` (a local u64 cookie counter truncated to u32),
`notification.rs:2350` (the wall clock, maxed at 0 first), `shareinputdevices/mod.rs:107`
(an enum-to-i32 `From` impl over a closed enum), `shareinputdevices/ei.rs:982`
(`size as usize`, in plugins-9), `mpris/zbus_backend.rs:273`, and `runcommand.rs:400`
(a child pid). The remaining hits are inside `#[cfg(test)]` modules.

**8. Part A patterns 1-4 — duration arithmetic, capacity sizing and length subtraction.**

```
$ grep -rn 'Duration::from_secs_f\|Duration::from_millis(\|Duration::from_nanos(\|Duration::from_micros(' src/plugins
$ grep -rn 'Instant::now() *+\|SystemTime::now() *+\|\.checked_add\|\.checked_sub\|duration_since\|+ Duration\|Duration \*\|\* Duration' src/plugins
$ grep -rn 'with_capacity\|vec!\[.*; \|reserve(' src/plugins
$ grep -rn '\.len() - \|\.len() -' src/plugins
```

There is **no** `Duration::from_secs_f64` / `from_secs_f32` anywhere in `src/plugins`; the
only `as_secs_f64` is `sftp/mod.rs:643`, which converts a Duration to f64 (the safe
direction) for a log message. The capacity hits are listed in A2; the length-subtraction
hits are listed in A2; each was read against the guard that establishes it.

**9. The one `select!` precondition I was least sure about — checked against the macro
source, not from memory.**

```
$ grep -n 'precondition\|is_true\|let mut futures' \
    $CARGO_HOME/registry/src/index.crates.io-*/tokio-1.54.1/src/macros/select.rs
28:  /// Additionally, each branch may include an optional `if` precondition. If the
29:  /// precondition returns `false`, then the branch is disabled. The provided
30:  /// `<async expression>` is still evaluated but the resulting future is never
31:  /// polled. This capability is useful when using `select!` within a loop.
35:  /// 1. Evaluate all provided `<precondition>` expressions. If the precondition
...
631:        $( if !$c {
632:            let mask: __tokio_select_util::Mask = 1 << $crate::count!( $($skip)* );
634:            disabled |= mask;
636:    )*
...
696:    if disabled & mask == mask {
697:        // The future has been disabled.
698:        continue;
```

and the doc at lines 40-41 ("If the branch is disabled, `<async expression>` is still
evaluated, but the resulting future is not polled"). That is what makes
`src/plugins/mpris/zbus_backend.rs:470` GUARDED: the `.expect` is inside the async block
body, the body only runs when the future is polled, and the branch is not polled while
`seeked_stream` is `None`.

**10. The truncation arithmetic behind plugins-1, plugins-3, plugins-4 and plugins-10,
computed rather than asserted.**

```
$ python3 - <<'EOF'
def as_i32(v):
    v &= 0xFFFFFFFF
    return v - (1<<32) if v >= (1<<31) else v
def as_u16(v):
    return v & 0xFFFF
print("sftp port 65536 -> u16:", as_u16(65536))
print("sftp port 70000 -> u16:", as_u16(70000))
print("sftp port 4294967296 -> u16:", as_u16(4294967296))
print("digitizer x 2**31 -> i32:", as_i32(2**31))
print("digitizer x 2**32 -> i32:", as_i32(2**32))
print("digitizer x 2**32+1919 -> i32:", as_i32(2**32+1919))
print("digitizer width 2**32+1920 -> i32:", as_i32(2**32+1920))
print("connectivity signalStrength 2**32 -> i32:", as_i32(2**32))
EOF
sftp port 65536 -> u16: 0
sftp port 70000 -> u16: 4464
sftp port 4294967296 -> u16: 0
digitizer x 2**31 -> i32: -2147483648
digitizer x 2**32 -> i32: 0
digitizer x 2**32+1919 -> i32: 1919
digitizer width 2**32+1920 -> i32: 1920
connectivity signalStrength 2**32 -> i32: 0
```

**11. The router's panic containment, which is why no site in this area is HIGH.**

`src/protocol/router.rs:120-176` wraps every plugin handler in
`AssertUnwindSafe(...).catch_unwind()` and turns a panic into `Err(Error::Internal(...))`,
logged as `plugin_panic`. A panic inside `handle_packet` therefore severs no link. It does
not, however, cover a panic in a task the plugin spawns itself, or a panic in a
`spawn_blocking` closure — which is why `src/plugins/shareinputdevices/ei.rs:982` (an
allocation abort, not an unwind) matters.

**12. What could not be checked here.** The daemon was not run against a live phone, a
live MPRIS bus, a live PulseAudio server or a live xdg-desktop-portal, so no finding above
was reproduced end-to-end; each is derived from the code path plus the arithmetic above.
`cargo` runs offline against the crates already in the local registry
(`$CARGO_HOME/registry/src/index.crates.io-1949cf8c6b5b557f`); every dependency of this
tree was present, so nothing had to be fetched and nothing was missing.

---

## Critique — blunt

**The brief's definition of "peer input" is the whole ballgame, and it is too narrow.**
It says peer input is anything that arrives from the network, and disk input is a file the
daemon reads back. Under that definition the local session bus, the local D-Bus portal and
the compositor's EI socket are not peer input — so the one site in this area that can
actually take the daemon down, `src/plugins/shareinputdevices/ei.rs:982`, is technically out
of scope, and I only found it because the brief also asked me to grep for `vec![_; n]`. A
real attacker does not need the network to reach that line; a hostile local compositor
process, or a bug in one, is enough. If the audit brief is going to be re-run, it needs a
third input class — "anything that crosses a process boundary this daemon does not
control" — because that is where the unvalidated numbers live. The same gap hides the
album-art path (`src/plugins/mpris/zbus_backend.rs:672-681`): the daemon will happily read
and transmit any file the local MPRIS player names as its `artUrl`, including
`file:///etc/shadow`, to a paired phone. That is a local-app trust boundary, not a peer
one, so the brief's framing quietly excludes the most interesting exfiltration route in
the area.

**The brief's Part C rule produces findings that are mostly noise.** "Finding only when
the value comes from peer or disk input and the truncated result changes behavior (a size,
index, port, timestamp, volume, coordinate)" turns every peer `f64` → `i32` into a
candidate. But Rust's float-to-int `as` saturates, so `mousepad.rs:600/601` are defined for
every possible delta and reproduce upstream's truncation exactly; the only inputs that
"change behavior" are ones no real peer sends. I filed four cast findings, and only two of
them (`sftp/mod.rs:927`, `digitizer.rs:160/164`) describe something a user could notice.
The other two are the digitizer's session geometry and the connectivity report, which are
garbage-in-garbage-out. The rule needs a "would a conforming peer ever produce this?" test
before it fires, or it will bury the real one.

**The severity ladder does not fit the area.** "MEDIUM: an action the user or phone asked
for silently does not happen" and "LOW: diagnostics only, or reachable only from local disk
the user controls" leave a hole: a *state* that is silently wrong because a local helper
call failed (the un-mute in `findthisdevice.rs`, `pausemusic.rs`) is neither. I put those
at MEDIUM because the user ends up with a silent desktop — no sound after a call, a phone
that rang into nothing — but a strict reading of the ladder would call them LOW, and
"the daemon is left in a state the user did not ask for" deserves its own rung. Meanwhile
the ladder's HIGH ("a peer can crash the daemon") is unreachable in this area for a
structural reason the brief never mentions: `src/protocol/router.rs` already catches every
plugin panic per handler. An audit brief that does not mention the containment wrapper
will keep hunting for HIGH findings that the architecture has already taken away.

**Part B's four classes do not partition the sites.** "INTENDED" is defined as "the site's
comment says why dropping the error is right, or the failure is harmless by its nature",
and "HANDLED-ELSEWHERE" as "the same failure is logged or returned on another path". A site
can be both (`pausemusic.rs:597` is commented *and* the failure is harmless), and a site
can be neither — `src/plugins/shareinputdevices/portal.rs:1478` falls back to activation
id 0 on a mistyped portal value, which is neither "documented as intended" nor "logged
elsewhere"; it is a third thing (a local, spec-fixed D-Bus value degraded to a sentinel)
that the taxonomy has no name for. I filed it as INTENDED and said so, but the honest
answer is that the brief forces a call the categories do not support.

**The site lists are a snapshot of one clippy run, and the tool that produced them is not
the project's.** The project's own clippy gate is `cargo clippy --all-targets
--all-features --locked -- -D warnings` with only `#![warn(clippy::unwrap_used)]` and
`#![allow(clippy::expect_used)]` at the crate root (`src/lib.rs:1-2`). The restriction
lints in the brief's list — `indexing_slicing`, `string_slice`, `expect_used`,
`let_underscore_must_use`, `cast_possible_truncation` — are not enabled anywhere in this
repository; I searched for a `clippy.toml`, a `[lints]` table and any `RUSTFLAGS` and found
none. So the 19 panic sites, the 52 discard sites and the 28 cast sites are the output of
an auditor's private lint configuration, not of the project's. That is fine as a starting
point, but it means the list is arbitrary in one specific way: it contains the *stale*
`#[allow(clippy::expect_used)]` attributes (eight of them sit on functions with no `expect`
in them at all) and misses the `if let Ok(...)` swallow pattern, which is the same bug
class as the `let _ =` discards and is used to drop poisoned-lock errors on the write side
at `src/plugins/remotecommands.rs:102-106` and `src/plugins/remotecommands.rs:168-173`.
Dropping a peer's whole command list because a lock was poisoned is exactly the
"state in memory is now wrong and nothing logs it" case the brief is looking for, and the
brief's grep cannot see it.

**The real defects in this area are not the ones the brief asks about.** Every one of the
fifteen findings above is a *silent* failure: a dropped `Result`, a truncated integer, an
empty string standing in for a failed read. The area's discipline — logging every degrade,
capping every peer-controlled collection, validating every filename — is otherwise good
and I could not break it. But the failures that would actually page someone are all the
same shape: the daemon cannot tell the user that something did not happen. The
`findthisdevice` alarm is the clearest: the phone says "ring my desktop", the desktop
reports success (`ring()` returns `true` because the *player* exited 0), and the user hears
nothing at all. That is a two-line fix and it is invisible to every lint the brief lists.

**What I tried to break and could not.** The `select!` precondition at
`mpris/zbus_backend.rs:470` looked like a real panic site until I read the tokio 1.54.1
macro expansion; it is not. The `clamp(0, width - 1)` in `digitizer.rs:160` looked like a
`clamp` panic when `width` is 0; it is not, because a session is only created when
`width > 0` (`digitizer.rs:293`). The `s[..end]` slice in `sftp/mounter.rs:355` looked like
an off-by-one panic; the char-boundary walk cannot underflow because 0 is always a
boundary. The `total_vcard_bytes + len - old_bytes` in `contacts.rs:261` looked like an
underflow; the accounting invariant holds because the total is recomputed after every
prune (`contacts.rs:375`). The share filename path looked like a path-traversal hole; it
is not — `sanitize_filename` rejects absolute paths and `..` and flattens to a basename
(`share.rs:313-345`), and the icon path validates both the hash and the device id
(`notification.rs:313-322`). I could not turn any of the nineteen listed panic sites into a
peer-triggered crash, and I am fairly confident that is because the code is careful, not
because the brief's site list was lucky.
