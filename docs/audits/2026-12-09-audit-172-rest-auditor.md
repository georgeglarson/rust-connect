# FINDINGS — read-only audit, area `rest` (OpenProject #172)

Base commit: `e61076e` (`notification: remember shown notifications across restarts; post without DISPLAY (#88)`).
Scope audited: everything under `src/` except `src/protocol/` and `src/plugins/` —
`src/api/`, `src/services/`, `src/cli/`, `src/device/`, `src/config/`, `src/utils/`,
`src/app.rs`, `src/bootstrap.rs`, `src/daemon.rs`, `src/main.rs`, `src/lib.rs`.

## What changed

**Nothing.** This is a read-only audit: no source file, test file, or config file in this
repository was modified. The only file written is this `FINDINGS.md`.

The live reproduction (section 5 of "How it was verified") ran the daemon built from this
tree against a scratch data directory and a scratch Rust file, both under `/tmp`, outside
this clone; the repository tree itself is untouched apart from this file.

No product strings were added or changed (an audit produces no customer-facing text), so
there is no `TODO-COPY` placeholder anywhere in the tree.

Build and tooling ran fully offline against the crates already present in the local cargo
home (`CARGO_NET_OFFLINE=true`); nothing was fetched, and no crate, git dependency, or
toolchain was missing. `cargo`, `clippy`, and the test runner are all present and were
used.

---

## Findings

