---
date: 2026-12-17
status: approved 2026-12-17
audit: docs/audits/2026-12-17-web-ui-ux-accessibility.md
---

# Web page cleanup: one look, a Settings tab with shape, and accessibility

## Why

George, 2026-12-17, after scrolling the Settings tab: "i just scrolled the
page and thought it looked like a mess. inconsistent ui and it was obvious
that some grouping would make things make a lot more sense." He asked for a
UX and accessibility audit of the whole page; its findings are the work list
here. Separately, the page logs an `API_ERROR` on every visit to a phone
because the files endpoint answers "not shared" with a 404.

Success: the page reads as one designed thing; on the Settings tab you can
see what belongs to what; every finding in the audit marked high or medium is
fixed, except the one layout A keeps on purpose (a feature's options live on
the Settings tab, not on the feature's own tab); nothing that works today
stops working.

## Goals

1. **Files endpoint.** `GET /api/v1/devices/{id}/sftp` answers 200 when the
   device exists but has not shared its files and nothing is mounted:
   `available: false, mounted: false, mount_state: "unmounted"`, no
   connection block. 404 stays for an unknown device. The OpenAPI 404 line
   becomes "Device not found". An API integration test pins it.
2. **One stylesheet, no inline styling.** Colours, sizes and spacing become
   CSS custom properties; the 155 inline `style=` attributes and 8 script
   `.style =` assignments move into classes (the `display` toggles that
   script uses to show and hide things may stay as they are). One hint
   style, one heading scale, one button meaning (see Buttons below).
3. **Settings tab, layout A** (chosen by George from three mockups; the
   page he chose from is `2026-12-17-web-ui-cleanup-mockups.html` beside
   this file, option A). Feature
   cards in groups; each card has the feature's switch in its header and
   that feature's options under it; the options stay editable while the
   switch is off (changed 2026-12-18 at George's request; at first they
   faded and were disabled). Column at most about 720px wide.
4. **Every setting saves as it changes.** No Save buttons for settings. Text
   fields save on `change` (leaving the field) and on Enter, and show
   "Saved" or the error beside themselves. Applies to the receive folder,
   the ring sound, the computer name and each application's notification
   exception. "Choose…", "Try it", "Add" (a command, an address) stay: they
   are actions, not saves. **Exception: an offered command keeps an explicit
   Save.** Its command is a multi-line field the device can then run, so
   saving it half-typed on leaving the field is not acceptable.
   `saveSettings` changes for this: it locks only the field being saved
   (not the whole fieldset, which today drops keyboard focus to the page on
   every Tab out of an edited field) and is told which status line to write
   to. Each card has its own `role="status"` line; "Saved" and errors go
   there. The single status line at the bottom of the tab goes.
5. **Contrast to WCAG 2.2 AA.** Hint text, the red buttons, and field, box
   and switch borders (3:1 for non-text) all pass; the audit's table is the
   check.
6. **Tabs are tabs.** `role="tablist"`, `role="tab"`, `aria-selected`,
   `aria-controls`, `role="tabpanel"`; arrow keys, Home and End move between
   tabs; a visible focus ring on every focusable thing.
7. **Tabs follow the device.** A tab whose content is about the selected
   device shows only when that device announced the capability the content
   needs; Device, Settings and Log always show. Notifications and Clipboard
   list every phone's, not only the selected one's, so they are not gated.
   A device whose capability lists are empty (an older saved record, before
   it reconnects) shows every tab.
   For a phone this drops Volume and Commands (the S21 sends
   `kdeconnect.systemvolume.request`, not `kdeconnect.systemvolume`, and
   `runcommand.request`, not `runcommand`).
8. **Labels.** Every field has a real label (visible or `aria-label`);
   placeholders only as examples. Failed saves and actions are shown where
   they happened, in that place's `role="status"` line, not only on Log.
9. **Layout.** Main content keeps a readable maximum width on wide screens;
   below about 800px the sidebar goes above the content.
10. **Lists look like lists.** Notifications, calls and media players stop
   using the monospace log look; only the Log tab keeps it.
11. **Device tab buttons in groups:** connection (Pair or Cancel, Connect,
   Disconnect), reach it (Ping, Ring it, Lock, Use as monitor), and Unpair
   on its own, apart from the rest.
12. **Touchpad.** It says, in its own text, that the buttons below it are
   the keyboard way to click; the pad itself stays pointer-only.

(`<html lang>` already follows the browser's language: the server rewrites
it in `src/api/handlers/ui.rs`. Keep the literal `<html lang="en">` in the
file so that replacement still matches.)

## Buttons

- **Primary** (filled): the one main action of a place, at most one per
  group of buttons. Send, Save a command, Sign in, Pair, Choose files.
- **Secondary** (outlined): every other action, including Next, Previous,
  Start and End on the slides (all four alike), Connect, Disconnect, Ping,
  Ring it, Refresh, Cancel.
- **Red:** only what removes something you cannot get back from here:
  Unpair, deleting a command or an address. Stop (ringing) and Cancel
  (pairing) are not red.

## Settings tab groups

Seven groups (the mockup said six; Control was eleven features long, so
Commands got its own group). Features in each, with the settings that move
into their cards:

| Group | Feature (plugin) | Its options |
|---|---|---|
| Sharing | Files, links and text (`share`) | receive_folder, receive_files, open_links |
| | Clipboard (`clipboard`) | clipboard_send, clipboard_send_passwords, clipboard_receive, clipboard_max_mb |
| | The device's files (`sftp`) | mount_files (moves here from the Files tab) |
| Notifications | The device's notifications (`notification`) | none |
| | Notifications from this computer (`sendnotifications`) | notify_icon, notify_text, notify_lasting_only, notify_away_only, notify_min_urgency, the applications list |
| Calls and messages | Calls (`telephony`) | call_popup |
| | Quiet during calls (`pausemusic`) | call_ringing_pause, call_ringing_volume, call_talking_pause, call_talking_volume, call_talking_microphone, call_resume |
| | Messages (`sms`), Contacts (`contacts`) | contacts_from on Contacts |
| | Calls on this computer's modem (`mmtelephony`) | none |
| Media and sound | Media (`mpris`) | show_players, share_players |
| | Volume (`systemvolume`), Ring the device (`findmyphone`) | none |
| | Ring this computer (`findthisdevice`) | ring_sound, ring_until_found |
| Mouse, keyboard and screen | Touchpad and keyboard (`mousepad`), The device's keyboard (`remotekeyboard`), Its mouse and keyboard on this computer (`shareinputdevicesremote`), Drawing tablet (`digitizer`), Extra monitor (`virtualmonitor`), Keep the screen on (`screensaver-inhibit`) | none |
| | Use it with this computer's mouse and keyboard (`shareinputdevices`) | screen_edge |
| | Slide remote (`presenter`) | presenter_pointer |
| | Lock the screen (`lock`) | unlock_computer |
| Commands | Commands on this computer (`runcommand`) | the offered commands list and Add |
| | The device's commands (`remotecommands`) | none |
| Status | Battery (`battery`) | battery_low, battery_full, battery_at |
| | Mobile signal (`connectivity`), Ping (`ping`) | none |

Within a group, features keep the order above (most used first), not A–Z.
A plugin the daemon reports that is not in this table goes in a last group,
"Other", so a new plugin is never hidden.

## Non-goals

- No framework, no build step, no new files served: the page stays one
  `index.html` served from the binary.
- No change to the settings or plugin APIs beyond goal 1; `saveSettings`,
  `switchFeature` and `data-setting` keep working as they do.
- No rewording of existing labels. New strings are only the group names,
  "Saved", and accessible names that are missing today.
- No light theme, no new features.

## Anti-goals (would make this a failure even if it works)

- A setting that saved before and does not now, or saves something else.
- A plugin's switch that disappears because it is not in the group table.
- Translations lost for labels that did not change.
- Keyboard or screen-reader use made worse anywhere.

## Constraints

- `tests/ui/*.test.mjs` (CI runs `node --test tests/ui/*.test.mjs`) load
  slices of the page by text markers (for example `let settingsSeq = 0;` to
  `async function refreshDeviceState(`) and find fields with the regex
  `<(?:input type="(\w+)"|select)[^>]*? data-setting="(\w+)"`.
  `settings.test.mjs` checks every `DeviceSettings` field has a field. The
  markup must keep matching, or the tests change with it in the same commit.
- Strings go through `tr()` / `data-tr`; new ones are added to the catalogue
  in `po/` per `docs/translating.md`.
- Repo gates: `cargo build --locked`, `cargo test --all-features --locked`,
  clippy with `-D warnings`, `cargo fmt --check`, and the node UI tests.

## Approaches considered (for the Settings tab)

- **A, chosen:** grouped feature cards, switch on the card, options under
  it, all on the Settings tab. Smallest change that gives the tab shape and
  keeps every setting in one place.
- **B:** options move to each feature's own tab, Settings keeps only the
  switches. Puts options where the feature is used, but spreads them over
  13 tabs and leaves features with no tab (battery alerts, locking, ring
  sound) needing a home anyway.
- **C:** Settings with its own list of groups on the left, one group shown
  at a time. No long scroll, but a click per group and no way to scan it all.

## Order of work

1. Files endpoint (goal 1): small, independent, its own commit.
2. Stylesheet and tokens (2, 5), without changing structure.
3. Settings tab (3, 4).
4. Tabs, labels, layout, lang (6 to 10).
Each step leaves the page working and the gates green.

## Left to the builder

Exact colour values that meet the ratios; the CSS class names; how the
switch is built (a styled checkbox keeps form semantics, preferred); which
capability string gates each tab, checked against the protocol doc and the
two phones' advertised capabilities.
