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