| id | file:line | part | class | severity | what fails and what the user or phone sees | call chain / evidence (file:line each step) | smallest fix |
|---|---|---|---|---|---|---|---|
| rest-1 | src/api/handlers/plugins/notification.rs:98 | A | PANIC-REACHABLE | HIGH | `GET /api/v1/notifications?page=18446744073709551615&limit=18446744073709551615` multiplies two peer-supplied query integers with no overflow check. In an overflow-checked build (the default for `cargo build`/`cargo test`, and any build with `overflow-checks = true`) the handler task panics with "attempt to multiply with overflow"; the HTTP connection is reset and the client gets no response body at all. In a release build the product wraps to `2`, so the endpoint answers `200` with the *third* page of notifications while echoing the huge `page`/`limit` back — the caller cannot tell the page it got is not the page it asked for. | router.rs:252 (`GET /api/v1/notifications`) → notification.rs:88 `Pagination::from_query(&params)` → types.rs:242-243 (`.parse().ok()` on the raw query string) → types.rs:247-253 (`page()`/`limit()`, defaults 1/50) → notification.rs:98 `let start = (page.saturating_sub(1)) * limit;` → notification.rs:100 `.skip(start).take(limit)` | None of the three shapes the brief names for swallowed errors applies to a panic site; the smallest fix is to make the multiplication saturating (`saturating_mul`) and clamp `page`/`limit` to `total` before slicing, exactly as `src/api/handlers/device.rs:62-63` already does for the sibling list endpoint. |
| rest-2 | src/api/handlers/plugins/sms.rs:78 | A | PANIC-REACHABLE | HIGH | Same defect on the SMS-threads list: `GET /api/v1/devices/{device_id}/sms/threads?page=18446744073709551615&limit=18446744073709551615` panics the handler task in an overflow-checked build (connection reset, no body) and wraps to a wrong `skip` offset in a release build. The multiplication happens whatever the list contains, so it fires even for a device with no threads at all — i.e. on any syntactically valid device id, paired or not. | router.rs:103 (`GET /api/v1/devices/:device_id/sms/threads`) → sms.rs:70-74 (`params.get("page"/"limit").and_then(|s| s.parse().ok())`, `usize`) → sms.rs:78 `let start = (page.saturating_sub(1)) * limit;` → sms.rs:80 `.skip(start).take(limit)` | Same as rest-1: `saturating_mul` plus a clamp to `total` before slicing. The endpoint does not use the shared `Pagination` type (`src/api/types.rs:228-254`) that the notifications endpoint uses, which is why the two drifted. |
| rest-3 | src/device/registry.rs:219 (same defect at 237, 306, 428) | B | SWALLOWED | HIGH | Every mutating registry call (`upsert_device`, `add`, `remove`, `prune_stale_devices`) persists `devices.json` and throws the result away. If the write fails (the data dir unwritable, the disk full, a transient I/O error, a read-only remount) the in-memory registry keeps the change and the file on disk keeps the old snapshot — and *nothing anywhere says so*. The daemon keeps reporting success to its callers. The user sees: after a restart, a device that was added or paired has vanished from `rust-connect devices` (its name/type/capabilities are gone until the phone re-announces), or a device that was removed is still on disk; the log shows no error, ever. | registry.rs:219 (`upsert_device` → `self.save_to_disk().await.ok()`) / 237 (`add`) / 306 (`remove`) / 428 (`prune_stale_devices`, reached from bootstrap.rs:248) → registry.rs:330-370 `save_to_disk()` can fail at 361 (`create_dir_all`), 365 (`fs::write`), 366 (`fs::rename`) → the `Err` is dropped at each call site. The write is on the peer-driven path: every discovery datagram reaches service_manager.rs:405 `upsert_device` → registry.rs:219. Contrast the two sibling stores, which both log: bootstrap.rs:230 logs a registry *load* failure, service_manager.rs:95-97 logs the shutdown-time save, and protocol/pairing/mod.rs:699-701 logs the pairing store's own save failure — the registry is the only persistent store that fails silently. | Keep the default but log: log at warn with the error and the device id when `save_to_disk` fails, instead of `.ok()`. (Propagating with `?` would be wrong here — a disk hiccup must not fail the in-memory registry mutation the daemon has already applied.) |
| rest-4 | src/api/handlers/device.rs:339 (same defect at 479) | B | SWALLOWED | MEDIUM | `unpair_device` and `delete_device` drop the result of `connection_manager.disconnect(&device_id, gen)`. `disconnect` returns `Ok(false)` — "a newer generation owns this link" — when a same-cert redial replaced the connection between `get_generation` and `disconnect`. The handler ignores that signal, so the *live replacement link survives*: the daemon answers `200` with `data.status = "unpaired"` (or `data.removed = true`) while the device's TCP/TLS socket and packet loop are still up and the device is still listed as connected. The user sees: an unpaired/removed phone that the daemon still shows as connected, with no mention of the surviving link. | device.rs:337 `get_generation` → device.rs:339 `let _ = disconnect(...).await` → protocol/connection/mod.rs:889-898 returns `Ok(false)` when `handle.generation != generation` (the redial won) → the live connection is left untouched. The sibling handler `disconnect_device` honours the same signal at device.rs:621 (`if let Ok(true) = ...`), so the codebase already knows the value matters; the unpair/delete paths do not. | Log at warn with the device id and the two generations: the discarded value is `Ok(false)`, not an `Err`, so there is no error to propagate — matching the `if let Ok(true)` guard the sibling handler already uses is what "propagate with `?`" would mean here in spirit. |
| rest-5 | src/api/handlers/plugins/clipboard.rs:107 | B | SWALLOWED | MEDIUM | The clipboard-set handler throws away the outcome of the local state update and always answers `{"sent": true, "devices": N, "failed": 0}`. The plugin only stores the new content when `now > state.timestamp` (or the content is still empty). `state.timestamp` is set from a *peer's* `kdeconnect.clipboard.connect` timestamp, so one phone that advertises a timestamp in the future permanently blocks every later local set. The user sees: `POST /api/v1/clipboard` reports success, the phones receive the text, but the daemon's own clipboard still holds the old value — `rust-connect clipboard get` returns the phone's content, and no log line mentions the drop. | clipboard.rs:107-110 `update_content(None, content.to_string(), None)` → plugins/clipboard.rs:905-916 (`ts > state.timestamp || state.content.is_none()`, else `return` without storing) → the gate's baseline is written from the peer at plugins/clipboard.rs:691-704 `apply_remote_connect` (`state.timestamp = timestamp`, the packet's own timestamp). The handler's own response at clipboard.rs:112-117 reports `failed: 0` because the *packet* send is what it counts; the local store is not part of the response. | Log at warn with the error and the ids involved: the plugin's store can report "rejected as stale" and the handler can log it (with the device id that set the baseline) instead of discarding it. (This site is outside the brief's `.ok()`/`unwrap_or_default` grep because the plugin returns `()`, not a `Result` — the outcome, not an error value, is what is dropped.) |
| rest-6 | src/config/settings.rs:141 (same shape at 214; see also 140, 213, 143) | B | DEFAULT-MASKS | MEDIUM | The persisted API key is read back with `if let Ok(...)`; a read failure is dropped with no log and is indistinguishable from "there is no key file". The code then generates a fresh UUID and **overwrites** the file (`persist_api_key` truncates it). The user sees: every REST client that stored the old key — the CLI, the web UI, any agent — starts getting `401 Unauthorized`, the daemon logs nothing about the rotation, and the only way to find the new key is to read `<data_dir>/api_key` by hand. A truncated or non-UTF-8 key file (a partial write, a stray byte) is enough to trigger it; so is a transient read error. | settings.rs:139-141 (`key_path.exists()` then `if let Ok(key_content) = std::fs::read_to_string(&key_path)`) → the `Err` arm is skipped → settings.rs:150-154 (a new UUID is generated and persisted) → settings.rs:174-181 (`persist_api_key` truncates and rewrites the file at 0600). The same shape is at settings.rs:213-219 in `load_from_file`, where the read failure leaves `api_keys` empty and bootstrap.rs:87 re-enters the same path. `Path::exists()` at 140/213 maps a metadata error to "absent" (same silent rotation). The persist failure at 151-153 *is* logged, so the write path is covered and the read path is not. | Log at warn with the error and the path involved: replace the `if let Ok(...)` with a `match` that logs the read error before falling through to regeneration. (Propagating with `?` would change the boot contract for a daemon that must still start; "keep the default but log" is the honest shape here.) |
| rest-7 | src/cli/mod.rs:331 (same family at 356, 427, 434, 447) | B | DEFAULT-MASKS | MEDIUM | The CLI parses the daemon's device list with `unwrap_or_default()`, so a response whose `devices` key is missing or is not an array becomes an **empty list** — exactly what "the daemon has no devices" looks like. `rust-connect devices` prints "No devices known.", `rust-connect status` prints "Devices: 0 known", and `rust-connect pair <id>` fails with "no device matches '<id>'", which points at the wrong cause entirely. The user sees: an empty device list, or a "no device matches" usage error, when the daemon is holding devices and merely answered with an unexpected shape (a version-skewed daemon, a proxy, a truncated body). | cli/mod.rs:320-340 `fetch_all_devices` → 327-331 `data.get("devices").and_then(as_array).cloned().unwrap_or_default()` → 332 `total` also falls back to 0 → 335 the loop exits (`all.len() >= total`) → 336 `{"devices": [], "total": 0}` → cli/mod.rs:423-427 (`cmd_devices` prints the empty table) and cli/mod.rs:345-357 (`resolve_device_id` → `match_device_id` → "no device matches", cli/mod.rs:373-375). The per-field masks at 434 (id) and 447 (name) turn a missing field into an empty cell in the rendered table. | Propagate with `?`: treat "no `devices` array in the daemon's reply" as `CliError::Api` (the envelope helper at cli/mod.rs:302-306 already knows how to unwrap an envelope and already returns an error for malformed JSON) instead of an empty list. |
| rest-8 | src/bootstrap.rs:39 | B | DEFAULT-MASKS | MEDIUM | The explicit `--config` path is probed with `Path::exists()`, which maps *any* metadata error to "not found". An operator whose config file exists but cannot be stat'ed (permissions on the parent directory, a stale network mount, an unreadable home on a locked session) gets the warn "Config file not found, using defaults" — a message that is factually wrong — and the daemon boots with **defaults**: a different `api_port`, a different `device_name`, no `api_keys`, so a freshly generated API key. Every client configured against the real port starts failing to connect and then 401s. The default-path branch one function away gets this right (it uses `try_exists()` and logs the real error), so the two branches disagree about the same failure. | bootstrap.rs:39 `path_buf.exists()` → bootstrap.rs:90-96 `EffectiveConfig::Missing` → warn "Config file not found, using defaults" → bootstrap.rs:98-120 the settings stay at `AppSettings::default()` (settings.rs:78-103) → bootstrap.rs:87/126 `ensure_api_key` mints a new key. Contrast bootstrap.rs:45-59, where the default path uses `try_exists()` and logs the metadata error at 52-57. | Log at warn with the error and the path involved: use `try_exists()` on the explicit path exactly as the default path does, so a metadata error is reported as "unreadable" rather than "not found", and the operator sees the real reason. |
| rest-9 | src/services/service_manager.rs:82 (same shape at 84, 86, 87, 89, 92) | B | SWALLOWED | MEDIUM | `stop_services` joins the six service tasks through `tokio::time::timeout` and drops the whole result. That result carries two things: whether the join timed out, and the `JoinError` — which holds the **panic payload** of a task that died. A service task that panics (the discovery listener, the mDNS task, the network-change reactor, the broadcast fallback, the TCP listener, the API server) is therefore invisible for the rest of the daemon's life: nothing polls those handles, so the daemon keeps running with a dead half and logs nothing; at shutdown the panic payload is dropped too and the daemon prints "Daemon stopped successfully". The user sees: the daemon quietly stops discovering phones, or stops accepting connections, or the API stops answering — with an empty log and a "clean" shutdown. | service_manager.rs:82/84/86/87/89/92 `let _ = tokio::time::timeout(timeout, handle).await` — the discarded value is `Result<Result<T, JoinError>, Elapsed>`; the handles are created at service_manager.rs:116 (discovery), 151 (mDNS), 191-197 (network reactor), 207-213 (fallback), 422 (TCP listener), 466 (API server) and are never awaited anywhere else. The task bodies themselves only log `Err` *returns* (service_manager.rs:163-167, 424-426, 471-479); a panic is not an `Err` and never reaches a log line. | Log at warn with the error and the ids involved: at each join, log the `JoinError` (and the elapsed timeout) instead of dropping it. A `JoinError` at shutdown is the only place a crashed service task can still be seen. |
| rest-10 | src/cli/mod.rs:764 (same family at 730, 754) | B | DEFAULT-MASKS | LOW | The clipboard-set reply's device count falls back to `0`, so the CLI prints "Clipboard sent to 0 device(s)." when the daemon's reply carried no `devices` field — the user reads "nothing was sent" for a set that may have gone to every paired phone. The share command falls back to the **local** file's size, so it prints "Sent doc.pdf (12345 bytes)" using a number the daemon never sent. The clipboard GET prints an empty line when the reply has no `content`. | cli/mod.rs:762-767 (`envelope_data(&body).ok().and_then(|d| d.get("devices").and_then(as_u64)).unwrap_or(0)`) → the printed count at 767; cli/mod.rs:728-733 (`... .unwrap_or(metadata.len())`, the local `fs::metadata` size from cli/mod.rs:690) → the printed size at 733; cli/mod.rs:750-755 (`.unwrap_or_default()` on `content`) → the printed clipboard at 755. All three read a body the daemon's own handlers shape (`ClipboardSetResponse`, `ShareFileSentResponse`). | Keep the default but log: keep the fallback so the command still prints something, and print the raw daemon body to stderr when the expected key is missing, so the number on screen is at least traceable. |
| rest-11 | src/api/handlers/device.rs:667 (same shape at 668) | B | DEFAULT-MASKS | LOW | `GET /api/v1/devices/{id}/state` answers `200 {"state": null, "state_since": null}` for a device id that is **not in the registry at all** — "no such device" is masked as "no state recorded". A client cannot tell the two apart. The endpoint's own doc comment is also wrong about the meaning: `get_state` returns `Err` only for "not in the registry" (`lifecycle.rs:96-99` → `registry.get` → `DeviceNotFound`), so a device that *is* known but has never transitioned still reports its real state (`Discovered`); `null` therefore means "unknown device", not "never transitioned". The user (or an agent driving the API) sees a successful-looking empty answer for a device that does not exist. | device.rs:667 `get_state(&device_id).await.ok()` → lifecycle.rs:96-99 → registry.rs:242-248 (`Err(DeviceNotFound)`) → the `Err` is dropped → device.rs:670-674 renders `state: None`; the doc at device.rs:636-645 promises the null shape for "a device that never recorded a transition", which the code never produces. | Keep the default but log: log at warn with the error and the device id when the lookup misses, so "unknown device" stops being indistinguishable from "no state" in the daemon's own diagnostics, and correct the doc comment on the response shape. |

