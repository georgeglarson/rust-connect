# Notification memory across restarts — findings (v2)

OpenProject #171, PR #88. Branch `wip-task-171-v2-brief`, three commits,
one per step of the brief.

The problem: Android re-sends its whole active-notification list on every
reconnect. The daemon already suppressed that storm within one process
lifetime (the live dedupe map plus the disconnect-surviving shadow), but a
daemon restart threw that memory away — every notification the phone was
still holding popped again. This change keeps the memory across a restart,
in a file, and makes the suppression rule honest about what is actually on
screen.

Three steps, three commits:

| Step | Commit | What it does |
|---|---|---|
| 1 | `37ecba4` | Moves the dedupe memory into `shown_memory.rs`. No behaviour change. |
| 2 | `bca9bd6` | Suppresses only what is actually on screen. |
| 3 | `15657ae` | Saves the memory to a file and restores it on the next start. |

---

## Step 1 — move the shown-notification memory into its own module

### The change

`src/plugins/notification/shown_memory.rs` (new) now owns the desktop
dedupe state: the live map, the disconnect-surviving shadow,
`DedupeEntry`, `ShadowEntry`, `DesktopAction`, `DEDUPE_SHADOW_TTL`, and
the rules that read and write them. `ShownMemory` owns both maps and
exposes `track`, `record_shown`, `take`, `forget`, `on_disconnected`,
`size`, `shadow_size` and `remove_live_keys` (the history-eviction
cleanup, which had no method of its own before).

The plugin holds `shown: Arc<ShownMemory>` instead of the two maps and
calls it. `dedupe_track`, `dedupe_record_shown`, `dedupe_take`,
`dedupe_size` and `dedupe_shadow_size` stay on the plugin as one-line
forwards, so the existing tests keep calling what they called.

Lock rules kept: the plugin's history guard is released before any
`ShownMemory` call, and inside `ShownMemory` the two maps are only held
together where the moved code already held them together (`track` and
`take`, both live-then-shadow, so the order is consistent and cannot
deadlock).

One wart, on purpose: the plugin keeps a `#[cfg(test)]` handle on the
shadow map so the existing TTL test can still seed an already-expired
entry directly. The map itself belongs to `shown`; the handle is a second
`Arc` to the same map. Without it the existing test would have had to
change, and the brief asks for the existing tests to pass unchanged.

### Tests

No new test, no changed test — this step is a move. What was verified
instead:

- The whole `plugins::notification` suite passes with the test bodies
  byte-identical (`git diff` over the test modules is empty).
- Test count before the step: **56** in `plugins::notification`, **1242**
  in the lib.
- Test count after the step: **56** in `plugins::notification`, **1242**
  in the lib. Same.
- Mutation check (the point of a move): the moved `Suppress` branch in
  `ShownMemory::track` was changed to `Post`, and four existing tests
  went red — `test_dedupe_track_post_suppress_replace`,
  `test_dedupe_is_per_device_and_link_agnostic`,
  `test_cancel_drops_dedupe_entry`,
  `test_history_eviction_removes_dedupe_key`. The moved code is still
  covered by the unchanged suite; the move did not defang it.

---

## Step 2 — only what is on screen is suppressed

### The change

`DedupeEntry` and `ShadowEntry` grew a `restored: bool` (false
everywhere for now; Step 3 sets it). `on_disconnected` copies it into the
shadow, and a shadow hit copies it back into the live map.

The rule in `ShownMemory::track`, in the live map and in the shadow
alike:

- Same signature: **Suppress** only when `replaces_id != 0 || restored`;
  otherwise **Post**.
- Changed signature: **Replace(replaces_id)** only when `replaces_id != 0`;
  otherwise **Post**. The entry then holds the new signature,
  `replaces_id: 0` until shown, `restored: false`.

Before this step an identical re-send was suppressed even when the earlier
post never appeared (`replaces_id == 0`, i.e. the desktop post failed):
the map recorded the *intent* to post and any identical re-send matched
that intent. The user saw nothing the first time and nothing the second
time — the notification was swallowed. Now a tracked-but-never-shown entry
posts again, so a failed post is retried.

Changed signature keeps the old server id in the entry when it has one
(that is the id the replace just used — the popup is on screen, so the
next identical re-send must suppress). It is zeroed only in the `Post`
branch, where the new entry waits for `record_shown`.

### Tests

New (in `shown_memory.rs`, against `ShownMemory` directly):

- `test_unshown_post_is_not_suppressed_live`
- `test_unshown_post_is_not_suppressed_after_disconnect`
- `test_shown_post_is_suppressed_live`
- `test_shown_post_is_suppressed_after_disconnect`
- `test_changed_content_replaces_only_what_is_on_screen`

Changed (existing tests that encoded the old rule):

- `test_dedupe_track_post_suppress_replace` — the identical re-send of a
  never-shown notification is now `Post`; the changed-content case with no
  server id is now `Post` instead of `Replace(0)`. The "shown ⇒ Suppress"
  and "shown ⇒ Replace(server id)" halves are kept, with a
  `dedupe_record_shown` in between.
- `test_dedupe_is_per_device_and_link_agnostic`,
  `test_reconnect_resend_suppressed_by_shadow`, `test_shadow_is_per_device`,
  `test_shadow_merge_across_disconnects`,
  `test_shadow_partial_resend_keeps_unarrived_ids` — each now records a
  server id (`dedupe_record_shown`) before the re-send it expects to be
  suppressed. These tests use a plugin with no desktop, so nothing was
  ever shown; under the new rule nothing may be suppressed for them.
- `test_cancel_drops_dedupe_entry` — the "the posted notification must be
  tracked" assertion became `dedupe_size() == 1`. The action can no longer
  tell "tracked but never shown" from "not tracked" (both are `Post` now),
  and the cancel path with a real server id would try to close a popup over
  D-Bus, which this sandbox has no bus for.
- `test_history_eviction_removes_dedupe_key` — same problem, same fix: the
  probe is now the map size. A re-sent evicted id grows the map (it was not
  in it); a re-sent still-present id does not (it was).

Watched fail, before the code (4 failed / 57 passed):

```
---- test_dedupe_track_post_suppress_replace stdout ----
assertion `left == right` failed: an identical re-send of a notification that never appeared must post
  left: Suppress
 right: Post

---- test_unshown_post_is_not_suppressed_live stdout ----
assertion `left == right` failed: a notification that never appeared must post again
  left: Suppress
 right: Post

---- test_unshown_post_is_not_suppressed_after_disconnect stdout ----
assertion `left == right` failed: a notification that never appeared must post again after a disconnect
  left: Suppress
 right: Post

---- test_changed_content_replaces_only_what_is_on_screen stdout ----
assertion `left == right` failed: changed content with no server id must post
  left: Replace(0)
 right: Post
```

### Mutations

| Mutation | Result |
|---|---|
| Drop `replaces_id != 0` from the same-signature condition, in the live map and in the shadow | 8 tests red: `test_shown_post_is_suppressed_live`, `test_shown_post_is_suppressed_after_disconnect`, `test_dedupe_track_post_suppress_replace`, `test_dedupe_is_per_device_and_link_agnostic`, `test_reconnect_resend_suppressed_by_shadow`, `test_shadow_is_per_device`, `test_shadow_merge_across_disconnects`, `test_shadow_partial_resend_keeps_unarrived_ids` |
| Changed content always `Post`s (never `Replace`) | 2 tests red: `test_changed_content_replaces_only_what_is_on_screen`, `test_dedupe_track_post_suppress_replace` |

---

## Step 3 — save and restore across restarts

### The change

`src/plugins/notification/shown_store.rs` (new) owns the file format and
the file I/O:

- `ShownFile { version: u32, entries: Vec<ShownFileEntry> }` and
  `ShownFileEntry { device_id, id, signature, expires_unix }`, serde.
  `SHOWN_FILE_VERSION = 1`. No popup ids, no text, no title.
- `read_shown_file(path) -> Result<Option<ShownFile>, String>`: `Ok(None)`
  when there is no file, `Err` on a read error, a parse error or another
  version.
