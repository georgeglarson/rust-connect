---
date: 2026-12-17
scope: src/api/ui/index.html (the page at /ui), as of main c09ce5b
method: read the whole markup and the code that builds the tabs and settings; computed WCAG 2.2 contrast for every colour pair in the stylesheet; counted patterns with grep. Rendered on a 3840px-wide window, Settings tab of a Galaxy S21. Not done: a screen-reader run, axe or Lighthouse.
---

# Web UI: UX and accessibility audit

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

## 3. Tabs (medium)

- 13 tabs, all shown for every device. A phone gets a Volume tab that says
  "Computers do, phones do not" and a Commands tab that says "Phones never
  do". Tabs could follow what the device offers.
- Settings is a tab of its own, so a feature's options are never on its tab.
- Not a tab list to assistive technology: plain buttons, no `role="tablist"`,
  `role="tab"`, `aria-selected` or `aria-controls`, no arrow-key movement.
  Focus stays on the button after switching; the pane change is not
  announced.

## 4. Contrast (medium; WCAG 2.2 AA)

| Pair | Ratio | Needs | |
|---|---|---|---|
| Hint text `#888` on a card `#16213e` | 4.48 | 4.5 | fails, used 46 times |
| White on red `#ff4444` (Unpair, Stop, Cancel) | 3.41 | 4.5 | fails |
| Field and box borders `#333` on a card | 1.26 | 3 (non-text, 1.4.11) | fails: text fields barely show their edge |
| Field borders `#333` on field background `#0a0a15` | 1.56 | 3 | fails |
| `#888` on the page `#1a1a2e` | 4.81 | 4.5 | passes |
| Primary button text on `#00d4ff` | 9.63 | 4.5 | passes |
| Links `#00d4ff` on a card | 8.98 | 4.5 | passes |
| Warning `#ffc800` on a card | 10.23 | 4.5 | passes |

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

## 7. Smaller things

- The API reports "the phone has not shared its files" as a 404, which the
  page logs as an `API_ERROR` on every visit to a phone (fixed in the same
  branch: the endpoint answers "not available, not mounted").
- Opening "This computer" (`ontoggle`) triggers a load named `saveComputer`;
  it only reads, but the name says otherwise.

## Constraints for any redesign

- One file, no build step, no framework, served from the binary.
- Every visible string goes through `tr()` / `data-tr` and the catalogues in
  `po/`; new or changed words need the catalogue regenerated, and changed
  words lose their translations until translators catch up.
- The settings API (`saveSettings`, `data-setting`) and the plugin switch
  API stay as they are; this is presentation.