**Part C (numeric casts): no findings.** All four listed cast sites are `CAST-OK`; see the
appendix.

---

## Appendix: every site

One line per site: `file:line  CLASS  reason`. Listed sites and grep hits each appear
exactly once. Sections A–E are the sites the brief lists (panic sites, discard sites, cast
sites) and the production grep hits; section F is the extra sites the same searches turned
up while reading the call chains.

### A. The 15 listed panic sites

    src/api/handlers/device.rs:65                GUARDED   start/end are clamped to total by the saturating min at 62-63 and total == devices.len() (58); the slice is empty or in range
    src/api/handlers/plugins/volume.rs:63        GUARDED   packet_body is always the json! object built at 58-60; serde_json 1.0.157 inserts a missing key and panics only on a non-object base (value/index.rs:105-113)
    src/api/handlers/plugins/volume.rs:67        GUARDED   same invariant as the line above
    src/api/sse.rs:328                           GUARDED   Response::builder() with a literal status and three static header values; the builder fails only on an invalid header value, and all three are ASCII literals (327-333)
    src/cli/mod.rs:372                           GUARDED   matches[0] is reached only in the `1 =>` arm, whose match condition is matches.len() == 1 (371)
    src/cli/output.rs:24                         GUARDED   bytes.len() >= 16 is checked at 23, so byte 4 exists
    src/cli/output.rs:25                         GUARDED   same check at 23 (byte 7)
    src/cli/output.rs:26                         GUARDED   same check at 23 (byte 10); a multi-byte character there simply fails the comparison
    src/cli/output.rs:27                         GUARDED   same check at 23 (byte 13)
    src/cli/output.rs:33                         GUARDED   chars.len() == 16 is checked at 32, so index 10 exists
    src/cli/output.rs:85                         GUARDED   i comes from enumerate over the 5-element headers array (66, 84) and widths is [usize; 5] (83)
    src/cli/output.rs:87                         GUARDED   same i (0..5) and cells is Vec<[String; 5]> (67)
    src/cli/output.rs:121                        GUARDED   cut is walked down to a char boundary (118-120) and value.len() > max (114) keeps cut < value.len()
    src/daemon.rs:146                            GUARDED   creating a SIGTERM handler fails only if the OS refuses a signal fd; no peer or disk input reaches it
    src/main.rs:36                               GUARDED   the report is on the #[tokio::main] expansion's runtime-builder unwrap (attribute at 10); it fails only if the runtime cannot be built (thread/FD exhaustion), never from peer input

