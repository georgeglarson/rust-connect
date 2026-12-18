---
date: 2026-12-17
scope: src/api/ui/index.html (the page at /ui), as of main c09ce5b
method: read the whole markup and the code that builds the tabs and settings; computed WCAG 2.2 contrast for every colour pair in the stylesheet; counted patterns with grep. Rendered on a 3840px-wide window, Settings tab of a Galaxy S21. Not done: a screen-reader run, axe or Lighthouse.
---

# Web UI: UX and accessibility audit

Each finding below ends with what the cleanup branch did about it, checked
against the code and not against the commit titles.

The page works. What it lacks is a system: every control is styled where it
stands (155 inline `style=` attributes, 8 more set from script), so the same
thing looks different in different places, and the long tabs have no grouping
beyond a heading. Findings are ranked by how much they cost someone using it.

## 1. Settings tab: one long scroll with no shape (high)

- It opens with every feature switch (about 25) as a bare checkbox list,
  sorted alphabetically by name, each with a grey description run into the
  same line. Alphabetical order puts "Battery" next to "Calls on this
  computer's modem" next to "Clipboard": nothing that belongs together sits
  together.
- Below that, 13 headed groups (receive folder, clipboard, notifications sent,
  commands, locking, mouse and keyboard, calls, contacts, battery, media,
  ring sound) with no visual container, so headings are the only separators.
- A setting is far from the switch it depends on. "Notifications this
  computer sends" says it works "once ... is on, above", and the call options
  depend on "Calls" in the list at the top. Some options of a feature also
  live on that feature's own tab (Files has "Mount them whenever the device
  connects"; Notifications has a hint pointing to Settings), others only here.

Result: Settings is now grouped cards, each feature with its switch and its
options together. Fixed in 2c782b8, with a176d44 (switches stay usable while
settings load). Options of a feature on its own tab: kept by design (layout
A); the options live in Settings and the tab points there.

## 2. Inconsistent controls (high)

- Two ways to save: 27 settings save the moment they change; the receive
  folder, the ring sound, the computer name and each application's
  notification exception need their own Save button.
  Nothing on screen says which is which.
- Text sizes for secondary text: 0.7, 0.75, 0.8, 0.875 and 0.9rem, all used
  for the same role (a hint under a control).
- Headings: `h2` is both the sidebar's uppercase grey "DEVICES" and the
  device name in white; `h3`/`h4` margins are set inline, case by case.
- Button colours carry no consistent meaning: "Next" and "Previous" on the
  slides are primary, "Start" and "End" secondary; on the Device tab Pair,
  Ping and Ring are primary and Connect secondary, Unpair red.
- Two lists share one look: notifications, calls, media players and the log
  all use the monospace `.log-box`, so a notification looks like a log line.

Result:
- Two ways to save: fixed in 4e56f43 (receive folder, ring sound, computer
  name and the app exceptions now save as they change; 5455bef and 4965aac
  keep keyboard focus and say a refused save). One exception: the commands
  editor in Settings keeps a Save button on each command row. Kept by design
  (spec goal 4): a command is a name plus a program, so saving half-typed
  text on every keystroke would be wrong.
- Inline styling: fixed in 0408d8d. 49 `style=` attributes remain, all
  `display:none` toggles; none sets a look, and nothing is styled from script.
- Text sizes: partly fixed in 0408d8d. Hints now share one class (`.hint`)
  and nothing is sized inline. Five sizes remain in the stylesheet (0.7, 0.75,
  0.8, 0.875, 0.9rem); 0.8rem covers hints, status lines and the log box,
  and the others serve timestamps and badges, device meta, help text and tab
  labels.
- Headings: fixed in 0408d8d. Margins come from classes, none inline. Both
  the sidebar title and the device name are still `h2`; the device name is
  restyled by `.device-name`.
- Button colours: fixed in 0408d8d (red only for removal, the four slide
  buttons look alike, tests enforce both) and c986560 (Clipboard Send is
  primary).
- Lists and logs: fixed in 0408d8d (`.list` for notifications, calls and
  media players; `.log-box` only for the log).

## 3. Tabs (medium)

- 13 tabs, all shown for every device. A phone gets a Volume tab that says
  "Computers do, phones do not" and a Commands tab that says "Phones never
  do". Tabs could follow what the device offers.
- Settings is a tab of its own, so a feature's options are never on its tab.
- Not a tab list to assistive technology: plain buttons, no `role="tablist"`,
  `role="tab"`, `aria-selected` or `aria-controls`, no arrow-key movement.
  Focus stays on the button after switching; the pane change is not
  announced.

Result: fixed in 621b527. Tabs follow what the device offers; the bar has
`role="tablist"`, each tab has `role="tab"`, `aria-selected` and
`aria-controls`, each pane is a `role="tabpanel"` named by its tab, and the
arrow keys, Home and End move between tabs. Focus staying on the tab button
is the usual pattern for tabs and was left alone. Settings stays a tab of its
own: kept by design (layout A).

## 4. Contrast (medium; WCAG 2.2 AA)

Recomputed after 1205108 with the token values now in `:root` (WCAG
relative luminance; the same function as `tests/ui/style.test.mjs`).

