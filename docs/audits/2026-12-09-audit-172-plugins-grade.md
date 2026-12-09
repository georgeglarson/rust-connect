# FINDINGS — grading the plugins audit (OpenProject #172)

Grader's record. The audit being graded is `docs/audits/audit-172-plugins-auditor.md`
(moved there unchanged, commit 3a4e4d6). Its fifteen rows are cited as `plugins-1` …
`plugins-15`, its appendix by `file:line`.

## What changed

Nothing in source, test or config files. Two commits on this branch:

- `audit(plugins): keep the auditor's record` — `git mv FINDINGS.md docs/audits/audit-172-plugins-auditor.md`.
- This file.

The scratch probes used for grading live outside the clone (`/tmp/grade172/scratch`), are
not part of the build and are not committed; their sources and real output are quoted
under "How it was verified".

**Shipped-build reach facts, used for every grade below.**

- **Overflow and panics.** `[profile.release]` (Cargo.toml:152-156) sets `opt-level`, `lto`,
  `codegen-units`, `strip` and nothing else — no `overflow-checks`, no `panic = "abort"`. In the
  shipped build integer overflow wraps and panics unwind; a debug build panics on overflow.
  No peer-reachable integer overflow exists in `src/plugins/` (every peer-sized subtraction I
  found is listed in "How it was verified" §6), so this fact changes no grade.
- **Local HTTP API.** Default bind `127.0.0.1` (`DEFAULT_API_BIND`, src/config/settings.rs:14,
  :95; configurable), listener bound at src/services/service_manager.rs:452. `auth_middleware`
  (src/api/middleware.rs:135-186) requires an `X-API-Key` header (`?api_key=` is honoured only
  on `/api/v1/events`, :146), checked by `validate_api_key` (src/api/auth.rs:7-22), which fails
  closed when no key is configured; the key is a generated UUID stored 0600
  (src/config/settings.rs:134-155). The layer wraps every `/api/v1` route except
  `/api/v1/health` (src/api/router.rs:262-268); the static UI routes (:283-289) are outside it
  too; the per-IP limiter is installed only on non-loopback binds (:278-280). The one graded
  path through the API is unpair/delete → `SftpPlugin::cleanup_device` (plugins-2): loopback
  plus the key.
- **Packet admission.** Any TCP peer is accepted, up to 64 concurrent inbound handlers
  (src/protocol/listener.rs:23, :107-125). Non-pair packets from unpaired devices are dropped
  before routing (src/protocol/connection_loop.rs:316-321). A steady-state packet line may be
  up to 32 MiB (src/protocol/connection/mod.rs:115, applied at :796).
- **Handler containment.** `handle_packet` runs behind `catch_unwind`
  (src/protocol/router.rs:137-139; registration src/app.rs:147-154). `on_connected` and
  `on_disconnected` (src/plugins/registry.rs:240, :285) are not wrapped, and neither is
  `PluginRegistry::handle_packet` (registry.rs:202); none of those bodies can panic on peer
  input.

## Grades

Verdicts: CONFIRMED = code, reach and severity all hold. SEVERITY-WRONG = real, wrong rung.
WRONG = the row's own claim is false in the shipped build. "severity after" is `—` for WRONG.

### The fifteen findings