### B. Extra panic-pattern hits (the searches the brief asked for, patterns 1-5)

    src/api/handlers/plugins/notification.rs:98   PANIC-REACHABLE  (page-1) * limit over two peer-supplied query integers; overflows u64 (see rest-1)
    src/api/handlers/plugins/sms.rs:78            PANIC-REACHABLE  same unchecked multiplication over peer-supplied query integers (see rest-2)
    src/device/events.rs:22                       GUARDED   broadcast::channel(capacity) panics on 0 or a huge capacity; the two production callers pass the literal 256 (app.rs:69, app.rs:99)
    src/services/broadcast_fallback.rs:108        GUARDED   current_interval * 2 where current_interval <= FALLBACK_MAX_INTERVAL (300 s, :45), so the product is <= 600 s
    src/services/connection_orchestrator.rs:27    GUARDED   delay * 2 where delay <= cap (30 s, the only production caller), so the product is <= 60 s
    src/app.rs:224                                GUARDED   Instant::now() + LINK_WAIT, a 2 s const (:197)
    src/cli/mod.rs:618                            GUARDED   Instant::now() + PAIR_TIMEOUT, a 35 s const (:29)
    src/api/sse.rs:262                            GUARDED   tokio::time::Instant::now() + KEEPALIVE_INTERVAL, a 15 s const (:28)
    src/services/service_manager.rs:859           GUARDED   Instant::now() + a 2 s literal
    src/services/service_manager.rs:899           GUARDED   Instant::now() + a 2 s literal
    src/services/network_watcher.rs:235           GUARDED   Instant::duration_since panics only if the argument is later than self; both are CLOCK_MONOTONIC instants read in order
    src/api/handlers/device.rs:64                 GUARDED   Vec::with_capacity(end - start) with end - start <= total == devices.len() (58, 63)
    src/api/handlers/device.rs:709                GUARDED   Vec::with_capacity(device_ids.len()) — the daemon's own connected-device list length
    src/cli/mod.rs:429                            GUARDED   Vec::with_capacity(devices.len()) — the length of the array just parsed out of the daemon's reply
    src/cli/client.rs:168                         GUARDED   String::with_capacity(value.len()) — the exact byte length of a local CLI argument
    src/device/registry.rs:166                    GUARDED   unpaired.len() - MAX_UNPAIRED_DEVICES + 1 is only reached after the `unpaired.len() < MAX_UNPAIRED_DEVICES` early return at 162
    src/daemon.rs:145                             GUARDED   the #[allow(clippy::expect_used)] that covers the SIGTERM expect at 146-147 (no peer or disk input reaches it)
    src/api/sse.rs:327                            GUARDED   the #[allow(clippy::expect_used)] that covers the response-builder expect at 334 (static header values only)
    src/lib.rs:2                                  GUARDED   crate-level #![allow(clippy::expect_used)]; the only expects it covers in this area are daemon.rs:147 and sse.rs:334, both guarded
    src/main.rs:2                                 GUARDED   crate-level #![allow(clippy::expect_used)] in the binary; the only expect it covers is main.rs:36 (the runtime builder)