- `write_shown_file(path, file) -> io::Result<()>`: creates the parent
  directory at mode 0700 if missing, writes `<path>.tmp` at mode 0600,
  `sync_all`s it, renames it over `path`.
- `shown_memory_path_from_env() -> Option<PathBuf>`:
  `$XDG_RUNTIME_DIR/rust-connect/notifications-shown.json` when
  `XDG_RUNTIME_DIR` is set and non-empty, else `None`. In test builds
  (`cfg(any(test, feature = "test-helpers"))`) it always returns `None`,
  so no test can touch the running daemon's file.

`ShownMemory` grew a `path: Option<PathBuf>` (behind a `OnceLock`, set
once) and a `save_lock: Mutex<()>`:

- `load()` reads the file, warns once with the path and the reason if it
  cannot be used, skips expired entries, skips entries whose expiry is
  further ahead than the shadow TTL (counted, one warning), and puts the
  rest into the shadow as
  `ShadowEntry { signature, replaces_id: 0, restored: true, expires: now + remaining }`.
- `save()` takes the save lock and holds it until the rename. The snapshot
  is every live entry with `replaces_id != 0 || restored` (expiry now +
  TTL), then every unexpired shadow entry with `replaces_id != 0 ||
  restored` (its own expiry); the live entry wins on a duplicate key.

Wiring:

- `NotificationPlugin::with_shown_memory(path)` sets the path and loads.
- `loader.rs` chains `.with_shown_memory(shown_memory_path_from_env())`
  onto the existing `with_storage(...)` call.
- The plugin's `on_disconnected` saves after the handover (a disconnect is
  the last moment we know what was on screen); `save_shown_memory()` saves
  at shutdown, and `daemon.rs` calls it next to the SFTP cleanup, before
  the process exits.

`with_shown_memory` takes `self`, not `mut self` as the brief wrote it:
the path goes into a `OnceLock` behind the shared `Arc<ShownMemory>`, so
there is nothing to mutate.

### Tests

New, in `shown_store.rs`:

- `test_read_missing_file_is_not_an_error`
- `test_read_corrupt_file_is_an_error`
- `test_read_unknown_version_is_an_error`
- `test_write_then_read_round_trips`
- `test_saved_bytes_carry_no_content`
- `test_saved_file_is_private_and_its_directory_is_owner_only`

New, in `notification.rs` (`shown_memory_persistence_tests`):

- `test_shown_notification_is_suppressed_after_a_restart` — plugin A
  shows n1 and disconnects; plugin B suppresses the identical re-send and
  posts (not replaces) the changed one.
- `test_a_post_that_never_appeared_is_not_saved` — plugin A tracks n2
  without `record_shown`; plugin B posts it.
- `test_a_restored_entry_survives_a_second_restart` — plugin B suppresses
  n1 and disconnects; plugin C still suppresses it.
- `test_cancel_of_a_restored_notification_has_no_popup_to_close` — `take`
  yields no popup id (None or 0) and the cancel packet does not panic.
- `test_the_saved_memory_holds_no_notification_content` — the saved bytes
  carry neither the title nor the text, and the file is 0600.
- `test_an_implausible_expiry_is_skipped` — an entry with
  `expires_unix: u64::MAX` is skipped, the valid one loads.
- `test_without_a_path_nothing_is_saved` — `save` returns `Ok`, `load`
  does nothing.

Watched fail, before the code. The store's six tests first, with the
functions still unimplemented:

```
---- test_read_corrupt_file_is_an_error stdout ----
panicked at src/plugins/notification/shown_store.rs:51:5:
not yet implemented: read the saved shown-notification memory
...
test result: FAILED. 0 passed; 6 failed; 0 ignored; 0 measured; 1247 filtered out
```

Then the persistence tests, with `load`/`save` still unimplemented — the
seven new ones plus the nine existing shadow tests, because the plugin's
`on_disconnected` now calls `save()`:

```
---- test_shown_notification_is_suppressed_after_a_restart stdout ----
panicked at src/plugins/notification/shown_memory.rs:355:9:
not yet implemented: load the saved shown-notification memory
...
test result: FAILED. 58 passed; 16 failed; 0 ignored; 0 measured; 1186 filtered out
```

### Mutations

| Mutation | Result |
|---|---|
| `save` keeps entries with `replaces_id == 0 && !restored` (never-shown entries are saved) | 1 test red: `test_a_post_that_never_appeared_is_not_saved` |
| `load` restores entries with `restored: false` | 3 tests red: `test_shown_notification_is_suppressed_after_a_restart`, `test_a_restored_entry_survives_a_second_restart`, `test_an_implausible_expiry_is_skipped` |
| Drop the 0600 mode on the saved file | 2 tests red: `test_saved_file_is_private_and_its_directory_is_owner_only` and `test_the_saved_memory_holds_no_notification_content` (`left: 420, right: 384` — 0644 instead of 0600) |
| Drop the far-future skip in `load` | 1 test red, with a panic: `test_an_implausible_expiry_is_skipped` — `panicked at src/plugins/notification/shown_memory.rs:393:34: overflow when adding duration to instant` |

---

## Test counts

| Point | `plugins::notification` | lib total |
|---|---|---|
| Baseline (before Step 1) | 56 | 1242 |
| After Step 1 | 56 | 1242 |
| After Step 2 | 61 | 1247 |
| After Step 3 | 74 | 1260 |

## The claim's own scenario, before and after

The claim: *after a restart, a re-send of a notification we already showed
pops nothing.*

Before — run against the base commit (`40c870e`), with the scenario written
as a test: the first plugin instance shows the notification and disconnects,
then a **brand new plugin instance** (the daemon restarted) sees the phone's
re-send:

```
---- test_restart_makes_the_phone_notification_pop_again stdout ----

assertion `left == right` failed: the re-send must not pop the notification again
  left: Post
 right: Suppress

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1242 filtered out
```

`Post` is the popup coming back — the defect.

After — `test_shown_notification_is_suppressed_after_a_restart`: plugin A
shows n1 and disconnects (saving the memory); plugin B, built on the same
file, sees the identical re-send → `Suppress`, and the changed re-send →
`Post` (no popup id was saved, so there is nothing to replace).

## The three commands