| Pair | Was | Now | Needs | |
|---|---|---|---|---|
| Hint text `--muted` `#a3adbd` on a card `#16213e` | 4.48 (`#888`) | 7.02 | 4.5 | passes |
| `--muted` on the page `#1a1a2e` | 4.81 | 7.53 | 4.5 | passes |
| White on red `--danger` `#c62828` (Unpair, Remove) | 3.41 (`#ff4444`) | 5.62 | 4.5 | passes |
| Red text `--danger-text` `#ff6b6b` on a card | not in the table | 5.73 | 4.5 | passes |
| Border `--border` `#6b7890` on a card | 1.26 (`#333`) | 3.57 | 3 (non-text, 1.4.11) | passes |
| Border on field background `--field` `#0f1528` | 1.56 | 4.07 | 3 | passes |
| Primary button text `#1a1a2e` on `#00d4ff` | 9.63 | 9.63 | 4.5 | passes |
| Links `#00d4ff` on a card | 8.98 | 8.98 | 4.5 | passes |
| Warning `#ffc800` on a card | 10.23 | 10.23 | 4.5 | passes |
| Focus ring `--focus` `#ffc800` on a card | not styled | 10.23 | 3 | passes |

Result: fixed in 1205108. Every pair passes AA; `tests/ui/style.test.mjs`
checks the key ones and fails if a colour is written outside the tokens.

## 5. Keyboard and screen readers (medium)

- Focus outlines are the browser's own (not removed, so they work), but
  nothing is styled for them, and on the dark background the default ring is
  faint.
- Status lines: 11 use `role="status"`, which is right; errors from the API
  go only to the Log tab, so a failed save is silent where it happened
  unless that pane has its own status line.
- The touchpad is pointer-only; the click buttons below it are the keyboard
  path, which is fine, but the pad itself cannot be reached by keyboard and does
  not say so.
- Several fields have a placeholder as their only label (notification title
  and body, the clipboard text). Placeholders vanish
  on typing and are not reliable labels.
- (Corrected after review: `<html lang>` is not fixed. The server rewrites
  it to the browser's language and direction in `src/api/handlers/ui.rs`.)

Result:
- Focus outline: fixed in 1205108 (a 2px `--focus` ring on `:focus-visible`),
  and on the yellow ringing banner too (the ring is `--on-accent` there).
- Errors only in the Log tab: fixed in 55d3ca9, dcb7590 and 158035e (an error
  now shows in the pane's own status line, guarded by device. Every
  failure line is red, including the settings, switches, commands, computer,
  search, control, files and log lines, and the next word clears the mark;
  the Messages "Ask the phone again" has a line of its own that stays in view
  when no conversation is open). Background refreshes that fail still go to
  the Log only.
- Touchpad: partly fixed in 55d3ca9. The pad now says "By keyboard, use the
  buttons below". Not fixed: the pad itself still cannot be reached by
  keyboard; the buttons below are the keyboard path.
- Placeholder-only fields: fixed in 55d3ca9 (every field has an accessible
  name, `aria-label` or a label). The placeholders remain as examples; there
  are no new visible labels.
- Device list: now keyboard-operable (each device is a button; Enter or Space selects it, and the selected one is marked current).

## 6. Layout (high on a wide screen)

- No maximum width. On a 3840px window text fields run about 2000px wide
  and their Save buttons sit at the far right edge, a long way from the
  label they belong to. The notification app list puts each app's name at
  the left and its exception field and Save button at the right, with the
  screen between them.
- The app list adds a Save button per application, so the Settings tab
  has eight Save buttons, not three.

- No media queries: the sidebar is a fixed 300px, so a narrow window or a
  phone browser squeezes the main pane.
- Rows of buttons wrap without grouping (the Device tab's nine buttons wrap
  into an arbitrary second line).

Result:
- No maximum width: fixed in c986560 (the main pane sits in a `.content` capped
  at 60rem; the sidebar is outside it).
- Eight Save buttons: fixed in 4e56f43 for the settings; the commands editor
  keeps one per command, kept by design (spec goal 4; see section 2).
- No media queries: fixed in 1205108 (at 800px and below the sidebar goes
  above the main pane at full width).
- Button rows: fixed in 0408d8d (the Device tab's buttons sit in three groups).

## 7. Smaller things

- The API reports "the phone has not shared its files" as a 404, which the
  page logs as an `API_ERROR` on every visit to a phone (fixed in the same
  branch: the endpoint answers "not available, not mounted").
- Opening "This computer" (`ontoggle`) triggers a load named `saveComputer`;
  it only reads, but the name says otherwise.

Result:
- The 404 on phones: fixed in e196ea0.
- `saveComputer` on open: Not fixed. The `ontoggle` still calls
  `saveComputer()`, which only reads; renaming it was outside this cleanup.

## Constraints for any redesign

- One file, no build step, no framework, served from the binary.
- Every visible string goes through `tr()` / `data-tr` and the catalogues in
  `po/`; new or changed words need the catalogue regenerated, and changed
  words lose their translations until translators catch up.
- The settings API (`saveSettings`, `data-setting`) and the plugin switch
  API stay as they are; this is presentation.