### C. The 19 listed discard sites

    src/api/handlers/device.rs:204                INTENDED   reject_pairing's only Err is NoPendingPairRequest (protocol/pairing/mod.rs:672); a request was pending (checked at 183), so the Err is effectively unreachable
    src/api/handlers/device.rs:229                INTENDED   same call; after the failed pair:true send the only Err is "no pending request", i.e. exactly the state being cleared
    src/api/handlers/device.rs:339                SWALLOWED  the Ok(false) from disconnect ("a newer generation owns this link") is dropped, so a redial survives the unpair (see rest-4)
    src/api/handlers/device.rs:479                SWALLOWED  the same Ok(false) is dropped in delete_device (see rest-4)
    src/api/handlers/device.rs:483                INTENDED   unpair's only Err is DeviceNotPaired (protocol/pairing/mod.rs:721); the save failure inside unpair is logged at protocol/pairing/mod.rs:699-701
    src/api/handlers/device.rs:484                INTENDED   registry.remove's only Err is DeviceNotFound (registry.rs:300); the devices.json write it performs is discarded inside the registry (registry.rs:306) — see rest-3
    src/services/connection_orchestrator.rs:58    INTENDED   ensure_and_transition's only reachable Err is DeviceNotFound (the record was deleted concurrently); every state can reach Connected (device/types.rs:39-61), so InvalidStateTransition is unreachable
    src/services/connection_orchestrator.rs:414   HANDLED-ELSEWHERE  the packet loop logs its own exit reason (protocol/connection_loop.rs:397 device_disconnected, :438 connection_loop_shutdown, :463 idle_timeout); only the Shutdown/Disconnected discriminator is lost
    src/services/network_watcher.rs:158          INTENDED   a send on an unbounded channel whose receiver is gone once the debouncer has returned (shutdown)
    src/services/network_watcher.rs:247          INTENDED   same channel-shutdown case
    src/services/network_watcher.rs:271          INTENDED   same channel-shutdown case
    src/services/network_watcher.rs:278          INTENDED   same channel-shutdown case
    src/services/service_manager.rs:82            SWALLOWED  the join error (a service task's panic payload) and the 5 s timeout are both dropped (see rest-9)
    src/services/service_manager.rs:84            SWALLOWED  same (mDNS task)
    src/services/service_manager.rs:86            SWALLOWED  same (network-change reactor)
    src/services/service_manager.rs:87            SWALLOWED  same (broadcast fallback)
    src/services/service_manager.rs:89            SWALLOWED  same (TCP listener)
    src/services/service_manager.rs:92            SWALLOWED  same (API server)
    src/utils/logging.rs:123                      INTENDED   the second subscriber registration; the primary one already owns the global-default slot, so try_init fails with "already set" and the extra stdout layer is redundant (the layer installed at 179-201 already writes to stdout)

### D. The 31 production grep hits (`.ok()` / `unwrap_or_default()` / `unwrap_or_else(|_|`)

    src/utils/logging.rs:60                       INTENDED   a malformed RUST_LOG falls back to the configured default level
    src/utils/logging.rs:87                       INTENDED   no journald socket -> the sink choice at 89 falls back to stdout
    src/utils/logging.rs:144                      INTENDED   same fallback as line 60
    src/utils/logging.rs:152                      INTENDED   a log-dir creation failure degrades to stdout-only logging; the appender build at 160 then fails and the None arms handle it (diagnostics only)
    src/utils/logging.rs:160                      INTENDED   the file-appender build failure is handled explicitly by the match arms (174-201, 214-241): stdout-only
    src/config/settings.rs:122                    INTENDED   no hostname -> the default device name (settings.rs:11, 86)
    src/api/sse.rs:180                            INTENDED   the event enums are flat (strings, ints, bools) apart from one serde_json::Value field, whose maps always have string keys and whose non-finite floats serialize as Null; to_value cannot fail here, and a hypothetical failure would drop one frame
    src/api/sse.rs:188                            INTENDED   serializing an already-serialized Value cannot fail
    src/api/types.rs:153                          INTENDED   outside a request context -> a fresh request id
    src/api/types.rs:242                          INTENDED   a malformed page falls back to the default (the documented lenient parse, types.rs:219-225)
    src/api/types.rs:243                          INTENDED   same for limit
    src/api/router.rs:52                          INTENDED   an unparseable origin is dropped from the CORS allow-list (deny by default)
    src/device/lifecycle.rs:110                   INTENDED   the only Err is DeviceNotFound (the record was already gone)
    src/cli/mod.rs:262                            HANDLED-ELSEWHERE  the caller turns a missing key file into a usage error that names the file (cli/mod.rs:234-241)
    src/cli/mod.rs:331                            DEFAULT-MASKS  a malformed daemon reply becomes an empty device list (see rest-7)
    src/cli/mod.rs:356                            DEFAULT-MASKS  the same empty list becomes "no device matches" in resolve_device_id (see rest-7)
    src/cli/mod.rs:427                            DEFAULT-MASKS  the same empty list becomes "No devices known." (see rest-7)
    src/cli/mod.rs:434                            DEFAULT-MASKS  a device row with no id renders an empty ID cell (see rest-7)
    src/cli/mod.rs:447                            DEFAULT-MASKS  a device row with no name renders an empty NAME cell (see rest-7)
    src/cli/mod.rs:730                            DEFAULT-MASKS  the reported send size falls back to the local file size (see rest-10)
    src/cli/mod.rs:754                            DEFAULT-MASKS  a missing clipboard content prints as an empty line (see rest-10)
    src/cli/mod.rs:764                            DEFAULT-MASKS  a missing device count prints as "sent to 0 device(s)" (see rest-10)
    src/device/registry.rs:219                    SWALLOWED  the devices.json write failure is dropped (see rest-3)
    src/device/registry.rs:237                    SWALLOWED  the devices.json write failure is dropped (see rest-3)
    src/device/registry.rs:306                    SWALLOWED  the devices.json write failure is dropped (see rest-3)
    src/device/registry.rs:428                    SWALLOWED  the devices.json write failure is dropped (see rest-3)
    src/api/middleware.rs:150                     INTENDED   a non-UTF-8 header value is treated as "no key" -> 401 (fail closed)
    src/api/middleware.rs:214                     INTENDED   the request id is a UUID string, always a valid header value; the fallback is unreachable
    src/api/handlers/device.rs:667                DEFAULT-MASKS  "no such device" is masked as "no state recorded" (see rest-11)
    src/api/handlers/device.rs:668                DEFAULT-MASKS  the same mask for state_since (see rest-11)
    src/api/handlers/share.rs:283                 INTENDED   a non-UTF-8 Content-Type is treated as "not multipart" -> the raw-body path

### E. The 4 listed cast sites

    src/cli/mod.rs:332                            CAST-OK   the value is the daemon's own "total" device count from the JSON reply; u64 -> usize truncates only on a 32-bit target holding more than 4e9 devices
    src/services/connection_orchestrator.rs:29    CAST-OK   the value is the locally computed backoff (<= 30 s -> <= 30000 ms); u128 -> u64 cannot truncate
    src/services/network_watcher.rs:198           CAST-OK   the value is the OS's CLOCK_BOOTTIME seconds from clock_gettime; `.max(0)` has already removed the sign
    src/services/network_watcher.rs:199           CAST-OK   the value is the OS's tv_nsec (0..1e9); i64 -> u32 cannot truncate and cannot flip a sign

### F. Extra sites found while reading the call chains (outside the brief's grep)

    src/config/settings.rs:140                    DEFAULT-MASKS  Path::exists() maps a metadata error to "no key file", feeding the silent rotation at 141
    src/config/settings.rs:141                    SWALLOWED  the api_key read failure is dropped with no log -> a silent key rotation (see rest-6)
    src/config/settings.rs:143                    DEFAULT-MASKS  a key file that does not hold a UUID is silently rotated and overwritten
    src/config/settings.rs:213                    DEFAULT-MASKS  the same Path::exists() hazard on the config-file path
    src/config/settings.rs:214                    SWALLOWED  the api_key read failure is dropped with no log (see rest-6)
    src/bootstrap.rs:39                           DEFAULT-MASKS  Path::exists() maps a metadata error to "not found" -> the daemon boots with defaults (see rest-8)
    src/api/handlers/plugins/clipboard.rs:107     SWALLOWED  the local clipboard store's outcome is discarded and the reply reports success (see rest-5)
    src/api/handlers/plugins/remotecommands.rs:70  INTENDED   None means "the phone advertised no commands" (the normal case for a connected device); the poisoned-lock case is masked but unreachable in practice
    src/api/handlers/plugins/sms.rs:70            DEFAULT-MASKS  a malformed page falls back to 1 — the same lenient policy as Pagination, but duplicated inline and unlogged
    src/api/handlers/plugins/sms.rs:73            DEFAULT-MASKS  a malformed limit falls back to 50
    src/services/service_manager.rs:267           INTENDED   deliberate poison-tolerant lock recovery (the same idiom in protocol/connection/mod.rs); the value read is still valid
    src/cli/client.rs:140                         DEFAULT-MASKS  an oversized (>10 MiB) or unreadable response body is reported as CliError::Unreachable ("daemon unreachable", exit 2) although the daemon answered; the message text says "failed reading response", the exit class does not
    src/device/events.rs:35                       INTENDED   a broadcast send with no subscribers is the normal idle state and is reported at debug (events.rs:36-38)

---

## How it was verified

Everything below was run in this clone with `CARGO_NET_OFFLINE=true` and the pre-set
`CARGO_HOME`/`CARGO_TARGET_DIR`. No network access was used or needed; no crate was
downloaded.

**1. The site list was reproduced, not assumed.** The brief's lists came from a clippy run;
I re-derived them with the same lint set forced on:

```
$ CARGO_NET_OFFLINE=true cargo clippy --lib --bins --all-features --locked --message-format=short -- \
    --force-warn clippy::indexing_slicing --force-warn clippy::expect_used --force-warn clippy::unwrap_used \
    --force-warn clippy::string_slice --force-warn clippy::let_underscore_must_use \
    --force-warn clippy::let_underscore_untyped --force-warn clippy::cast_possible_truncation \
    --force-warn clippy::cast_sign_loss
```

After filtering out `src/protocol/` and `src/plugins/`, the run produced exactly the
brief's 15 panic sites, 19 discard sites and 4 cast sites — no more, no fewer (35 hits;
the remainder of the raw output was in `src/plugins/`, out of scope). `--force-warn` was
needed because `src/lib.rs:2` and `src/main.rs:2` carry crate-level
`#![allow(clippy::expect_used)]`, which would otherwise hide the three `expect` reports.