| id | verdict | severity after | reason (file:line) | smallest fix: allowed? fixes it? |
|---|---|---|---|---|
| plugins-1 | SEVERITY-WRONG | LOW | The cast is real: `unwrap_or(1740) as u16` (src/plugins/sftp/mod.rs:927-931) reaches `sshfs -p` through src/plugins/sftp/mounter.rs:206-207. It is not silent, so not MEDIUM: a wrong port ends in `MountOutcome::Failed(detail)` with a `sftp_mount_failed` warn carrying sshfs's stderr (src/plugins/sftp/mounter.rs:284-308), the truncated port is logged (src/plugins/sftp/mod.rs:996-1003), and the host is the link's peer address (src/plugins/sftp/mod.rs:908-919), so a phone that picks the port gains nothing from the wrap. | "propagate with `?`" is allowed and works: the Err is logged at src/protocol/router.rs:159-164 (the row cites :143-152) and the loop only warns `route_failed` (src/protocol/connection_loop.rs:362-369). |
| plugins-2 | CONFIRMED | MEDIUM | `let _ = outcome;` (src/plugins/sftp/mod.rs:486-487) then `set_mount_state(…, MountState::Unmounted)` (:507); `Mounter::unmount` returns `Failed(stderr)` without logging (src/plugins/sftp/mounter.rs:322-342). Two corrections. (a) "Nothing anywhere records" holds for `delete_device` (src/api/handlers/device.rs:474 — the cancelled-loop arm at src/protocol/connection_loop.rs:419-430 does not notify plugins) and for `cleanup_all` at shutdown, where src/daemon.rs:75-80 logs `sftp_cleaned_up` whatever happened (the loop's own shutdown arm at src/protocol/connection_loop.rs:435-452 may have retried and warned first — a race I did not run); on unpair the registry's `notify_disconnected` (src/api/handlers/device.rs:349 → src/plugins/registry.rs:285) re-runs the unmount and warns `sftp_unmount_on_disconnect_failed` (src/plugins/sftp/mod.rs:747-763). (b) :636 is INTENDED by its own comment (src/plugins/sftp/mod.rs:608-613); the finding stands on :487 alone. | "log at warn" is allowed and fixes the silence. None of the three stops :507 forcing `Unmounted` while the mount is still live. |
| plugins-3 | SEVERITY-WRONG | LOW | Code as described (src/plugins/digitizer.rs:157-164). It needs x or y outside i32: Android sends an Int, and a hostile phone already chooses the coordinate. The event is still emitted and no requested action fails, which is what MEDIUM requires. | "propagate with `?`" is allowed; works. |
| plugins-4 | SEVERITY-WRONG | LOW | Code as described (src/plugins/digitizer.rs:282-293). It needs width or height outside i32; the result is a session refused with no log line, or one created correctly by accident. The auditor's critique calls this garbage-in-garbage-out yet keeps it MEDIUM while filing plugins-10, the same thing, at LOW. | "propagate with `?`" is allowed; works (Err → `plugin_error`, src/protocol/router.rs:159-164). |
| plugins-5 | CONFIRMED | MEDIUM | `.ok()?` on `pactl get-sink-mute` (src/plugins/findthisdevice.rs:261-265) and the dropped `set-sink-mute … 0` (:271); `ring()` returns true when the player exits 0 (:341-342) and only a player failure logs (:343-350). Live in the shipped build (default constructor, :74). | "log at warn" is allowed; works. |
| plugins-6 | CONFIRMED | MEDIUM | Dropped `set-sink-mute … 1` (src/plugins/findthisdevice.rs:282), no log; reached from :337-339. | "log at warn" is allowed; works. |
| plugins-7 | WRONG | — | Unreachable in the shipped build: `const ACTION_MUTE: bool = false;` (src/plugins/pausemusic.rs:76). The chain step the row cites, `self.unmute_for(device_id).await` (:421), is inside `if ACTION_MUTE` (:420-422), as is `mute_for` (:465-467), and the volume backend is only detected under the same gate (:175-191). Nothing in production reaches :341; the tree's own test at :1133 pins that. The dropped Result is latent and would be real the day the constant flips. | — (fix class is fine for the latent site). |
| plugins-8 | WRONG | — | The result is dropped (src/plugins/systemvolume/mod.rs:918), but `send_packet` already logs every failure that leaves the device connected: a capability refusal warns `capability_not_supported` (src/protocol/connection/mod.rs:595-610); a write failure warns `send_failure_teardown` and tears the link down (:651-657); "No connection" (:575-580) means the device has already left `connected`, and `synced.retain` (src/plugins/systemvolume/mod.rs:886) re-arms it. The site is HANDLED-ELSEWHERE, not SWALLOWED. | The proposed warn would duplicate `send_packet`'s own. |
| plugins-9 | SEVERITY-WRONG | LOW | Allocation before the read is real (src/plugins/shareinputdevices/ei.rs:982, read at :987; reis passes `size` through unchecked, reis-0.7.1/src/event.rs:459-480). "The daemon dies" is conditional: on this host `vec![0u8; u32::MAX]` succeeded and the short read failed cleanly; the abort happened only under a 2 GiB address-space limit (probe, "How it was verified" §8). The input is the local compositor, neither peer nor disk. | "propagate" is allowed; works. |
| plugins-10 | CONFIRMED | LOW | `…as_i64().unwrap_or(0) as i32` (src/plugins/connectivity.rs:89-92). | "propagate with `?`" is allowed; works. |
| plugins-11 | CONFIRMED | LOW | `ts.unwrap_or_default()` (src/plugins/contacts.rs:157-158), compared at :360-364. | "keep the default but log" is allowed; works. |
| plugins-12 | CONFIRMED | LOW | `u32::try_from(n).ok()).unwrap_or(0)` (src/plugins/share.rs:49-51). | "keep the default but log" is allowed; `parse_batch_totals` has no device id in scope, so the warn belongs in `record_batch_totals` (:252-267). |
| plugins-13 | CONFIRMED | LOW | `serde_json::from_value(packet.payload_transfer_info.clone()?).ok()?` (src/plugins/notification.rs:448-449), reached from :761-764. | "log at warn" is allowed; works. |
| plugins-14 | CONFIRMED | LOW | `.read().ok()` (src/plugins/remotecommands.rs:45-47, :52-55) does read a poisoned lock as "absent". Unreachable in practice: the writers (:102, :105, :168, :171) only remove, insert and clone, so nothing can poison the lock. The row's evidence that these are "the only places that do not" recover is false — the same file's writers and a dozen other sites skip silently through `if let Ok(..)` (src/plugins/sftp/mod.rs:243, :662; src/plugins/connectivity.rs:76; src/plugins/notification.rs:935). | "keep the default but log" is allowed; works, and never fires. |
| plugins-15 | CONFIRMED | LOW | Sites as listed (src/plugins/mpris/zbus_backend.rs:181-182, :206, :211-212, :219, :273, :664). | "keep the default but log" is allowed; works. |

Tally: CONFIRMED 9 (3 MEDIUM, 6 LOW), SEVERITY-WRONG 4 (all MEDIUM → LOW), WRONG 2. No row
survives at MEDIUM on the strength of a peer-controlled value; the three MEDIUM rows that stand
are a dropped unmount result and two local `pactl` failures.

### The critique's concrete defect claims

| id | verdict | severity after | reason (file:line) |
|---|---|---|---|
| plugins-c1 | SEVERITY-WRONG | LOW | "The one site … that can actually take the daemon down" is plugins-9 again: the abort needs the allocator to refuse, and the input is the local compositor (src/plugins/shareinputdevices/ei.rs:982). |
| plugins-c2 | SEVERITY-WRONG | LOW | The path is real: any `file://` regular file the local player reports as `mpris:artUrl` is sent to the paired phone that asks for it (src/plugins/mpris/zbus_backend.rs:655-687, src/plugins/mpris/mod.rs:960-996, 32 MiB cap). `file:///etc/shadow` is wrong — the daemon runs as the user, `metadata` succeeds at :678 and the open inside the transfer fails (src/protocol/payload_transfer.rs:500). The input is a same-user session-bus app that can already read those files: not peer, not disk. |
| plugins-c3 | WRONG | — | The critique cites "the un-mute in … pausemusic.rs" as a state a local helper silently leaves wrong. That code is dead: `ACTION_MUTE = false` (src/plugins/pausemusic.rs:76, :420, :465). |
| plugins-c4 | CONFIRMED | LOW | portal.rs:1478 has no comment and no log; recorded as plugins-g3. |
| plugins-c5 | CONFIRMED | LOW (unreachable) | The `if let Ok(..)` writers exist (src/plugins/remotecommands.rs:102, :105, :168, :171) and the brief's grep cannot see them, but they are as unreachable as plugins-14 — no writer panics under the lock — so they are not a missed MEDIUM. |
| plugins-c6 | CONFIRMED | — | Eight stale `#[allow(clippy::expect_used)]` (telephony.rs:84, sms.rs:92, :116, connectivity.rs:45, mpris/mod.rs:805, :811, :828, sftp/mod.rs:179); no `clippy.toml`, `[lints]` or `RUSTFLAGS`; src/lib.rs:1-2; CI gate `.github/workflows/ci.yml:52`. |
| plugins-c7 | CONFIRMED | — | Router containment: `catch_unwind` at src/protocol/router.rs:137-139, wired for production at src/app.rs:147-154; `[profile.release]` unwinds. Caveat: only `handle_packet` is wrapped (src/plugins/registry.rs:240, :285, :202 are not). |
| plugins-c8 | CONFIRMED | MEDIUM | The findthisdevice alarm reports success while silent — plugins-5. |
| plugins-c9 | WRONG | — | "Capping every peer-controlled collection": `responses` in src/plugins/mpris/mod.rs:864-878 is sized by the peer's `playerList` with no cap (plugins-g1), and `SEEN_UNPAIRED` (src/plugins/shareinputdevices/mod.rs:200-222) is a process-lifetime set keyed by peer device ids with no cap. "Every one of the fifteen findings … is a silent failure" is also false for plugins-1 (visible sshfs error) and plugins-8 (logged in `send_packet`). |
| plugins-c10 | CONFIRMED | — | The "tried to break and could not" list re-derived and holds: the `select!` precondition (tokio-1.54.1 select.rs:26-46, :631-636, :696-699), `clamp(0, width - 1)` behind `width > 0` (src/plugins/digitizer.rs:293), `s[..end]` (src/plugins/sftp/mounter.rs:345-357), `total_vcard_bytes + len - old_bytes` (src/plugins/contacts.rs:261, :267, :373-375), `sanitize_filename` (src/plugins/share.rs:313-345), `icon_path` (src/plugins/notification.rs:313-351). |

## Missed

Three findings the auditor did not have. plugins-g2 and plugins-g3 come from appendix lines
whose INTENDED reason does not hold (B1 `screensaver_inhibit.rs:452`, B2 `portal.rs:1478` and
`:1482`). plugins-g1 is not an appendix line at all: it is a site the brief's pattern 3 and the
auditor's capacity grep both miss because the growth is by `push`, and it contradicts the
audit's "no site in this area reached HIGH".

| id | file:line | part | class | severity | what fails and what the user or phone sees | call chain / evidence (file:line each step) | smallest fix |
|---|---|---|---|---|---|---|---|
| plugins-g1 | src/plugins/mpris/mod.rs:864-878 | A | PANIC-REACHABLE (allocation) | HIGH | One `kdeconnect.mpris` packet whose `playerList` has N names makes the daemon build N reply packets, with no cap. A paired peer may send 32 MiB per packet, which is 11,184,778 three-byte names (`"",`). Driving the real `MprisPlugin::handle_packet` with that packet produced 11,184,778 replies and a peak RSS of 10,224,656 KB (9.75 GiB, ~877 bytes per reply) from one 33.5 MB packet, and the loop then owes the peer ~1.4 GB of `kdeconnect.mpris.request` (128 bytes each). On a host without ~10 GiB to spare the daemon is OOM-killed or aborts in the allocator; on a larger one it is busy for the duration (19.6 s in `handle_packet` in a debug build). The peer can repeat it: the names are never recorded, so every repeat fans out again. | Paired peer packet ≤ 32 MiB (src/protocol/connection/mod.rs:115, read at :796; unpaired senders dropped at src/protocol/connection_loop.rs:316-321) → `router.route` (src/protocol/connection_loop.rs:347) → src/app.rs:147-154 → `handle_remote_update` (src/plugins/mpris/mod.rs:829) → `packet.body_as` (:834; clones the body, src/protocol/types.rs:469) → `responses = Vec::new()` (:847) → loop :864-878 pushes one `Packet::new(..)` per name → `Ok(Some(responses))` (:909-913) → each sent at src/protocol/connection_loop.rs:348-360. `MAX_PLAYERS_PER_DEVICE` (:647) guards only the per-player path (:889). Measured on the real handler ("How it was verified" §9); UNVERIFIED: delivery of a 32 MiB packet over a live link, and the daemon's death on any particular host — that part is inferred from the measured size. | Not a Part-B site, so none of the three Part-B fixes fits. Bound the loop at `MAX_PLAYERS_PER_DEVICE` unknown names per packet and log at warn with the device id and the number of names not requested. |
| plugins-g2 | src/plugins/screensaver_inhibit.rs:452 | B | SWALLOWED | MEDIUM | After the phone disconnects, `SimulateUserActivity` — the call the module doc (:9-18) says keeps the desktop from sitting unlocked — fails and the error is dropped, while `bounded_uninhibit` logs `screensaver_uninhibited` "lifting screensaver inhibition" at INFO regardless (:226-233). The user is told the inhibition was lifted when it may not have been. The same function returns silently when the proxy cannot be built (:444-446, so `UnInhibit` is never sent) and logs an `UnInhibit` failure at DEBUG only (:447-449). | `on_disconnected` :357-375 (also :283-293 and :328-343) → `bounded_uninhibit` :220-244 → the trait method returns `()` (:47) → `uninhibit_and_stimulate` :443-453 → `let _ = proxy.simulate_user_activity().await;` (:452). The appendix's INTENDED reason ("best-effort … the un-inhibit failure itself is logged at line 448") does not cover this error. UNVERIFIED: whether any shipped `org.freedesktop.ScreenSaver` implementer rejects the call. | log at warn with the error and the cookie — the backend method has no device id and returns `()`, so it must return the error for `bounded_uninhibit` (:226-243) to log it with the device id. |
| plugins-g3 | src/plugins/shareinputdevices/portal.rs:1478, 1482 | B | DEFAULT-MASKS | LOW | A portal `Activated` whose `activation_id` is not a u32 becomes 0 and is fed to the EI gate. With `activation_id = 0`, `should_queue()` (src/plugins/shareinputdevices/ei.rs:215-217) is true for every later `DeviceStartEmulating` sequence ≥ 1, so all captured input is queued and none is relayed until the next well-formed `Activated`; nothing logs. `barrier_id` (:1482) has the same shape but nothing reads it. The input is the local portal, neither peer nor disk. | `handle_activated` :1476-1479 returns `Some(0)` → :1344 `r.handle_activated(0)` → `note_activated(0)` (src/plugins/shareinputdevices/ei.rs:836-855). The appendix line's reason ("local, spec-fixed D-Bus value") is a reachability statement, not the INTENDED test — there is no comment, and the failure is not harmless if it fires. The auditor's own critique says the label does not fit. | keep the default but log — warn with the session handle when the option is missing or mistyped. |

Checked hardest and found sound (no finding): src/plugins/mpris/zbus_backend.rs:470 (the
`expect` sits in the async block body, which tokio never polls while the precondition is
false), src/plugins/sftp/mounter.rs:355, src/plugins/contacts.rs:261, src/plugins/share.rs:411,
src/plugins/shareinputdevices/portal.rs:923, src/plugins/runcommand.rs:450,
src/plugins/digitizer.rs:160, src/plugins/notification/shown_memory/persist.rs:141/:171/:184,
the eight src/plugins/shareinputdevices/barrier.rs casts, src/plugins/mousepad.rs:600/:601/:643,
src/plugins/systemvolume/mod.rs:765, src/plugins/mpris/zbus_backend.rs:678.

No appendix line carries UNDECIDED, so there was nothing to decide.

## How it was verified

Everything below was run in this clone or read from it. No source, test or config file was
touched; `cargo` wrote only to the build directory.

**1. Step 1.**

```
$ git mv FINDINGS.md docs/audits/audit-172-plugins-auditor.md && git commit -q -m "audit(plugins): keep the auditor's record" -m "Co-Authored-By: Claude Code <noreply@anthropic.com>"
$ git log --oneline -2
3a4e4d6 audit(plugins): keep the auditor's record
1914cdc audit(plugins): read-only audit of src/plugins (OpenProject #172)
$ git show --stat 3a4e4d6 | tail -2
 FINDINGS.md => docs/audits/audit-172-plugins-auditor.md | 0
 1 file changed, 0 insertions(+), 0 deletions(-)
```

**2. Reach facts.** `sed -n 150,260p Cargo.toml`; `sed -n 1,160p src/config/settings.rs`;
`sed -n 425,480p src/services/service_manager.rs`; `cat src/api/auth.rs`;
`src/api/middleware.rs` read in full (auth 135-186); `sed -n 205,290p src/api/router.rs`;
`src/protocol/router.rs` read in full; `sed -n 95,175p src/app.rs`;
`sed -n 106,160p src/protocol/connection/mod.rs`; `sed -n 96,150p` and `sed -n 215,300p`
`src/protocol/listener.rs`; `sed -n 312,324p` and `sed -n 340,372p src/protocol/connection_loop.rs`.
Results are the four bullets under "What changed".

**3. The 99 listed sites reproduce and the appendix covers each exactly once.**

```
$ cargo clippy --offline --lib --bins --message-format=short -- \
    --force-warn clippy::indexing_slicing --force-warn clippy::string_slice \
    --force-warn clippy::expect_used --force-warn clippy::unwrap_used \
    --force-warn clippy::let_underscore_must_use --force-warn clippy::let_underscore_untyped \
    --force-warn clippy::cast_possible_truncation --force-warn clippy::cast_possible_wrap \
    --force-warn clippy::cast_precision_loss --force-warn clippy::cast_sign_loss \
  | grep -E '^src/plugins' | sed 's/: warning:.*//' | cut -d: -f1,2 | sort -u > sites.txt
$ wc -l < sites.txt
99
$ diff <(sort sites.txt | sed 's/: */:/') brief_sorted.txt && echo "IDENTICAL: reproduced 99 == brief 99"
IDENTICAL: reproduced 99 == brief 99
$ sed -n 52,276p docs/audits/audit-172-plugins-auditor.md \
  | grep -oE 'src/plugins/[A-Za-z0-9_/]+\.rs:[0-9]+ +[A-Z-]+' | sed -E 's/ +/ /' | sort > appx.txt
$ wc -l < appx.txt
195
$ cut -d' ' -f2 appx.txt | sort | uniq -c
     20 CAST-OK
      8 CAST-TRUNCATES
      8 DEFAULT-MASKS
     50 GUARDED
     18 HANDLED-ELSEWHERE
     78 INTENDED
      1 PANIC-REACHABLE
     12 SWALLOWED
```

`brief_sorted.txt` is the brief's 99 sites typed into a file. The appendix's 195 lines are the
99 sites (each present exactly once, none missing, none extra) plus 96 grep hits; no line is
UNDECIDED.

**4. Part B grep.** `grep -rn '\.ok()\|unwrap_or_default()\|unwrap_or_else(|_|' src/plugins` →
71 hits. With test modules and `#[cfg(test)]` functions excluded: 64 production hits, identical
to the appendix's B2 list (`comm` empty in both directions). The 7 test hits are
pausemusic.rs:240, :251, notification.rs:1007, :1587, shown_store.rs:359, share.rs:1094, :1191.
A naive "production code ends at the first `#[cfg(test)]` line" split misfiles five of the 64 —
notification.rs:449, :686 and systemvolume/mod.rs:401, :426, :765 sit below a
`#[cfg(test)] use` and are production; the auditor's split is right.

**5. Every production line of the area was read.** A helper that stops each file at its test
module dumped 41 files, 18,952 non-blank lines, with line numbers. Against that dump:

```
$ grep -nE '\.unwrap\(\)'            → no hits
$ grep -nE '\.expect\('              → mousepad.rs:493, zbus_backend.rs:470, sftp/mod.rs:213, :217,
                                       share.rs:411, portal.rs:925, :1231  (+ notification.rs:494-495,
                                       inside a #[cfg(test)] fn)
$ grep -nE 'Duration::from_[a-z_0-9]+\('  → clipboard.rs:561 and sftp/mod.rs:37 (constants);
                                       zbus_backend.rs:783, :794 (a local u64 ≤ 30000 ms);
                                       persist.rs:184 (bounded, see §6); runcommand.rs:196, :199
                                       (inside a #[cfg(test)] fn)
$ grep -nE 'Instant::now\(\) *\+|Instant::now\(\)\.checked|SystemTime::now\(\) *\+|\.checked_add|\.checked_sub|duration_since|\+ Duration|Duration \*|\* Duration|\.as_secs_f|now \+ |deadline - |\.elapsed\(\) *[+*]' →
                                       shown_memory.rs:302, :354; persist.rs:141, :184;
                                       shown_store.rs:221; sftp/mod.rs:288, :317, :643, :698;
                                       portal.rs:319, :327
$ grep -nE 'with_capacity|vec!\[[^]]*; |\.reserve\(' → mousepad.rs:387; notification.rs:234, :256;
                                       runcommand.rs:431; ei.rs:982; shareinputdevices/mod.rs:202;
                                       portal.rs:287
```

**6. Peer-sized subtractions** — a wider grep than the auditor's `.len() -`, over the same dump
(`/tmp/grade172/prod_all.txt`, one `file:line<TAB>code` record per production line):

```
$ grep -nE '\.len\(\) *-|[a-z_]+_len *- |- *(1|old_bytes|excess|MAX_|SHADOW_CAP|now_unix|now\b|count|size|width|height)\b|\b(len|size|count|total|backoff|port|volume|timestamp|expires_unix|now_unix|left|remaining|offset|expires|delta[a-z_]*|deltax|deltay|position_ms|position_us) *-[ =)]|[^-=]- *1 *[,;)]' /tmp/grade172/prod_all.txt \
  | grep -v '^\S*:\s*[0-9]*\s*//' | cut -f1,2 | sed 's/^[0-9]*://' | grep -vE '//.*[^-/]-[^->]'
```

Hits that are arithmetic on a size or count: contacts.rs:261, digitizer.rs:96, :107, :160,
:164, mpris/mod.rs:424, shown_memory.rs:447, persist.rs:171, portal.rs:327, sms.rs:200,
telephony.rs:158, :183, barrier.rs:56, :62 (the rest are negative literals and comments). Each
guard was read: contacts.rs:267/:373-375, digitizer.rs:293, mpris/mod.rs:423, shown_memory.rs:443,
persist.rs:159, portal.rs:322, sms.rs:199, telephony.rs:157/:182. barrier.rs:56/:62 add a `u32`
cast to an `i32` and can overflow only with absurd portal zones (local input; wraps in release).

**7. Cast scan.** 31 production `as` casts: the brief's 28 plus share.rs:605 (`text.len() as u64`),
shareinputdevices/mod.rs:107 (enum to i32), ei.rs:982.

**8. Probe — does a bogus keymap size kill the process?** Scratch `rustc -O` program, outside
the clone: `vec![0u8; size as usize]` then `read_exact_at` on a 45-byte file. Host: 64 GiB RAM,
`vm.overcommit_memory=0`.

```
$ ./alloc_probe 4294967295 km.txt
allocated 4294967295 bytes (virtual)
read err: failed to fill whole buffer
process still alive; exiting normally          (exit=0)
$ ( ulimit -v 2097152; ./alloc_probe 4294967295 km.txt )
memory allocation of 4294967295 bytes failed
Aborted (core dumped)                          (exit=134)
```

**9. Probe — the mpris `playerList` fan-out, on the real handler.** After `cargo build --offline --lib`
(1m23s), a scratch program linked the fresh `librust_connect-*.rlib` and called
`MprisPlugin::new(..).handle_packet("probe-device-…", packet)` with one packet built up to a
given byte size; it exits before dropping the replies. Core of it:

```rust
let packet = PacketSerializer::deserialize(s.as_bytes()).expect("packet parses");
let out = block_on(plugin.handle_packet("probe-device-aaaaaaaaaaaaaaaa", packet)).expect("handler returns Ok");
let responses = out.expect("some responses");
```

```
$ /usr/bin/time -f "wall %e s, max RSS %M KB" ./mpris_fanout_e2e 1048576
wire packet: 1048537 bytes; playerList names: 349493
result: parse 0.038511801s (RSS 5->15 MB); handle_packet 0.6s; replies 349493; RSS after replies: 298 MB; ~879 bytes/reply
wall 0.62 s, max RSS 323040 KB
$ /usr/bin/time -f "wall %e s, max RSS %M KB" ./mpris_fanout_e2e 8388600
wire packet: 8388562 bytes; playerList names: 2796168
result: parse 0.452318962s (RSS 12->90 MB); handle_packet 7.5s; replies 2796168; RSS after replies: 2351 MB; ~877 bytes/reply
wall 8.26 s, max RSS 2557940 KB
$ /usr/bin/time -f "wall %e s, max RSS %M KB" ./mpris_fanout_e2e 33554431
wire packet: 33554392 bytes; playerList names: 11184778
result: parse 2.086961268s (RSS 36->346 MB); handle_packet 19.6s; replies 11184778; RSS after replies: 9391 MB; ~877 bytes/reply
wall 22.74 s, max RSS 10224656 KB
$ ./mpris_fanout_e2e 1000
first reply on the wire: 128 bytes incl. newline: {"id":-983882372874023253,"type":"kdeconnect.mpris.request","body":{"player":"","requestNowPlaying":true,"requestVolume":true}}
```

**10. The gates the auditor reported, re-run.**

```
$ cargo test --offline --lib plugins::
test result: ok. 688 passed; 0 failed; 0 ignored; 0 measured; 608 filtered out; finished in 2.48s
$ cargo clippy --offline --all-targets --all-features --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1m 38s      (exit=0)
```

`.github/workflows/ci.yml:52` is that clippy command; src/lib.rs:1-2 is
`#![warn(clippy::unwrap_used)]` / `#![allow(clippy::expect_used)]`; no `clippy.toml`, `[lints]`
or `RUSTFLAGS`; Cargo.lock has tokio 1.54.1, reis 0.7.1, zbus 5.19.0.

**11. Call chains followed outside `src/plugins/`.** `grep -n 'pub async fn send_packet' -A 45`
and `sed -n 612,680p src/protocol/connection/mod.rs` (plugins-8); `sed -n 392,480p` and
`sed -n 176,262p src/protocol/connection_loop.rs` (plugins-2, plugins-g1);
`grep -rn 'ACTION_MUTE' src` (plugins-7); `grep -rn 'notify_disconnected\|notify_connected' src`
(plugins-2); `sed -n 300,360p` and `sed -n 440,490p src/api/handlers/device.rs`,
`sed -n 55,95p src/daemon.rs` (plugins-2); `awk` over `src/protocol/payload_transfer.rs:455-556`
(plugins-c2); `grep -rn 'validate_device_id' src`, `sed -n 70,100p src/protocol/crypto.rs`,
`sed -n 185,300p src/protocol/types.rs` (a wire device id passes the 32–38-character check in
`Identity::from_packet`, src/protocol/types.rs:304, which is why the `sftp-{device_id}` mount
points cannot traverse).

**12. Sources read outside the clone** (the build directory's registry): `sed -n 26,46p`,
`sed -n 626,640p`, `sed -n 692,700p` on tokio-1.54.1 `src/macros/select.rs` (a false
precondition leaves the branch's future unpolled); `sed -n 425,490p` on reis-0.7.1
`src/event.rs` (`Keymap { size, .. }` stored as received, :459-480).

**13. Errors in the auditor's own verification record.** None changes a class.

- §7 lists `screensaver_inhibit.rs:487/536/601/647` and `notification.rs:2350` among
  "extra production casts". They are test code: those files' test modules start at :456 and :988.
- §8 says "the only `as_secs_f64` is `sftp/mod.rs:643`". There are four: :288, :317, :643, :698.
- A2 omits three peer-count subtractions the brief's pattern 4 covers — digitizer.rs:96, :107
  and telephony.rs:158 — all guarded (§6 above).
- plugins-1 cites router.rs:143-152 for the router's error log; it is at :159-164.
- B2 labels contacts.rs:158 SWALLOWED where the table calls it DEFAULT-MASKS.

**14. Not verified.** No live peer, daemon, MPRIS bus, PulseAudio server or portal was run.
Specifically UNVERIFIED: that a 32 MiB packet traverses a live TLS link unchanged and that the
daemon dies on any particular host (plugins-g1 — read from connection/mod.rs:115/:796, size
measured at the handler); that any real `org.freedesktop.ScreenSaver` rejects
`SimulateUserActivity` (plugins-g2); how often `pactl` fails mid-alarm (plugins-5, plugins-6);
whether an arbitrary LAN peer really lands in `capable_consumer_ids` with a fresh id each time
(the `SEEN_UNPAIRED` growth noted under plugins-c9 — the code and its comments say so at
src/plugins/shareinputdevices/mod.rs:170-176, I did not drive it).

## Critique — blunt

**The grading brief looks for misses in the wrong place.** Step 3 sends the grader through the
lines classed GUARDED, INTENDED, HANDLED-ELSEWHERE and CAST-OK. I read all 195 appendix lines
and found two mislabels there (plugins-g2 at MEDIUM, plugins-g3 at LOW, the latter already
flagged by the auditor's own critique). The finding that matters, plugins-g1, is not an
appendix line and never could be: the auditor's brief names `Vec::with_capacity`, `vec![_; n]`
and `reserve`, so a `Vec::new()` grown by
`push` in a loop over a peer array is invisible to both the brief and the grep. "Allocation
sized by a peer value" is the hazard; the method name is not. If this brief is re-run on
another area, add "a collection that grows once per element of a peer-supplied array" and
"responses whose count is a function of the input".

**The two hints did not point at anything.** "Check `[profile.release]`" and "check the API's
bind address and auth" are sound general advice and matched nothing here: there is no
peer-reachable integer overflow in `src/plugins/`, and the only API-reachable path is the
unpair/delete cleanup, which is loopback plus a UUID key. The checks that actually flipped
grades were different: *is the path behind a constant?* (plugins-7, `ACTION_MUTE = false`) and
*is the failure already logged one layer down?* (plugins-8, `send_packet`). A grader brief
would do better to say "follow the dropped `Result` into the callee before accepting 'nothing
logs it'" than to point at the release profile.

**The three verdicts cannot say what is true of four rows.** plugins-7 is a correct
description of dead code — not WRONG about the code, WRONG about the shipped build. plugins-14
and plugins-c5 are CONFIRMED only because LOW is the floor; nothing can trigger them. A
severity of "none / unreachable" would let the table say so instead of making the reader
decode my caveats. I used WRONG for plugins-7 (its scenario cannot occur) and plugins-8 (its
"nothing is logged" is false); a reader who cares about the latent sites should still read
them.

**My own HIGH is not reproduced.** plugins-g1 rests on a measurement at the handler (9.75 GiB
from one packet) plus two code reads (32 MiB line cap, paired-only routing). I did not send the
packet over a link and I did not watch a daemon die. The standing rule is right that this stays
UNVERIFIED: before anyone treats it as HIGH in a tracker, someone should send one 32 MiB
`playerList` from a paired test peer at a daemon on an 8 GiB machine. If the daemon survives
there, the row drops to MEDIUM (a ~20 s stall and ~1.4 GB of replies per packet) and the fix is
still worth making.

**The fix menu does not fit what was found.** "log at warn / propagate with `?` / keep the
default but log" is a menu for swallowed errors. plugins-g1 needs a cap; none of the three
applies, so I wrote a fix outside the menu and said so. plugins-g2's "log at warn" cannot be
implemented at the site: the backend method returns `()` and has no device id, so the honest
fix changes the trait. And "propagate with `?`" for a single bad field (plugins-1, plugins-3,
plugins-4, plugins-10) throws away a whole packet — the phone's entire SFTP credential or
digitizer session — to avoid a clamp; for those, clamp-and-warn would serve the user better,
and the brief forbids naming it.

**The severity ladder is being read three ways at once.** The auditor applied it by
consequence class (a peer-sized number that is wrong = MEDIUM) in the table and by likelihood
("garbage-in-garbage-out") in its critique. I applied it by the literal rungs, which sent four
MEDIUMs to LOW; a grader who reads "silently does not happen" to include "lands at the wrong
coordinate" would keep plugins-3 and plugins-4 at MEDIUM. The ladder needs a line that says
whether a non-conforming peer counts, and a rung for "a local helper failed and state is now
silently wrong", which is where plugins-2, plugins-6 and plugins-g2 sit without fitting the
text.

**The auditor's brief measures bookkeeping.** "Every listed site and every grep hit appears
exactly once" is satisfiable by a careful model — this one satisfied it — and says nothing
about risk: the 99 sites come from restriction lints the project does not enable, and the
area's one peer-driven gigabyte allocation is not among them. Part B's grep sees `.ok()`,
`unwrap_or_default()` and `unwrap_or_else(|_|` and misses `if let Ok(..)`, `let Ok(..) else`,
`.is_ok()` and `unwrap_or(constant)`, which is where this area actually drops errors
(src/plugins/screensaver_inhibit.rs:444-446, :448; src/plugins/remotekeyboard.rs:122-130;
src/plugins/sftp/mod.rs:243, :662). "Peer input" excludes the compositor, the portal and the
session bus, which is where every local-helper failure in this area lives.

**What I tried to break and could not.** The nineteen listed panic sites: each guard holds for
every peer value I can construct, and none sits on an unwrapped path (`on_connected`,
`on_disconnected`, a spawned task) where a panic would be HIGH under "or a task". The router's
containment claim. The 64-line B2 list against my own recomputation. The auditor's three
reproducible numbers: 99 sites, 688 passing plugin tests, a clean clippy gate. And my own
plugins-g1 at small sizes (160 bytes → 34 replies, 1 MiB → 349,493): the fan-out is linear from
the smallest packet, so it is not an artifact of the large run.