`cargo test --all-features` (run with `NO_PROXY=localhost,127.0.0.1
no_proxy=localhost,127.0.0.1`, because `tests/cli_integration.rs` talks to
a local daemon through the sandbox's proxy):

```
running 1260 tests
test result: ok. 1260 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 30.71s
...
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
     Running tests/clipboard_x11.rs (...)
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s
...
   Doc-tests rust_connect
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.41s

error: 1 target failed:
    `--test clipboard_x11`
```

The one failure is the sandbox's, not the change's: `tests/clipboard_x11.rs`
needs an X display and there is none here
(`backend set must succeed: Internal("xclip exited with exit status: 1")`).
It fails identically on the base commit — the baseline run before any of
this work had the same single failure.

`cargo clippy --all-features --all-targets -- -D warnings`:

```
   Compiling rust-connect v0.2.0 (/tmp/delegate-rust-connect-wip-task-171-v2-brief)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 10.35s
```

(exit 0, no warnings)

`cargo fmt --check`:

```
(exit 0, no output)
```

---

## Critique — blunt

**The rule in Step 2 is wrong about a failed post.** "Suppress only when
`replaces_id != 0`" conflates "the notification server gave us an id" with
"the user saw a popup". `record_shown` is called after `show_async()`
returns a handle, but the server may have shown nothing, or shown it and
then dropped it, or the user may have dismissed it within the five-second
timeout. The dedupe map has no idea. Worse, the entry keeps its
non-zero id for as long as it lives, so a notification the user dismissed
on the desktop is still "shown" as far as the map is concerned, and the
phone's next re-send is suppressed. The old rule ("anything tracked is
shown") was wrong in the other direction; the new rule is wrong in this
one. The truth lives in the notification server, and reading it back would
need the D-Bus watch the brief puts out of scope. `restored` is a third
state that only means "we showed it before a restart", which is a
statement about the past, not about the screen.

**`restored` is a smell: it is a second way of saying "shown".** The
brief adds a boolean to two structures to carry one fact, and then has to
keep it consistent across three code paths (post, disconnect handover,
restore). A cleaner model is a single enum — `NeverShown`, `Shown`,
`ShownBeforeRestart` — where the suppress rule reads as one match instead
of a disjunction over two flags on two structs. The `restored` flag also
survives into places it should not: after a restored entry is re-posted
because the content changed, the entry keeps `restored: true` even though
it is now a live, on-screen notification. Nothing breaks today; the next
person to touch this will trip over it.

**The file lives in `$XDG_RUNTIME_DIR`, so it dies with the session, not
with the machine.** The brief says "after a reboot they pop up once
more", and `$XDG_RUNTIME_DIR` gives exactly that — but for a stronger
reason than the brief gives. On a systemd user unit the runtime directory
is `/run/user/<uid>`, which is cleared when the *session* ends, not when
the machine reboots: a logout/login cycle loses the memory just as a
reboot does. On a desktop that never logs out, it survives a reboot
anyway, because `/run` is a tmpfs that is re-created empty at boot — so
the behaviour is "cleared at boot", which is what was wanted. But the
*directory* is also wiped by `systemd-tmpfiles` or a `tmpfs` remount at
any time, and nothing recreates it except our own write. The daemon
handles that (it creates the directory), so this is fine — but the
brief's stated goal ("as long as the machine has not rebooted") is only
approximately what the implementation delivers, and the difference is not
in the brief's favour.

**The atomic write is not crash-safe in the way it looks.** The bytes go
to `<path>.tmp`, are `sync_all`ed, and are renamed over `path` — but the
*directory* is never synced, so a crash right after the rename can leave
the directory entry unpersisted and the old file back in place. The
window is small and the consequence is only a duplicate popup, but the
write is advertised as atomic and is not durable. `fsync` on the parent
directory is the missing call.

**The file is per-user, not per-daemon, and two daemons will fight.** The
path is `$XDG_RUNTIME_DIR/rust-connect/notifications-shown.json`, with no
instance discriminator, and the temporary file is `<path>.tmp` — a fixed
name. Two daemons on the same user session (a systemd unit and a manual
run, or a leftover process) write the same temporary file, and one
daemon's `remove_file` of the temporary file can pull the other
daemon's half-written file out from under it. `save_lock` serialises
writers inside one process only. A pid-suffixed temporary name would fix
the second half of that; an instance-id in the path would fix the first.

**The save runs on the async thread.** `save_shown_memory` is `async` but
does a blocking write (and an `fsync`) on the tokio worker. The brief
puts "moving the save off the async thread" out of scope, but the scope
decision is not free: a `sync_all` on a slow disk can hold a worker for
tens of milliseconds, and it happens on the shutdown path, where the
daemon is trying to exit. The same applies to the save in
`on_disconnected`, which runs inside the plugin's async disconnect
handler.

**The memory is unbounded in the number of notifications.** The live map
is bounded by the history cap (100), and the shadow is bounded by the
same, but the *saved file* is not: it holds every live entry plus every
shadow entry, and its expiry is 24 hours. A peer that sends thousands of
unique notification ids writes thousands of entries to disk, and the load
reads them all back. The remote peer controls the size of a file the
daemon writes. The dedupe bound test only covers the in-memory maps.

**The suppression window is wrong in one specific case that will show up
in practice.** The memory is saved at disconnect and at shutdown, not on
every change (the brief says saving on every change is out of scope). A
daemon that is `SIGKILL`ed — or that crashes — between the last save and
the restart pops the whole phone list again, which is the exact complaint
this change exists to fix. `SIGTERM` is fine; `SIGKILL` and a panic are
not.

**And the elephant: the re-send is not really the phone's fault.** The
phone re-sends its whole list because KDE Connect's protocol says
"here is everything I have". Every client faces this. kdeconnect-kde
solves it by remembering the last state of each notification *in the
notification server*, not in a side file, which is why its re-sends do not
re-pop: the notification server already knows the id. The dedupe map
here exists because we deliberately drop the notify-rust handle
(`NotificationHandle::on_close` blocks, and it fires on timeout expiry
too — see the comment in `handle_packet`). The real fix — keeping the
handles, or asking the server what it has — was rejected for good
reasons, but it means this whole feature is a workaround around a
decision made elsewhere, and the workaround now has a file format, a
version, a TTL, and a persistence layer. If the handle-keeping decision
is ever revisited, all of this should be deleted, not merged around.

---

## Review round 1 (fix-up 1)

Nine commits, one per item of the fix-up brief, on top of `3c7dc1c`.

| Item | Commit | What it does |
|---|---|---|
| 1 | `72113c2` | A failed replace does not count as shown. |
| 2 | `eabe3cf` | The shadow and the saved file are bounded. |
| 3 | `4794f94` | A clock step back does not drop the memory. |
| 4 | `f4103d4` | A content signature that does not change with the compiler. |
| 5 | `9c2da86` | The atomic write gets a temporary file of its own. |
| 6 | `06c8700` | Saving stays synchronous, and says why. |
| 7 | `271b248` | One function for the memory path. |
| 8 | `4e6cf7a` | The service unit lets the daemon write the memory. |
| 9 | `953883f` | The test-only shadow handle is gone. |

### 1. A failed replace does not count as shown

**What changed.** An entry's `signature` is the content that is ON
SCREEN, and it changes only when a post or a replace succeeds. Before
this item, the changed-content branch wrote the new signature into the
entry as soon as it *decided* to replace: a replace that failed (the
notification server refused it, the bus was gone) left the memory
claiming that the new content was on screen, so the next identical
re-send was suppressed and the user never saw the update.

- the live branch returns `Replace(id)` and leaves the entry alone;
- the shadow branch inserts the shadow's own signature, its server id
  and its `restored` flag;
- `record_shown` takes the signature that was posted and is the only
  place a signature changes. It also clears `restored`: what is on
  screen now is not what was on screen before the restart.

**Why.** The memory exists to answer one question — "did we already pop
this up?" — and the answer has to be about the screen, not about the
intent to post.

**Tests.** `test_a_failed_replace_keeps_the_content_that_is_on_screen`,
`..._after_a_disconnect` and `test_the_saved_file_holds_the_content_that_was_on_screen`
(in `shown_memory.rs`); `test_dedupe_track_post_suppress_replace` was
rewritten to the new rule.

**Watched fail** (the live branch reverted, the API already changed):

```
---- test_dedupe_track_post_suppress_replace stdout ----
assertion `left == right` failed: a replace that did not land must be repeated, not suppressed
  left: Suppress
 right: Replace(42)
---- test_a_failed_replace_keeps_the_content_that_is_on_screen stdout ----
assertion `left == right` failed: a replace that did not land must be repeated, not suppressed
  left: Suppress
 right: Replace(42)
---- test_a_failed_replace_keeps_the_content_that_was_on_screen_after_a_disconnect stdout ----
assertion `left == right` failed: a replace that did not land must be repeated, not suppressed
  left: Suppress
 right: Replace(42)
---- test_the_saved_file_holds_the_content_that_was_on_screen stdout ----
assertion `left == right` failed: the file must hold the content that was on screen
  left: 16993177596579750922
 right: 8186225505942432243
test result: FAILED. 73 passed; 4 failed; 0 ignored; 0 measured; 1186 filtered out
```

**Mutations.**

| Mutation | Result |
|---|---|
| The live branch writes the new signature again | 3 tests red: the two `failed_replace` tests and `test_the_saved_file_holds_the_content_that_was_on_screen` (`left: Suppress, right: Replace(42)`) |
| The shadow branch writes the new signature | 1 test red: `test_a_failed_replace_keeps_the_content_that_was_on_screen_after_a_disconnect` |

### 2. The shadow and the file are bounded

**What changed.**

- `SHADOW_CAP_PER_DEVICE = 500`: the most entries per device the shadow
  (and so the saved file) holds. Past the cap, the soonest-expiring
  entry goes first; a dropped entry only pops up again.
- `cap_device` does the trimming, at the end of the merge in
  `on_disconnected` and after shelving.
- `remove_live_keys` became `shelve_live_keys`: an entry the history
  evicted moves to the shadow instead of vanishing, but only if it is
  worth remembering (`replaces_id != 0 || restored`). The history cap
  bounds what the API serves, not what was on screen.
- `save()` skips an id longer than `MAX_SAVED_ID_LEN = 1024` bytes.

**Why.** The shadow was bounded per disconnect only — three disconnect
cycles with 400 fresh ids each left 1200 entries behind, and the saved
file held every one of them. The peer controls the ids, so both the
shadow and the file needed a ceiling.

**Tests.** `test_the_shadow_stays_bounded_across_disconnects` and
`test_a_too_long_id_is_not_saved` (in `shown_memory.rs`);
`test_an_evicted_shown_id_still_suppresses` (in `notification.rs`);
`test_shadow_map_stays_bounded_under_unique_id_flood` now measures
against `SHADOW_CAP_PER_DEVICE` and says why in its doc comment.

**Watched fail:**

```
---- test_an_evicted_shown_id_still_suppresses stdout ----
assertion `left == right` failed: an id evicted from the history must still suppress: it was on screen
  left: Post
 right: Suppress
---- test_the_shadow_stays_bounded_across_disconnects stdout ----
the shadow of one device must stay bounded (cycle 1, got 800)
---- test_a_too_long_id_is_not_saved stdout ----
the id past the limit must not be saved
test result: FAILED. 77 passed; 3 failed; 0 ignored; 0 measured; 1186 filtered out
```

**Mutation.** Dropping the `cap_device` call in `on_disconnected`:
1 test red — `test_the_shadow_stays_bounded_across_disconnects`
("the shadow of one device must stay bounded (cycle 1, got 800)").

### 3. A clock step back does not drop the memory

**What changed.** An entry whose expiry was further ahead than the
shadow TTL is no longer skipped on load: its remaining time is clamped
to the TTL, and the `skipped` counter and its warning are gone. The
comment now says what the clamp is for.

**Why.** A clock that stepped back between the save and the load
produces exactly that file, and skipping the entry dropped the whole
memory: every notification the phone still holds popped up again.

**Tests.** `test_an_implausible_expiry_is_clamped_not_skipped` (which
replaced `test_an_implausible_expiry_is_skipped`, whose expectation
this item inverted) and `test_an_expiry_at_the_end_of_time_is_clamped`.

**Watched fail:**

```
---- test_an_implausible_expiry_is_clamped_not_skipped stdout ----
assertion `left == right` failed: both entries must load: a clock that stepped back must not drop the memory
  left: 1
 right: 2
---- test_an_expiry_at_the_end_of_time_is_clamped stdout ----
assertion `left == right` failed: the entry must load, clamped to the shadow TTL
  left: 0
 right: 1
test result: FAILED. 79 passed; 2 failed; 0 ignored; 0 measured; 1186 filtered out
```

**Mutation.** Restoring the skip: both tests red, with the counts
above.

### 4. A signature that does not change with the compiler

**What changed.** `content_signature` is FNV-1a 64 over the bytes of
the app name, a `0xFF` byte, the title, a `0xFF` byte and the text.
`0xFF` never occurs in UTF-8, so the separator is unambiguous. The
saved file is version 2 now; a version-1 file (which used
`DefaultHasher`) is ignored like any other version.

**Why.** The value is written to disk and read back after a restart,
and `DefaultHasher` may change between Rust releases: after a toolchain
upgrade the saved memory said "different content" about a notification
the user is still looking at, and every one of them popped up again.

**Tests.** `test_content_signature_is_pinned` pins four values.

**Watched fail:**

```
---- test_content_signature_is_pinned stdout ----
assertion `left == right` failed
  left: 2545130394888487330
 right: 763862646787557219
```

**Mutation.** Dropping the separators: the test is red (`left:
14695981039346656037`), and the two field-boundary cases ("ab" with an
empty title, "a" with the title "b") hash the same bytes — they
collide.

### 5. The temporary file

**What changed.** The atomic write goes through
`<path>.<pid>.<n>.tmp`, where `<n>` comes from a process-wide
`AtomicU64`. The file is opened with `create_new` (mode 0600), so a
name that is taken — a leftover file, a planted symlink — is an error
and never a target. The pre-write `remove_file` is gone. A failed
write, sync or rename removes the temporary file the write created.

**Why.** The fixed `<path>.tmp`, opened with create+truncate, followed
a symlink planted at that name and wrote through it, and two daemons of
the same user fought over the one name.

**Tests.** `test_two_writes_in_a_row_leave_no_temporary_file` and
`test_a_symlink_at_the_temporary_name_is_not_written_through` (which
plants a symlink at the name the next write would use, via a
`#[cfg(test)]` helper, and checks that the file it points at is
untouched and the write returned `AlreadyExists`).
`test_saved_bytes_carry_no_content` is deleted — it could not fail,
and `test_the_saved_memory_holds_no_notification_content` covers the
invariant.

**Watched fail** (the old fixed temp name and the old open restored):

```
---- test_a_symlink_at_the_temporary_name_is_not_written_through stdout ----
the write must refuse a symlink at its temporary name: ()
test result: FAILED. 6 passed; 1 failed; 0 ignored; 0 measured; 1262 filtered out
```

`test_two_writes_in_a_row_leave_no_temporary_file` was green before
this item as well: the old code removed its temporary file before each
write, so it never left one behind either. It is a guard, not a
witness.

**Mutation.** Opening the temporary file with create+truncate again (so
it follows a symlink): the symlink test is red with the same message.

### 6. Saving stays synchronous, and says why

**What changed.** `save_shown_memory` is a plain function now (it
awaited nothing); `daemon.rs` drops the `.await`. `ShownMemory::save`'s
doc says why that is fine: the file lives in `$XDG_RUNTIME_DIR`, a
tmpfs, so the write and the fsync touch no disk. Two comments that
said something the code does not do were fixed: the skip in `save()`
(a restored entry IS kept, so it survives a second restart) and the
popup id in `load()` (it is not saved because the file must never be
able to close an arbitrary popup on the user's notification server).

**Tests.** `test_a_graceful_restart_while_connected_keeps_the_memory`
— plugin A shows n1, saves with no disconnect, plugin B on the same
file suppresses the re-send. Nothing covered the graceful-restart path
before this item: the old suite only ever saved through
`on_disconnected`.

**Watched fail** (the test written against the synchronous API, before
the API changed):

```
warning: unused implementer of `futures::Future` that must be used
---- test_a_graceful_restart_while_connected_keeps_the_memory stdout ----
assertion `left == right` failed: a graceful restart must not pop what was already on screen
  left: Post
 right: Suppress
```

**Mutation.** Making `save_shown_memory` a no-op: the test is red with
the same two values.

### 7. The memory path

**What changed.** `shown_memory_path(runtime_dir)` is a pure function:
`None` or an empty directory means there is nowhere to put the memory,
otherwise it is `<dir>/rust-connect/notifications-shown.json`.
`shown_memory_path_from_env` calls it with `XDG_RUNTIME_DIR` and warns
(`notification_memory_unavailable`) when there is nowhere to put the
memory — before, the daemon forgot it silently.

**Tests.** `test_the_memory_path_is_inside_the_runtime_directory`.

**Watched fail.** The function did not exist, so the test did not
compile:

```
error[E0425]: cannot find function `shown_memory_path` in this scope
   --> src/plugins/notification/shown_store.rs:216:13
error: could not compile `rust-connect` (lib test) due to 3 previous errors
```

**Mutation.** Dropping the `rust-connect` directory from the path: the
test is red (`left: Some("/run/user/1000/notifications-shown.json")`,
`right: Some("/run/user/1000/rust-connect/notifications-shown.json")`).

### 8. The service unit

**What changed.** The unit creates the memory directory before the
sandbox forms and lets the daemon write there:

```
ExecStartPre=+/usr/bin/install -d -m 0700 %t/rust-connect
ReadWritePaths=%h/.local/share/rust-connect %h/Downloads %t/rust-connect
```

**Why.** Under the unit the memory was lost at every start: the
sandbox did not allow the write, and the directory did not exist before
the namespace formed.

**Tests.** `test_the_unit_lets_the_daemon_write_the_notification_memory`
in `tests/packaging_lint.rs`.

**Watched fail:**

```
---- test_the_unit_lets_the_daemon_write_the_notification_memory stdout ----
ReadWritePaths must include %t/rust-connect
test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
```

**Mutation.** Dropping `%t/rust-connect` from `ReadWritePaths`: the
test is red with the same message.

### 9. The test cleanup

**What changed.** The `#[cfg(test)] dedupe_shadow` field and its two
initialisers are gone; the TTL test asks the memory for its shadow map
(`plugin.shown.shadow_map()`). The cancel test now says what it means
to say: restore n1, re-send it (suppressed, so the entry is live),
cancel it through `handle_packet` — no panic, nothing to close — and
re-send it again: it posts, because the cancel forgot it.

**Mutations.**

| Mutation | Result |
|---|---|
| The cancel path stops taking the dedupe entry | 1 test red: `test_cancel_of_a_restored_notification_has_no_popup_to_close` (`left: Suppress, right: Post`) |
| The TTL test seeds a map of its own | 1 test red: `test_shadow_entry_expires_after_ttl` (`left: 0, right: 1`) |

### Test counts

| Point | `plugins::notification` | lib total |
|---|---|---|
| Before this lane (`3c7dc1c`) | 74 | 1260 |
| After this lane | 85 | 1271 |

Fourteen test functions were added, two removed (one replaced, one
deleted because it could not fail). The integration test
`tests/packaging_lint.rs` went from 2 to 3.

### The three commands

`cargo test --all-features` (with `NO_PROXY=localhost,127.0.0.1
no_proxy=localhost,127.0.0.1`, because `tests/cli_integration.rs`
talks to a local daemon through the sandbox's proxy):

```
running 1271 tests
test result: ok. 1271 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 30.63s
...
     Running tests/clipboard_x11.rs (...)
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
...
   Doc-tests rust_connect
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.41s

error: 1 target failed:
    `--test clipboard_x11`
```

The one failure is the sandbox's, not the change's:
`tests/clipboard_x11.rs` needs an X display and there is none here
(`backend set must succeed: Internal("xclip exited with exit status: 1")`).
It fails the same way on the base commit; the run above was made with
`--no-fail-fast`, so every other target is green:

```
test result: ok. 41 passed; ...   (tests/api_integration.rs)
test result: ok. 15 passed; ...   (tests/cli_integration.rs)
test result: ok. 3 passed; ...    (tests/packaging_lint.rs)
test result: ok. 41 passed; ...   (tests/protocol_integration.rs)
```

`cargo clippy --all-features --all-targets -- -D warnings`:

```
   Compiling rust-connect v0.2.0 (/tmp/delegate-rust-connect-wip-task-171-v2-fixup-brief)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 11.95s
```

(exit 0, no warnings)

`cargo fmt --check`:

```
(exit 0, no output)
```

### Critique — blunt (fix-up 1)

**The fix-up makes the memory bigger, and the memory is the thing that
was wrong.** Item 2 shelves every history eviction into the shadow, so
the shadow now holds up to 500 entries per device — five times what the
100-entry history cap allows — and the live map's 100 entries are on
top of that. The daemon now remembers up to 600 notification ids per
paired device, none of which the API can show the user. The cap bounds
the memory; it does not make it small, and the entries it drops are the
oldest, which is exactly the set the user is most likely to still care
about.

**`restored` is still a second way of saying "shown", and this lane
made it worse.** The v2 critique called the flag a smell; item 1 added
a third thing for it to be inconsistent with (the shadow branch now
copies the shadow's `restored` into the live map, while the live branch
leaves the entry alone). The flag's meaning now depends on which branch
an entry came through, and nothing tests the combination
(`restored: true` with a server id is unreachable today, but only by
accident: `record_shown` clears the flag, and `load` never sets a
server id). A single enum — `NeverShown`, `Shown`, `ShownBeforeRestart`
— would make every one of these rules a match instead of a
disjunction over two flags on two structs.

**The temporary file now blocks the save after a crash.** `create_new`
is the right answer for "a planted symlink must not be followed", but
the temporary name is `<pid>.<counter>` and the counter restarts at 0
in every process: if the kernel hands the next daemon the same pid,
its first write lands on the name the crashed daemon left behind, the
write fails with `AlreadyExists`, and the memory is not saved. The old
code removed the leftover (at the price of following symlinks). The
right answer is a name that cannot repeat — a random component — not a
counter that resets.

**The clamp is a band-aid over a wall-clock file.** The file stores an
absolute expiry and is read against the wall clock, so the memory's
contents depend on the clock at load time in a way nobody can see: a
file that claims "expires in one second" is dropped, the same file
read one second earlier is kept. Storing an *age* ("shown 3 hours
ago") instead of an expiry would make the file immune to an NTP step
entirely, and the clamp would not be needed.

**The live map's entries are re-dated on every save.** `save()` gives
every live entry a fresh `now + TTL`, while the shadow's entries keep
their own expiry. So the file's live half never expires as long as the
daemon runs and the entry stays live — the 24-hour TTL bounds the
shadow, not the live map. A daemon that runs for a week and sees the
same id every hour keeps that id in the file for a week.

**The unit change is mostly symbolic.** `%t` is the user's own runtime
directory, which is 0700 anyway, so `ReadWritePaths=%t/rust-connect`
grants the daemon write access to a place it already owns. The
`ExecStartPre` line is the part that matters (the directory must
exist before `ProtectSystem=strict` forms the namespace) — but the
daemon also creates the directory itself at 0700, so there are now two
mechanisms that must agree about a directory neither of them owns.

**The signature is stable across Rust releases and unstable across
this program's releases.** Nothing ties the file version to the hash:
change what goes into the signature (say, the icon hash) and every
saved file silently means something else, with no test that says "the
signature changed, so the version must change". The version bump
worked by hand this time; nothing keeps it honest next time.

**And the elephant is the same one.** This is still a side file that
re-implements what the notification server already knows: it now has a
version, a per-device cap, a TTL, a length limit, a stable hash, a
pid-suffixed temporary name, a service unit line and a clamp. Every
item in this round was a real defect, and every one of them is a
symptom of the same design: the daemon throws away the notify-rust
handle (because `NotificationHandle::on_close` blocks and fires on
timeout too) and then has to remember, on its own, what it already
showed. Fixing the handle would delete this file, the format, the
cap and the review.

---

## Review round 2 (fix-up 2)

Ten commits on top of `fb043b4`: nine, one per item of the fix-up
brief, and one test that the move in item 5 left unwatched.

| Item | Commit | What it does |
|---|---|---|
| 1 | `59e8975` | `track()` never rewrites a known entry. |
| 2 | `a35622c` | A cancel finds a popup the shadow holds. |
| 3 | `b676eef` | Only what was on screen enters the shadow. |
| 4 | `fe2aa55` | The bounds hold everywhere. |
| 5 | `3526e84` | The save and load code moves to `shown_memory/persist.rs`. |
| 6 | `ef86982` | The temporary file and the directory it lives in. |
| 7 | `8cf778e` | The memory path must be absolute. |
| 8 | `f7e2328` | The unit must create the memory directory outside the sandbox. |
| 9 | `02af5e3` | The words say what the code does. |
| — | `06acde6` | A test for the save path's last line of defence. |

The rule every item serves: an entry's `signature` describes what is
ON SCREEN when `replaces_id != 0` or `restored` is true. Otherwise it
is the content last tried, and it suppresses nothing — there is no
popup on screen to suppress. `track()` never changes an existing
entry's signature; only `record_shown` does, after a post or a replace
succeeded.

### 1. track() never rewrites a known entry

**What changed.** The four match arms of `track()` are one pure
function, `action_for(on_screen, replaces_id, restored, signature)`:
the same content suppresses only when something is on screen to
suppress, other content replaces the popup we have, and a popup we do
not have means a post.

The live entry is never modified. A live hit returns the action and
nothing else. A shadow hit copies the shadow's own signature, server id
and restored flag into the live map, and the action is computed from
those. Before, the shadow-hit branch wrote the *incoming* signature
into the live map: the memory stopped describing what the user could
see, and the content that was on screen posted a second popup on the
next re-send.

An id past `MAX_REMEMBERED_ID_LEN` is not remembered at all: the peer
controls the id, and a longer one would grow the memory without bound.
The constant is renamed from `MAX_SAVED_ID_LEN` — the limit is on what
is remembered, not only on what is written.

**Why.** The memory exists to answer one question — "did we already pop
this up?" — and the answer has to be about the screen, not about the
intent to post.

**Tests.** `test_track_does_not_rewrite_what_the_memory_knows` (a
restored entry keeps its signature, and the content that was on screen
still suppresses) and `test_a_never_shown_entry_suppresses_nothing`.

**Watched fail** (the test written before the code):

```
---- test_track_does_not_rewrite_what_the_memory_knows stdout ----
assertion `left == right` failed: track must not rewrite the signature of a known entry
  left: 16993177596579750922
 right: 8186225505942432243
```

**Mutations.**

| Mutation | Result |
|---|---|
| The branch that fills the live map writes the incoming signature on changed content with `replaces_id == 0` | 2 tests red: `test_track_does_not_rewrite_what_the_memory_knows` and `test_the_saved_file_holds_the_content_that_was_on_screen` |
| The live hit writes the incoming signature on changed content with `replaces_id == 0` | 1 test red: `test_track_does_not_rewrite_what_the_memory_knows` (`left: 3102445089172487244`) |

The brief named the second mutation and said it must make the first
test red. It did not: a live entry with `replaces_id == 0` suppresses
nothing, so rewriting its signature changed nothing that the suite
could see — until the test was extended with a live hit of *changed*
content, which the first version of the test did not have. The first
mutation is the one the test watches, and it is the same defect on the
shadow path: both write the incoming signature into the live map.

### 2. A cancel finds a popup the shadow holds

**What changed.** A cancel asks the notification server to close the
popup the phone named. The entry that knows the server id is not always
live: the history eviction shelves it, and a disconnect hands it over to
the shadow. `take()` looked at the live map only, so the cancel found
no popup to close and the popup stayed on the screen.

`take()` now falls back to the shadow: the live entry's server id when
it has one, otherwise the shadow's, and `Some(0)` when an entry existed
but named no popup. Both entries are removed either way, so a cancel
still forgets the notification completely.

**Why.** A popup the user can still see is a popup a cancel has to
close, whichever map remembers it.

**Tests.** `test_a_cancel_finds_a_popup_the_shadow_holds` (the history
eviction shelves the entry) and
`test_a_cancel_finds_a_popup_the_shadow_holds_after_a_disconnect` (the
disconnect hands it over).

**Watched fail:**

```
---- test_a_cancel_finds_a_popup_the_shadow_holds stdout ----
  left: None
 right: Some(42)
---- test_a_cancel_finds_a_popup_the_shadow_holds_after_a_disconnect stdout ----
  left: None
 right: Some(42)
```

**Mutation.** Dropping the shadow fallback: both tests red with the
same two values.

### 3. Only what was on screen enters the shadow

**What changed.** A disconnect handed every live entry over to the
shadow, including the ones whose post never landed. Nothing was on
screen for those, so remembering them is waste — and the shadow's cap
spends that waste on a notification that pushes a notification that WAS
on screen out: the 500 shown notifications lose their place to 100 that
were never seen, and the phone's re-send pops them again.

`on_disconnected()` now moves the entries worth remembering — a shown
one or a restored one — the rule the history eviction and the saved file
already use. The rest go with the live map. The lock-order comment now
says the rule as it is: live before shadow, everywhere, and here the
live guard is dropped before the shadow is taken.

**Tests.** `test_only_what_was_on_screen_enters_the_shadow` (500
shown, 100 never shown, two disconnects: the shadow holds 500, and
every one of them still suppresses), and
`test_shadow_map_stays_bounded_under_unique_id_flood` now expects an
empty shadow after the disconnect — nothing in that test ever reached
the desktop.

**Watched fail:**

```
---- test_only_what_was_on_screen_enters_the_shadow stdout ----
assertion `left == right` failed: a notification that was on screen must still suppress
  left: Post
 right: Suppress
```

**Mutation.** Merging every entry again: 2 tests red —
`test_only_what_was_on_screen_enters_the_shadow` (above) and
`test_shadow_map_stays_bounded_under_unique_id_flood` (`left: 100,
right: 0`).

### 4. The bounds hold everywhere

**What changed.** The shadow was capped, but nothing else was.

- `save()` caps the merged entries per device at `SHADOW_CAP_PER_DEVICE`,
  keeping the ones that are forgotten last (the largest expiry). The
  file held the live map and the shadow together, so a peer that sent
  500 ids and then 100 more wrote 600 entries for one device.
- `load()` skips an id past `MAX_REMEMBERED_ID_LEN` and caps each
  device it loaded: the peer wrote that file.
- `cap_device()` is linear now: it collects the device's `(expiry,
  key)` pairs, sorts them and drops the excess in one pass, instead of
  rescanning the map for every entry it drops.
- `load()` delegates to `restore()`, so both stay inside the 50-line
  budget.

**Why.** The memory the daemon holds was bounded by the peer, which is
the one thing it must not be.

**Tests.** `test_the_saved_file_is_bounded_per_device`,
`test_a_file_with_too_many_entries_is_capped_on_load`,
`test_a_too_long_id_is_not_loaded` and
`test_a_too_long_id_is_not_remembered`.

**Watched fail:**

```
---- test_the_saved_file_is_bounded_per_device stdout ----
assertion `left == right` failed: the file must hold at most the cap for one device
  left: 600
 right: 500
---- test_a_file_with_too_many_entries_is_capped_on_load stdout ----
assertion `left == right` failed: the shadow must be capped per device
  left: 600
 right: 500
---- test_a_too_long_id_is_not_loaded stdout ----
assertion `left == right` failed: an id past the limit must not be loaded
  left: 1
 right: 0
```

**Mutations.**

| Mutation | Result |
|---|---|
| Drop the cap in `save` | 1 test red: `test_the_saved_file_is_bounded_per_device` (`left: 600, right: 500`) |
| Drop the cap in `load` | 1 test red: `test_a_file_with_too_many_entries_is_capped_on_load` (`left: 600, right: 500`) |
| Drop the length check in `load` | 1 test red: `test_a_too_long_id_is_not_loaded` (`left: 1, right: 0`) |

### 5. The save and load code moves to shown_memory/persist.rs

**What changed.** The shown-notification memory had two jobs: it
remembers what was shown, and it writes a file. The file format, the
atomic write and the path belong to the store; what is worth
remembering belongs to the memory. `load`, `save` and `unix_now` move
into the child module `shown_memory/persist.rs`, as `impl ShownMemory`
— a child module sees the parent's private fields.
`cap_device` stays in `shown_memory.rs`: it is shadow logic.

`save()` is split so that no function passes 50 lines: `saved_entries()`
builds the live ∪ shadow union, `live_entries()` and `shadow_entries()`
say which entries each half contributes, `cap_saved()` bounds the
result per device, and the write is the last step. The rules are the
rules of before.

`save_logged()` is new: it saves and reports a failure with the path
and the event name, so the two plugin call sites (`save_shown_memory`
and `on_disconnected`) do not each carry their own warning.

**Why.** One file, one job — and the file that describes what was
shown had grown a second one.

**Tests.** The five tests of the save and the load moved with the code
into `persist.rs`. No test changed, and the counts are the same. One
test was added (`06acde6`): see the mutations below.

**Mutations.** The point of a move is that the moved code is still
covered.

| Mutation | Result |
|---|---|
| The saved file drops the live map's half | 3 tests red: `test_the_saved_file_holds_the_content_that_was_on_screen`, `test_a_graceful_restart_while_connected_keeps_the_memory` and `test_a_too_long_id_is_not_saved` |
| The "never shown is not saved" rule in `live_entries()` is broken | **No test went red** — item 3 made it invisible: a disconnect drops what was never shown before the save runs, so the filter has nothing left to filter |
| The shadow wins on a duplicate key | **No test went red** — the rule is uncovered |
| The saved file keeps ids past the limit | **No test went red** — item 1 made it invisible: `track()` refuses such an id, so it never reaches the live map |

The last two rows are the honest answer to "is the moved code still
watched?", and they are not a reason to drop the filters: they are the
last line of defence, and items 1 and 3 enforce the same rules where
the entries come from. `06acde6` adds the witness the suite lacked: it
seeds the shadow with an expired entry and an id past the limit — the
two an ordinary run cannot produce — and says that neither reaches the
file. With the expiry check and the length check removed from the
saved entries, that test is red.

### 6. The temporary file and the directory it lives in

**What changed.** Three things about the write of the memory file.

The temporary file's name was `<path>.<pid>.<n>.tmp`, and the counter
restarts at 0 in every process: a crash between the create and the
rename left the file behind, and a later daemon that got the same pid
landed on the same name — the write failed with `AlreadyExists` and the
memory was not saved. The name now carries the wall-clock nanoseconds
too, so a later daemon cannot collide with the leftover.

The `fsync` is gone. The file must survive the process, not a power
loss: it lives in the runtime directory, a tmpfs, which a reboot
empties anyway. The docs said "flushed to disk"; they now say what the
write actually promises.

The directory the memory lives in is owner-only even when it was
already there: the file is as private as the folder it sits in, and a
folder left at 0755 by something else made the memory readable by
every user on the machine. A missing directory is created one level
deep, not as a tree.

The symlink test plants its symlink at a fixed name and calls
`open_private_new` on it, instead of guessing the name the next write
would use.

**Tests.** `test_an_existing_directory_is_made_owner_only`.

**Watched fail:**

```
---- test_an_existing_directory_is_made_owner_only stdout ----
assertion `left == right` failed: the directory must be owner-only
  left: 493
 right: 448
```

(493 is 0755, 448 is 0700.)

**Mutation.** Skipping the `chmod` of an existing directory: the same
test red with the same two values.

### 7. The memory path must be absolute

**What changed.** A relative runtime directory put the memory file
wherever the daemon's working directory happened to be. The next start
— in a different directory — would not find it, and the memory would
be lost without a word.

`shown_memory_path()` returns `None` for a relative runtime directory,
and `shown_memory_path_from_env()` reads the environment only in the
non-test branch: a test build must not touch the running daemon's
file, and must not read its environment either.

**Tests.** `test_the_memory_path_must_be_absolute`.

**Watched fail:**

```
---- test_the_memory_path_must_be_absolute stdout ----
  left: Some("relative/dir/rust-connect/notifications-shown.json")
 right: None
```

**Mutation.** Dropping the absolute check: the same test red with the
same two values.

### 8. The unit must create the memory directory outside the sandbox

**What changed.** The lint checked that the unit has an `ExecStartPre=`
line that creates the memory directory. It did not check the `+`:
without it the command runs inside the sandbox, where the runtime
directory is not writable, and the unit dies with status=226/NAMESPACE
— the memory is lost at every start, which is the thing the line is
there for.

The check now requires `ExecStartPre=+`, and a second test runs it
against a copy of the unit without the `+` to prove that it fails
there.

**Tests.** `test_the_lint_catches_a_unit_that_creates_the_directory_inside_the_sandbox`
(in `tests/packaging_lint.rs`).

**Watched fail** (the check before it was tightened):

```
---- test_the_lint_catches_a_unit_that_creates_the_directory_inside_the_sandbox stdout ----
the lint must catch a unit that creates the memory directory inside the sandbox
```

### 9. The words say what the code does

**What changed.** Four comments that no longer described the code.

- `dedupe_track`'s doc said the map "records INTENT ... consistent,
  never a double-post". The rule is the other way round: the signature
  says what is ON SCREEN when the server gave us a popup id or the
  entry was restored, and a tracked-but-never-shown entry suppresses
  nothing, so a failed post is retried rather than swallowed.
- The saved file's signature said it was "useless for reconstructing
  what was said". The file holds no text, but the hash is unkeyed: a
  guessed app name, title and text can be checked against it. The file
  is as private as the folder it lives in.
- The pinned-signature test now says that a change to those values must
  bump `SHOWN_FILE_VERSION`: the saved file says what was on screen,
  and a file written by another version means something else.
- `DEDUPE_SHADOW_TTL` now says that the in-memory TTL runs on the
  monotonic clock, which stops during suspend, while the saved file
  uses wall-clock time: a restart after a long suspend can forget
  entries the running daemon would still hold.

**Tests.** None: this item changes comments only, and the behaviour it
describes is the behaviour of items 1 to 4.

### The line counts

| File | Production lines (before `mod tests`) | Total |
|---|---|---|
| `src/plugins/notification/shown_memory.rs` | 455 | 800 |
| `src/plugins/notification/shown_memory/persist.rs` | 223 | 459 |
| `src/plugins/notification/shown_store.rs` | 229 | 463 |

The longest production functions: `track()` 45 lines, `restore()` 43,
`shelve_live_keys()` 41, `on_disconnected()` 37. Before this round,
`save()` was 73 lines and `shown_memory.rs` held 583 production lines.

### Test counts

| Point | `plugins::notification` | lib total |
|---|---|---|
| Before this lane (`fb043b4`) | 85 | 1271 |
| After this lane | 97 | 1283 |

Thirteen test functions were added (twelve in the notification plugin,
one in `tests/packaging_lint.rs`), none was removed, and two changed:
the shadow-bound test now expects an empty shadow after a disconnect,
and the symlink test plants its symlink at a fixed name instead of
guessing the next write's.

### The three commands

`cargo test --all-features` (with `NO_PROXY=localhost,127.0.0.1
no_proxy=localhost,127.0.0.1`, because `tests/cli_integration.rs`
talks to a local daemon through the sandbox's proxy):

```
running 1283 tests
test result: ok. 1283 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 30.93s
...
   Running tests/packaging_lint.rs (...)
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
...
   Running tests/clipboard_x11.rs (...)
test x11_backend_roundtrips_with_independent_xclip ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s
...
   Doc-tests rust_connect
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.39s

error: 1 target failed:
    `--test clipboard_x11`

```

`cargo clippy --all-features --all-targets -- -D warnings`:

```
   Compiling rust-connect v0.2.0 (/tmp/delegate-rust-connect-wip-task-171-v2-fixup2-brief)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 10.60s

```

`cargo fmt --check`:

```
(exit 0, no output)

```


## Critique — blunt (fix-up 2)

**Ten items of fix-up for a side file that should not exist.** The
notification server already knows which notification it showed and under
which id; kdeconnect-kde asks it, and its re-sends do not re-pop. This
daemon drops the notify-rust handle (because `NotificationHandle::on_close`
blocks and fires on timeout too), so it has to remember on its own what
it showed — and every round of review adds a rule to that memory: a
version, a per-device cap, a TTL, a stable hash, a pid-and-nanos
temporary name, an absolute path, a directory mode, a cancel that looks
in the shadow. The next round will add one more reason a popup was not
closed. If the handle decision is ever revisited, all of it goes.

**The rule says "what is on screen", and the daemon cannot know that.**
`record_shown` runs when `show_async()` returns a handle: the server
may have shown nothing, may have shown it and dropped it, and the user
may have dismissed it inside the five-second timeout. `replaces_id != 0`
means "the server handed us an id", not "the user sees a popup". The
round-2 rule is honest about what the memory knows — the last content
tried suppresses nothing — and that is an improvement, but the docs
still say "what is on screen" where the truth is "what we posted last
and were not told otherwise". `restored` is still a second way of
saying "shown", and it is now load-bearing in four places: the
suppress condition, the shadow filter, the save filter, the load. One
enum (`NeverShown`, `Shown`, `ShownBeforeRestart`) would make each of
them a match instead of a disjunction over two flags.

**The cap's tie-break is arbitrary, and the tests cannot see it.** The
shadow's entries of one disconnect share an expiry, so which 500 of
600 survive is decided by the hash map's iteration order. The test
asserts the count (500) and not which entries survived. A save while
connected re-dates every live entry to `now + TTL`, so at the cap the
live entries displace the shadow's — the file quietly loses up to 100
remembered notifications per save, and nothing says so.

**The privacy claim is weaker than the file's mode.** "Owner-only" is
not private: every process of that user can read a 0600 file, and the
daemon runs as an ordinary user outside the systemd unit's sandbox. The
hash is unkeyed, so a guessed app name, title and text can be checked
against it. The file's real protection is the same as the phone's
lock screen — none, from the user's own processes. The round-2 doc now
says so, which is the right fix for a claim that was wrong; the claim
that the memory needs no more protection than that is not.

**Dropping the fsync is right, but for the wrong reason.** The argument
is "the file lives in a tmpfs". Nothing in the code checks that:
`XDG_RUNTIME_DIR` is whatever the environment says, and a user who
points it at a directory on a spinning disk gets an unsynced write. The
real reason the fsync was theatre is the one the earlier critique
found: the parent directory was never synced either, so the rename was
never durable anyway. Dropping it is correct; the tmpfs is an
assumption, not a fact the code establishes.

**The unit lint reads a file; it does not run systemd.** The `+` in
`ExecStartPre=+` is what keeps the directory creation out of the
sandbox, and the failure it prevents (status=226/NAMESPACE) was found
live, on a fresh install, not in CI. The lint now requires the `+` and
proves it fails without it, which is the most a text lint can do.

**What no test here covers.** Two daemons of the same user: the rename
is atomic, so the last writer wins and the other's memory is gone —
the pid-and-nanos name keeps them from corrupting each other's
temporary file, and nothing keeps them from overwriting each other's
memory. A `SIGKILL`: the file is stale, and the memory claims "shown"
for popups the user dismissed before the crash. A reboot: the tmpfs is
empty, the memory is gone, and the phone's list pops once more. A
clock step backwards between a save and a load: the entries are
clamped, not dropped, but the clamp is to the TTL, so the memory
silently ages. And the fix-up leaves the save schedule alone — the
memory is written at a disconnect and at shutdown, never on a change —
so the daemon that is killed keeps popping the whole list, which is the
complaint this whole feature exists for.

---

## Corrections to the record above

**The critique's claim that a changed restored notification keeps
`restored: true` is wrong.** It reads: "after a restored entry is
re-posted because the content changed, the entry keeps `restored: true`
even though it is now a live, on-screen notification." For the code as
it stood at `3c7dc1c` that did not happen: every changed-content branch
wrote `restored: false` — the live branch inserted a fresh entry with
the flag cleared, and the shadow branch did the same. A re-posted
restored entry was a normal entry. (The branches changed again in this
round, item 1: the live branch with a server id now leaves the entry
alone. The outcome is the same — a changed-content entry never carries
`restored: true` onto the screen — but for a different reason, and the
claim in the critique was wrong when it was written.)

**The shadow was not bounded by the history cap.** The critique of the
shadow says its "keyspace mirrors the live map's ... which is bounded by
history eviction coupling, so merge-on-disconnect adds at most the
live-map size for the disconnecting device", and the bound test above
asserts `shadow <= MAX_NOTIFICATION_HISTORY`. That was true per
disconnect and false in total: the shadow kept every device's entries
across every disconnect, so three cycles of 400 fresh ids left 1200
entries behind — and the saved file held all of them. The "memory is
unbounded in the number of notifications" point in the same critique
was right about the file and wrong about the shadow's ceiling. The
shadow is now capped per device (`SHADOW_CAP_PER_DEVICE`), and the
bound test measures that instead.

**The bound test's own doc comment was wrong for the same reason.** It
explained the shadow's ceiling as the history cap's ("its keyspace
mirrors the live map's ... which is bounded by history eviction
coupling, so merge-on-disconnect adds at most the live-map size for
the disconnecting device") — a bound that holds for one disconnect and
for no sequence of them. In that particular test the entries are never
shown, so the history eviction shelves nothing and the shadow is empty
until the disconnect merges the live map in; the pre-disconnect
assertion still holds. The test now measures against the per-device
cap and says so in its doc comment.

**The header's commit hashes are not this branch's.** The table at the
top of this record names `37ecba4`, `bca9bd6` and `15657ae` for the
three steps of the v2 work. None of them is an ancestor of this
branch: `git merge-base --is-ancestor` says no for all three, and
`git branch -a --contains` names no branch for any of them — they are
dangling objects in this clone, left behind by the lane that wrote
them. The same three steps are here as `f53c6ce` ("move the
shown-notification memory into its own module"), `9902900` ("suppress
only what is actually on screen") and `a206928` ("remember shown
notifications across restarts"), and all three ARE ancestors of this
branch:

```
$ git merge-base --is-ancestor 37ecba4 HEAD ; echo $?
1
$ git merge-base --is-ancestor f53c6ce HEAD ; echo $?
0
$ git log --oneline -1 f53c6ce
f53c6ce refactor(notification): move the shown-notification memory into its own module
$ git log --oneline -1 9902900
9902900 fix(notification): suppress only what is actually on screen
$ git log --oneline -1 a206928
a206928 feat(notification): remember shown notifications across restarts
```

**`cap_device` drops the soonest-to-expire, not the oldest.** The
critique of the shadow's cap above says "the entries it drops are the
oldest, which is exactly the set the user is most likely to still care
about". The code sorts by `expires` and drops the first entries past
the cap: the ones that are forgotten soonest. The two coincide only
when every entry has the same expiry — and the entries of one
disconnect do share an expiry (they all get `now + DEDUPE_SHADOW_TTL`
at the same moment), so within one disconnect the order is arbitrary:
`sort_by_key` is stable, so the ties break in the order the hash map
hands them out. The cap is not "the oldest 500" and not "the 500 that
last longest"; it is "500 of them", and which 500 is not defined.

## Review round 3 (run review-20261209T002808Z)

No regressions and no P1. One gap in the crash-safe save, closed in the main session:

- **A cancel or dismiss is saved at once.** 6e782af saved the memory as each popup landed, but a cancel from the phone and our own dismiss forgot the entry in RAM only. A daemon that died before the next save restored the cancelled entry, and an identical re-send under the same id was then suppressed with nothing on screen. `dedupe_take` now saves when it removed an entry, and `dismiss` goes through it (the `forget` wrapper is gone). Tests: `test_a_crash_after_a_cancel_keeps_the_cancel` and `test_a_crash_after_a_dismiss_keeps_the_dismiss`, both red before the fix (`left: Suppress`) and red again with the save removed.
- **The save path's never-shown filter has a witness.** `test_a_graceful_restart_while_connected_keeps_the_memory` now tracks an id whose post never appeared; deleting the filter in `live_entries` turns it red (`left: Suppress`).
- **Wording:** the file holds no popup id; the ids in it came from the phones, not the file from the peer; a shadow `replaces_id` of 0 now means restored; the lock-order note; the TTL's self-heal runs from the phone's last re-send; the shutdown save is the final flush.

Declined, with the round 2 reasons: a post racing a disconnect or history eviction (one D-Bus round trip, one duplicate popup), an oversized file on load (only this daemon writes the owner-only file, and its saves are capped), the `tracing` level pair, the inner `Arc`s, the tracked generated deb unit.

- **Moves between the maps hold both locks.** `on_disconnected` and `shelve_live_keys` dropped the live guard before taking the shadow one, so a cancel in that gap found the entry in neither map (and closed nothing), after which the move put the cancelled entry in the shadow. Both now hold live and shadow, in that order, for the whole move. No test: the gap is a race between two threads.
- **The shutdown save is a final flush.** With every change saving as it happens, `test_a_graceful_restart_while_connected_keeps_the_memory` no longer turns red when the shutdown save is removed; it pins what a restart restores instead (shown kept, cancelled and never-shown not).

### Corrections to the record above

- Commit hashes in the sections before round 3 were written before the branch was rebased onto `main` on 2026-12-08 (for example 50ed367 is now 6e782af); `git log --grep` on a commit's subject finds it.
- The fix-up 2 correction on the cap says which 500 entries survive "is not defined". The cap removes the soonest to expire, so it keeps the 500 that last longest; only the choice among entries with the same expiry is undefined.
- The fix-up 2 note on the folder says a 0755 folder "made the memory readable by every user". The file itself was always created 0600; a 0755 folder exposed only the file's name and existence.
- The fix-up 2 critique says the memory "is written at a disconnect and at shutdown, never on a change", so a killed daemon re-pops the whole list. That stopped being true with 50ed367 (each popup saves) and this round (each cancel and dismiss saves).