**2. The Part B grep was run over the whole area**, not just the listed files:

```
$ grep -rn '\.ok()\|unwrap_or_default()\|unwrap_or_else(|_|' src --exclude-dir=protocol --exclude-dir=plugins
```

39 hits; 8 of them are inside `#[cfg(test)]` modules (`src/api/sse.rs:346,388,556`,
`src/services/service_manager.rs:627-630`, `src/api/middleware.rs:274` — the test modules
start at sse.rs:339, service_manager.rs:483, middleware.rs:227), leaving the **31
production hits** classified in appendix D. The pattern-5 grep
(`allow(clippy::unwrap_used)|allow(clippy::expect_used)`) was run over the same tree; every
hit outside a `#[cfg(test)]` module is in appendix B (daemon.rs:145, sse.rs:327, lib.rs:2,
main.rs:2) — and a separate sweep for `.unwrap()` in production code in this area returned
**no hits at all**: every `.unwrap()` under `src/` outside `src/protocol`/`src/plugins` is
inside a test module.

**3. The panic sites were checked by reading their invariants**, not by pattern-matching:
for each of the 15 listed sites I traced the value back to its source and named the
`file:line` of the check that establishes the invariant (those citations are the appendix
lines). Two of them needed an external fact, which I read in the vendored crate source
rather than from memory:

```
$ sed -n '100,120p' .../registry/src/index.crates.io-*/serde_json-1.0.157/src/value/index.rs
```

`IndexMut` for `&str` on a `Value` inserts a missing key (`map.entry(self).or_insert(Value::Null)`)
and panics only when the base is not an object/null — `packet_body` is always the `json!`
object built at `src/api/handlers/plugins/volume.rs:58-60`.

**4. The overflow in rest-1/rest-2 was computed, not eyeballed:**

```
$ python3 -c "p=(1<<64)-1; l=(1<<64)-1; s=p-1; print(s*l, (s*l)%(1<<64))"
340282366920938463408034375210639556610 2
```

`(page-1) * limit` = 2^128 − 3·2^64 + 2 with `page = limit = 2^64−1`: far above
`u64::MAX` (18446744073709551615), so the product overflows; the wrapped value is `2`,
which is then used as the `skip` count at `notification.rs:101` / `sms.rs:80`. A second
pair overflows too (`page = 2^63`, `limit = 4` → 36893488147419103228). Rust's `*`
operator panics on overflow whenever `overflow-checks` is on — the default for the `dev`
profile — and wraps silently otherwise; `Cargo.toml`'s `[profile.release]` does not enable
`overflow-checks`, so a released daemon answers `200` with the wrong page.

**5. Both panic findings were reproduced against the running daemon.** The binary was built
from this tree (`cargo build --locked --bins`, dev profile, so `overflow-checks` is on) and
run on a scratch data dir:

```
$ RUST_CONNECT_DATA_DIR=/tmp/rc-audit-data \
  target/debug/rust-connect --port 17161 --api-port 9099 > /tmp/rc-audit.log 2>&1 &
$ KEY=$(cat /tmp/rc-audit-data/api_key)

$ curl -sS -m 10 -H "X-API-Key: $KEY" \
    "http://127.0.0.1:9099/api/v1/notifications?page=1&limit=50"
{"status":"ok","data":{"notifications":[],"total":0,"page":1,"limit":50},"metadata":{...}}
http=200 bytes=183

$ curl -sS -m 10 -H "X-API-Key: $KEY" \
    "http://127.0.0.1:9099/api/v1/notifications?page=18446744073709551615&limit=18446744073709551615"
curl: (52) Empty reply from server
http=000 bytes=0
curl exit=52

$ curl -sS -m 10 -H "X-API-Key: $KEY" \
    "http://127.0.0.1:9099/api/v1/devices/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/sms/threads?page=18446744073709551615&limit=18446744073709551615"
curl: (52) Empty reply from server
http=000 bytes=0
curl exit=52

$ curl -sS -m 10 -H "X-API-Key: $KEY" http://127.0.0.1:9099/api/v1/health
{"status":"ok","uptime_seconds":1,"build":{"version":"0.2.0","git_sha":"e61076eab3cb","dirty":false}}
http=200
```

and the daemon's own stderr for the same run:

```
thread 'tokio-rt-worker' (14596) panicked at src/api/handlers/plugins/notification.rs:98:17:
attempt to multiply with overflow
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
thread 'tokio-rt-worker' (14596) panicked at src/api/handlers/plugins/sms.rs:78:17:
attempt to multiply with overflow
```

So the observable behaviour is: the client gets **no response at all** (the connection is
reset — curl exit 52, "Empty reply from server"), the panic lands on the daemon's stderr
with the exact source line, and the daemon itself stays up (the health check right after
the two panics answers 200).

**6. The release-build behaviour was confirmed separately.** `Cargo.toml`'s `[profile.release]`
does not set `overflow-checks`, so a released daemon wraps instead of panicking. The two
build modes of the identical expression:

```
$ rustc -o /tmp/ovf_on /tmp/ovf.rs && /tmp/ovf_on
thread 'main' panicked at /tmp/ovf.rs:4:17:
attempt to multiply with overflow
exit=101

$ rustc -C overflow-checks=off -o /tmp/ovf_off /tmp/ovf.rs && /tmp/ovf_off
start=2 skip_window=[2]
exit=0
```

i.e. with `overflow-checks` off the wrapped `start` is `2`, which is what
`notification.rs:100` / `sms.rs:80` feed to `.skip(start)` — the endpoint answers `200`
with the *third* page while echoing `page: 18446744073709551615` back.

**7. The existing test suite was run** to confirm the tree is green:

```
$ CARGO_NET_OFFLINE=true cargo test --lib --locked
...
test result: ok. 1296 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 31.69s
```

The suite is green, and it contains **no** test that exercises `?page=`/`?limit=` on any
endpoint — the only pagination reference in the whole repository is
`tests/cli_integration.rs:186`, which asserts the CLI's outgoing request URL, not the
endpoint's arithmetic:

```
$ grep -rn "notifications?\|sms/threads\|limit=\|page=" tests/
tests/cli_integration.rs:186:        requests[0].starts_with("GET /api/v1/devices?page="),
tests/api_plugin_endpoints.rs:536:                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/sms/threads")
```

**8. Every call chain cited in the findings table was read in the tree**, not inferred:
`protocol/connection/mod.rs:886-934` (disconnect returns `Ok(true)`/`Ok(false)`, never
`Err`), `protocol/pairing/mod.rs:653-674` (reject_pairing) and `:684-723` (unpair),
`protocol/connection_loop.rs:397/438/463` (the packet loop's own exit logs),
`device/types.rs:39-61` (every state can reach `Connected`), `device/lifecycle.rs:96-107`
(`get_state` fails only with `DeviceNotFound`), `device/registry.rs:162-166` (the eviction
count), `plugins/clipboard.rs:691-704` and `:905-916` (the peer-set timestamp gate),
`config/settings.rs:134-155` (the key rotation), `bootstrap.rs:32-62` (the two config-path
probes).

---

## Critique — blunt

**The brief's Part A list is the part of the brief that fails.** It hands over "every
expect, index and slice clippy reports" and then asks for the panic patterns clippy does
not list — but the two most serious defects in this area are neither in the list nor in
the patterns it enumerates. `(page - 1) * limit` on two peer-supplied query integers is
not a `Duration` arithmetic, not an `Instant + Duration`, not a `Vec::with_capacity`, not
a subtraction of lengths, and not a `.unwrap()` behind an allow: it is a plain `*` on two
`usize` values from the query string, and clippy has no lint for it at all. The list of
five patterns is a list of the *shapes* someone expected multiplications to take, and the
one shape they took was not on it. Two endpoints of the same REST API — `/notifications`
and `/sms/threads` — both carry it, and both were written independently of the shared
`Pagination` type that the third list endpoint (`/devices`) uses, which is why the third
one is the only one of the three that clamps its window. The fix is three lines in a
shared helper, and it is not in the brief's scope.

**The brief's Part A classification is also too coarse for what it is trying to catch.**
Every one of the 15 listed sites came back GUARDED, and I am confident about all 15 — but
the reason is worth stating plainly: the interesting question at these sites was never
"can this panic", it was "what makes it not panic", and for the two `serde_json`
index-mutates in `volume.rs` the answer is a fact about a third-party crate
(`IndexMut` inserts rather than panics) that nobody wrote down in the code. The comment
at `volume.rs:58-60` says the body is a `json!` object; it does not say why that matters
for `packet_body["volume"] = …`, which is the line a future reader will worry about. If
the invariant that matters is a library's behaviour, it belongs in a comment or a test,
not in an auditor's head.

**Part B's site list is a list of syntax, not of failures.** `.ok()`, `unwrap_or_default`
and `unwrap_or_else(|_|` are the *shape* of a swallowed error, not the swallowing of one.
The list therefore misses every site where an error is dropped by a different shape —
and the ones it does contain are mostly harmless. Of the 31 grep hits, 17 are INTENDED or
HANDLED-ELSEWHERE, and several of those are the code doing the right thing on purpose
(the channel send at shutdown, the CORS origin filter, the header-value parse). Meanwhile
the three sites that actually matter — the registry's `save_to_disk().await.ok()`, the
clipboard handler's discarded outcome, the `if let Ok(...)` around the API-key read — sit
in a part of the tree the brief's own grep does not reach, because a dropped error is not
always spelled `.ok()`. `if let Ok(key_content) = std::fs::read_to_string(&key_path)` is
the most consequential swallowed error in this area and it is not on any list in the
brief; it silently rotates the API key out from under every client.

(The 31 grep hits themselves break down as 16 INTENDED, 1 HANDLED-ELSEWHERE, 10
DEFAULT-MASKS and 4 SWALLOWED — and the 10 DEFAULT-MASKS are eight in the CLI plus the
two in the device-state handler, i.e. the only two places the brief's grep reaches a
mask that matters are places where the mask is cosmetic.)

**The severity ladder does not fit the registry finding.** "HIGH: … make state on disk
wrong" and "LOW: … reachable only from local disk the user controls" pull in opposite
directions for rest-3: the *trigger* is a local disk failure, but the *consequence* is
that the daemon's persistent device list silently diverges from memory, on a write path
that a peer drives on every discovery datagram. I filed it HIGH because the state on
disk is wrong and nothing says so; I would not object if a reviewer filed it MEDIUM on
the grounds that the pairing authority is `paired.json` (whose own save failure *is*
logged, at `protocol/pairing/mod.rs:700`), so the practical damage is a lost device
record rather than a lost trust relationship. The same reasoning applied in the other
direction to rest-6 (the API-key rotation), which I filed MEDIUM even though it also
leaves on-disk state wrong, because there the on-disk state is self-consistent — it is
the clients' cached key that is stale.

**Two calls I am least sure of, and why.** (1) The six `stop_services` joins
(`service_manager.rs:82-92`) are classified SWALLOWED, but the brief's INTENDED class
explicitly blesses "best-effort cleanup … killing a child that may have exited", and
stopping tasks at shutdown is exactly that. I filed it because the dropped value is not a
"did it stop" flag but a `JoinError` carrying a panic payload, and because a task that
panics hours before shutdown is never observed at all — but a reviewer who reads the
brief's INTENDED class literally would put these in INTENDED and call the whole finding
noise. (2) `src/api/handlers/plugins/remotecommands.rs:70` is classified INTENDED because
the `None` it swallows is the ordinary "this phone has advertised no commands" case; the
masked case (a poisoned `RwLock`) needs a panic in the plugin's writer to occur first,
which no input I can find produces. If the plugin can panic while holding that lock, the
classification flips to DEFAULT-MASKS and the endpoint starts lying about a crashed
plugin.

**What the brief does not ask about, and should have.** The brief's audit is entirely
about "does the daemon survive bad input" — panics, swallowed errors, casts — and not at
all about "does the daemon tell the truth". The two most user-visible defects I found
are both truthfulness defects, not crashes: an unpaired phone that the daemon still lists
as connected (rest-4), and a clipboard set that the API reports as successful while the
value is dropped (rest-5). Both are invisible to every check the brief lists. A panic
site that a peer can reach is worth more than a swallowed `Ok(false)` in most codebases,
but not in this one: this daemon's own comments show that it has been through several
rounds of exactly the "make the state honest" work that the brief's three parts do not
measure, and the remaining holes are of that kind.

**And the one the brief cannot see at all.** `src/api/ui/index.html` is production code
under `src/`, shipped by `include_str!` at `src/api/handlers/ui.rs:9`, and it renders
peer-supplied fields (device names, notification app names, SMS thread ids, MPRIS player
names). The 2026-08-20 security pass already routed those through `textContent` and
`escapeHtml`, and I checked every remaining `innerHTML`/`insertAdjacentHTML` sink by
hand: the badge builder at `index.html:473` is static markup, and `logEvent`'s template
at `index.html:1049-1058` escapes its one interpolated variable. So there is nothing to
file — but the brief's Part A/B/C taxonomy has no vocabulary for "a peer-controlled
string that reaches a DOM sink", so an area of the same file tree that is neither Rust
nor clippy-visible sits outside the audit by construction rather than by judgement.

**Finally, the standing instruction not to write tests is the right call for a read-only
audit, and it exposes something.** The two crash findings (rest-1, rest-2) are one-line
arithmetic fixes with no test in the tree that would have caught them: there is no test
anywhere for `?page=`/`?limit=` on
`/notifications` or `/sms/threads` (the only pagination reference in the whole repo is
`tests/cli_integration.rs:186`, which asserts the CLI's request URL, not the endpoint's
arithmetic). `src/api/handlers/device.rs:62-63` — the one endpoint that clamps its
window correctly — has no test either, so the clamp that makes rest-1 and rest-2 bugs
rather than non-bugs is itself undefended. An audit cannot add those tests; a follow-up
change can, and until it does, the fix for rest-1 and rest-2 is one careless edit away
from coming back.
