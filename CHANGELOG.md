# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

<!-- Cutting a release: rename the [Unreleased] heading below to
     [X.Y.Z] - YYYY-MM-DD, add a fresh empty [Unreleased] section above it,
     and update the two link definitions at the bottom of this file. -->

## [Unreleased]

### Fixed

- A phone with many notifications could still lose some of them when it
  connected: it sends them faster than their icons can be fetched. It is now
  asked for them a second time a few seconds later. Those it lost the first time
  come without an icon.

## [0.8.15] - 2027-01-02

### Fixed

- A phone with many notifications could lose some of them when it connected. It
  has only 25 ports for their icons, and the icons were fetched one after the
  other. They are now fetched side by side.
- A conversation that was deleted on the phone stayed in the list of messages. A
  minute after the phone has connected it is now asked for each one it did not
  name, and those it does not have any more go.
- A contact whose number has a long label of its own was shown without the
  number.
- A contact that is only a company is shown by the name of the company, and no
  longer as "(no name)".
- A contact that the phone put together from several accounts had the same number
  more than once.

## [0.8.14] - 2027-01-02

### Fixed

- `rust-connect media DEVICE play` after a pause could go to another player of
  the phone, such as the Google app, and nothing played. Without `--player` it
  now means the player that was the last to play since the phone connected.
- A player without a volume, as a Mac has it, was shown with volume -1.
- `rust-connect status | head -1` and the like no longer end with "Broken pipe".
- The steps for `/dev/uinput` in docs/troubleshooting.md work without the source
  code.

## [0.8.13] - 2027-01-02

### Fixed

- After a quick restart of the service, as an update does it, the battery level
  of a phone could be missing until it changed. The service now takes up to a
  second longer to stop while a device is connected, so that the phone notices.

## [0.8.12] - 2027-01-01

### Fixed

- With `api_bind` set to an address this computer does not have, commands sent
  the API key to 127.0.0.1, where another program could have the port. Now they
  send nothing and say that the address is not one of this computer's. The
  program behind the GSConnect browser extension no longer sends it to an
  address this computer had and lost.
- A password that was on the clipboard for a moment between two ordinary copies
  could go to a device that is set not to get passwords.
- When the desktop's message bus dropped the connection, this computer's
  notifications no longer went to devices until the service was started again.
  They go on by themselves now, also when the bus was not there at the start.
- When rust-connect crashed or was killed while this computer rang, or while a
  call kept it quiet, its volume stayed as it was then. The next start puts it
  back now.

## [0.8.11] - 2027-01-01

### Fixed

- On GNOME the first letter typed from a phone brought up the question whether to
  allow remote interaction, although nothing needed it. Now it comes up only for
  characters that the layouts you switch between have on different keys.
- A phone that connects tells which notifications it has, and they get no popup.
  When a new one came, those of the same application popped up after all, and on
  GNOME, which shows only a few at once, the new one could be missing.

## [0.8.10] - 2027-01-01

### Changed

- The `.deb` recommends `sshfs`, for the files of a phone, and
  `pulseaudio-utils`, for the volume. A fresh Ubuntu has neither.

### Fixed

- After logging out of GNOME and in again, text copied on this computer no longer
  reached devices, and `status` said that all was well. It happened where the
  user's services go on without a desktop: with `loginctl enable-linger`, or
  another login such as ssh still open.
- After installing `sshfs` because browsing a phone's files asked for it, it was
  still said to be missing until the service was started again.
- After a restart and login on GNOME, commands, the web page and devices could
  not reach the service for up to about two minutes, and file dialogs of other
  programs could be late as well. It asked the desktop for something before the
  desktop was there, and waited for the answer.

## [0.8.9] - 2026-12-30

### Security

- Another program on this computer could make the service use a gigabyte of
  memory or more with one D-Bus message, or cut it off from the desktop
  (RUSTSEC-2026-0740, in the zbus library).

### Fixed

- A file whose name is too long for this computer is received under a shorter one,
  which keeps the extension unless that is very long too. It was refused, and so
  was a second file of a name that only just fitted.

## [0.8.8] - 2026-12-27

### Security

- Another program on this computer could cut the service off from the desktop
  with one unusual D-Bus message (RUSTSEC-2026-0724, in the zbus library).
  Programs made for KDE Connect could not reach it for a minute, and devices
  got none of this computer's notifications until the service was started again.

## [0.8.7] - 2026-12-22

### Fixed

- A relative `data_dir` or `cert_dir` in `config.toml` is in your home directory.
  It was looked for where the program was started, so a command could miss the
  service's API key. Nothing changes for a service that systemd starts.
- With a damaged API key file, commands say so and what to do. They sent what
  was in it, and the service refused it.
- When `api_bind` is an address this computer does not have any more, or a name
  that now means another computer, commands no longer send the API key there.
- `rust-connect devices` no longer cuts a letter from its accent when it
  shortens a name.
- Contact names that a phone sends in another charset than UTF-8 are readable.

## [0.8.6] - 2026-12-21

### Fixed

- The setting that takes names and pictures from this computer's address book
  finds those of Evolution and GNOME Contacts on Ubuntu, Debian and openSUSE Leap
  too. Evolution Data Server 3.44 to 3.56 refused how they were asked for.

## [0.8.5] - 2026-12-21

### Fixed

- `rust-connect media --player vlc` picks VLC when VLC [2] plays too, and
  `volume --output` does the same. A whole name typed in another case was
  called ambiguous when it was also part of another name.
- A player that opens while the service is starting is no longer missed.

## [0.8.4] - 2026-12-21

### Added

- `rust-connect status` and the web page say when the service is not connected
  to your desktop, so that the clipboard and notifications may not work, and how
  to connect it. The log has a warning.

### Fixed

- Mouse and keyboard over the screen edge: the pointer comes back from a computer
  with KDE Connect, a middle click made here is no longer sent twice, and the
  first crossing after a start comes in at the right height.
- Commands that a device runs here are no longer held back by the limits of the
  service: programs from Flatpak, writing to `/tmp`, and `sudo` where it needs no
  password.
- Locking a computer with KDE Connect no longer says that it failed when it did
  not.
- What a device cannot do is said in plain words on the command line.
- Restarting the service no longer starts an extra monitor again by itself.
- Games no longer see a joystick that is not there.

## [0.8.3] - 2026-12-21

### Fixed

- The clipboard and notifications work again after logging out of a desktop and
  in again. The service took the closing desktop for the next one, and then did
  not look for another.

## [0.8.2] - 2026-12-20

### Changed

- Plasma: the panel widget is no longer in the system tray by itself, where it
  stood beside the tray icon and looked the same. Add it in the tray's settings.
  Where Plasma has it there already, it stays.
- GNOME and Plasma ask once more whether devices may type and move the pointer,
  now with the name of the program in the question.

### Fixed

- Files in `/tmp` can be sent, from KDE's share window too. The service had a
  `/tmp` of its own and could not see them. Its own temporary files are now in
  `~/.cache/rust-connect/tmp`, emptied each time it starts.
- The clipboard and everything else on the desktop work after each login. The
  service often started before the desktop did and never noticed it, and at the
  second login it was not started at all.
- A file, a ping or anything else from a device no longer waits for a desktop
  that is slow to show a popup.
- Plasma: every character can be typed from a phone, also those that are not on
  the keyboard layout, and text is right when several layouts are set.
- Text typed with `kdeconnect-cli --send-keys` on another computer arrives.
- The euro sign can be typed on layouts without it.
- Plasma: "Run a command" in the tray's menu opens.
- Plasma: an extra monitor connects without a certificate made by hand.
- The folder in the popup about a received file is in your language.

## [0.8.1] - 2026-12-20

### Fixed

- The popup about a new version, the web page and `rust-connect check-for-updates` lead to the page of the latest release. They led to the page of the version that was found, even when a newer one had come out since.
- On GNOME, what is copied reaches the devices. It needs `xclip` or `xsel` there, as GNOME tells only X11 programs of it; the `.deb` now recommends `xclip` and `wl-clipboard`.
- On GNOME, the keyboard shortcuts of the devices were lost at each start, and GNOME asked for them again. Only the one for "Open Rust Connect" was kept.
- Sharing the mouse and keyboard over the edge of the screen gave up when the desktop's question was not answered within five seconds. It waits now, and takes the question back when the plugin is turned off. Where the desktop can remember the answer it asks once, not at every start, and it does not ask again after a no until the plugin is turned off and on.
- A notification closed on GNOME also goes away on the devices when the program that sent it has ended.
- A pointer that the other computer does not take stays where it left. It jumped to the corner of the screen.
- On GNOME, a pointer that came back over the left or top edge was held there.

## [0.8.0] - 2026-12-19

### Added

- "Check for updates" at the bottom of the web page's sidebar asks at once, also when the hourly check is off, and says "Up to date" or which version is available. On the command line: `rust-connect check-for-updates`. `POST /computer/check-for-updates` does the same, and `GET /computer` has `update_checked`, when GitHub last answered, while the hourly check is on.

### Changed

- Rust Connect looks for a new version once an hour, not once a day. A fix that comes out right after a release is told of within the hour.

## [0.7.1] - 2026-12-19

### Fixed

- Bluetooth could not be turned on: with BlueZ 5.64 or newer, which nearly every system has, `rust-connect computer` said "Bluetooth does not let this program in: UUID already registered".

## [0.7.0] - 2026-12-19

### Added

- Rust Connect says when there is a new version: once in a popup, and on the web page and in `rust-connect status` until you have it. For that it asks GitHub once a day for the number of the latest release. Nothing about your devices is sent, and nothing is downloaded or installed. To turn it off: "Say when there is a new version" under "This computer" on the web page, or `rust-connect computer --update-check off`.
- `GET /computer` has `update_check` and `update`, the newer version there is; `PUT /computer` takes `update_check`. `rust-connect status --json` has `update`.
- `--api-url` takes an `https` address.

### Fixed

- The command line follows no redirect. Where `--api-url` led to a server that sent it on to another, that one got the API key too.

## [0.6.1] - 2026-12-19

On Debian 12 and on Ubuntu 22.04 and 24.04 the service of every earlier package did not start. If yours did not, install this one and run `systemctl --user enable --now rust-connect.service` again.

### Added

- `PUT /computer` takes `add_addresses` and `remove_addresses`: lists of the addresses to add to those it has, or to take out of them. `addresses` still sets the whole list.

### Changed

- In `PUT /computer`, a part that is left out of an alert (`popup`, `sound` or `sound_file`) stays as it is. It went back to its default before.

### Fixed

- The service starts on Debian 12 and on Ubuntu 22.04 and 24.04. Three of its protection settings cannot be set for a user's service there, so it ended before the program ran (`status=218/CAPABILITIES`). They are gone. The system call filter still refuses the calls for modules, the clock and the kernel log, and `/dev/kmsg` is hidden where the system allows it (not on Ubuntu 24.04).
- Adding or removing an address, on the web page or with `rust-connect computer`, no longer drops one that was added elsewhere just before, or by a save whose answer was lost. The same goes for the popup, the sound and the sound file of an alert on the web page.
- On the web page, under "This computer", each checkbox is on the same line as its own words. Those for Bluetooth and the keyboard shortcuts could be at the end of the line above, next to another option.
- A phone's notification that is dismissed on the web page, or through the API, also goes from the desktop. Its popup stayed in the desktop's list of notifications before, and the count there with it.
- The popup of a notification that went away on the phone while it was not connected is closed a minute after the phone, back again, begins to send those it has. It stayed before.
- The popups of a phone's notifications are closed when it is unpaired, or when its notifications are turned off.
- The description of the API at `/docs` opens in a browser. It uses the key of the web page, or asks for it, and "Try it out" works without giving the key again. It answered with an error before, since a browser does not send the key. The description itself is still only for who has the key.
- With `data_dir` in the config file and no `cert_dir`, the certificates are in `certs` of that directory. They were in the default one, so two daemons with their own data directories shared a certificate. A data directory already in use stays with the certificates it has.

## [0.6.0] - 2026-12-18

Tried with two Galaxy phones, an S21 Ultra and an A15.

### Changed

- The web page's Settings tab is grouped: each feature is one card with its switch and its options together, and every setting saves as it changes (offered commands keep their Save button). Tabs show only what the selected device can do, and the arrow keys move between them. Mounting a device's files when it connects moved from the Files tab to that device's Settings.
- A feature's options can be set before it is turned on.
- On a narrow screen the web page puts more on the first screen: each device takes one line in the list, a feature's description sits under its name, and "This computer" and "Help and about" come after the selected device's tabs.
- On a wide screen the web page's content is centred.
- The slide buttons on the web page say "Previous slide" and "Next slide".
- `GET /devices/{id}/sftp` answers 200 with `"available": false` for a known device that has shared nothing yet, where it answered 404. An unknown device still gets 404.

### Fixed

- Stopping or restarting the daemon no longer logs its clipboard and volume
  watchers as stopping unexpectedly. The service now stops the daemon before
  the programs it runs (`KillMode=mixed`).
- A phone that sends a few packets just after connecting and then answers
  nothing the daemon sends it is now asked to connect again, the same as
  one that sends nothing at all. The KDE Connect Android app can lose a new
  connection this way when the daemon restarts; until now it stayed
  connected with nothing arriving.
- `rust-connect devices` shows when a device was paired in local time, as the
  other commands show theirs, and not in UTC. A name has room for 30
  characters in every script; before, one in Cyrillic was cut after about 14.
  The columns stay in line when a name or a heading is in Chinese, Japanese
  or Korean, whose characters are two columns wide.
  Its types and states are in your language too, and in English they start
  with a capital (`Phone`, `Connected`); `--json` keeps the daemon's own
  words. Thanks to Han Ming for the times and the names
  ([#183](https://github.com/georgeglarson/rust-connect/pull/183)).
- The device list can be used from the keyboard.
- The web page names every field for screen readers, keeps keyboard focus through a save, and shows a failed action in red in the pane or card it came from.
- When the daemon refuses a setting on the web page, a switch, choice or number goes back to what is saved and a refused text stays, marked, to be corrected; the keyboard stays where it was, and an old error message no longer stays on screen.
- The web page shows what kind of device each one is, and whether it is paired or connected, in the page's language.
- On the web page, log entries no longer start with blank lines, headings in the tabs no longer sit on the box under them, text boxes use the page's font, the touchpad's two sentences no longer split into columns, and the clipboard size setting no longer leaves one word alone on a line.
- On the web page, a command whose first try timed out is not stored twice when Add is pressed again (unless the page was reloaded in between), and a name or folder the daemon did keep loses its red mark. In "This computer", a save answered after the section was closed and opened again shows there as the daemon has it.
- `rust-connect monitor --stop` says the device is no longer a monitor; it said it "is no monitor".
- Chinese (simplified and traditional) wording is corrected throughout: settings that said the opposite of what they do, one thing called by different names, and stiff phrasing. Mistakes found on the way in other languages are fixed too, and the words that find Rust Connect in the applications menu are now translated in 25 more languages.

## [0.5.1] - 2026-12-15

Tried with two Galaxy phones: both reconnect within a second after this computer's Wi-Fi drops and comes back.

### Fixed

- The command line, and the menu entries that use it, find the daemon when
  `config.toml` gives it another API port, address, key or data dir. Before,
  they read that file only with `--config`, which the daemon does not need.
  Thanks to Han Ming ([#176](https://github.com/georgeglarson/rust-connect/pull/176)).

### Changed

- Network changes are heard from the kernel directly, without `if-watch`. That
  takes 27 packages out of the build, among them `paste`, which is no longer
  maintained ([#44](https://github.com/georgeglarson/rust-connect/issues/44)).

## [0.5.0] - 2026-12-14

Tried with two Galaxy phones, and with KDE Connect's Android app and desktop program. Not tried on the real thing yet: Bluetooth, the browser extension, calls on this computer's own modem, and whole Plasma and GNOME desktops. Reports are welcome.

### Added

- Typing any character from the phone, whatever the keyboard layout: accents,
  other scripts, emoji. Before, only what a US keyboard has arrived, and on
  other layouts some of it as another character.
- A touchpad, a keyboard and a slide remote for the device: "Control" on the web
  page, "Control it" in the tray, or a keyboard shortcut. It says when the
  phone's keyboard is not ready, as does `GET /api/v1/devices/{id}/remotekeyboard`.
- This computer used with the mouse and keyboard of another one: push its pointer
  through the edge of its screen. That works from KDE Connect and Rust Connect.
- Another computer as an extra monitor of this one, or this one as one of it, as
  with KDE Connect: "Use it as an extra monitor" on the web page, or
  `rust-connect monitor NAME`. The computer with the desktop needs KRDP, the one
  that shows it a program for remote desktops, such as KRDC.
- IPv6: devices are found, connect and send files over it, also on a network that
  has nothing else. An address set by hand can be one, as `fd00::7` or
  `fe80::7%wlan0`, and one of either kind that is not of a home network works
  too.
- Bluetooth, for when there is no network in common: pair the two in the
  Bluetooth settings of both, then `rust-connect computer --bluetooth on`, or
  "This computer" on the web page. The device needs it turned on in its KDE
  Connect as well. It is off until you turn it on; the network is used wherever
  there is one, and the files of a phone can only be browsed over that.
- Connections over the network can be turned off
  (`rust-connect computer --lan off`).
- Calls on this computer's own mobile modem are shown on other computers, which
  can ask for quiet. KDE Connect's phone application does not show them.
- A pointer on the slides when the phone points at them: a red dot, an electric
  one, or the mouse as before (`rust-connect settings NAME --presenter-pointer`).
- A popup when the drawing tablet of a device cannot be used here.
- Keys typed from a device are confirmed to it if it asks for that, as GSConnect
  does.
- The phone's mouse and keyboard without setting anything up: through the
  compositor on sway and its relatives, and after the desktop's permission
  prompt on GNOME and KDE Plasma. The `.deb` now sets up `/dev/uinput`, which
  X11 needs.
- 62 translations, British English among them: popups, tray, command line, launcher and Plasma
  widget in that of the desktop, the web page in that of the browser. Most texts
  were translated by a machine and not checked by a person yet;
  `docs/translating.md` says how to correct one. Georgian, Icelandic, Interlingue,
  Irish, Malayalam, Sanskrit and West Frisian have only a few dozen texts so far.
- A panel widget for Plasma 6.2 and newer: each device's battery, signal,
  notifications and commands, files dropped on it, its keyboard, ringing it, its
  files and its messages. The package and the install script put it in place.
- The D-Bus interface of KDE Connect, so programs made for it work with this
  daemon: KDE's Plasma widget, its messages app and main app, `kdeconnect-cli`,
  and scripts that call `org.kde.kdeconnect`.
- An icon in the desktop's tray, with what can be done with each device: browse
  its files, send files or the clipboard, its messages, ring it, run its
  commands, answer its request to pair, and its battery and signal. GNOME shows
  it with the AppIndicator extension. `rust-connect computer --tray off`, or
  "This computer" on the web page, takes it away.
- A detailed log to attach to a report, started and saved while the daemon runs:
  "Help and about" on the web page, or `rust-connect report start` and `save`.
- Pages, links and pictures from the browser, with the GSConnect extension for
  Firefox, Chrome and its relatives: `rust-connect computer --browser on`, or
  "This computer" on the web page.
- Keyboard shortcuts that ring a device, send it files or the clipboard, browse
  its files, open its messages and run its commands. The desktop asks for the
  keys (Plasma, GNOME, Hyprland): "This computer" on the web page, or
  `rust-connect computer --shortcuts on`. Elsewhere, bind commands like
  `rust-connect ring NAME` in the desktop's own settings.
- Popup, sound, both or nothing for each kind of event: calls, pings, batteries,
  notifications, files and the rest, with a sound file of your own. Under "This
  computer" on the web page, or `rust-connect computer --alert call=both`.
- The `.deb` brings entries for firewalld (`rust-connect`) and ufw
  (`Rust Connect`), and one for software centres.
- Rust Connect in the applications menu. It opens the web page signed in, so
  there is no key to look up and type, and starts the service if it is not
  running. So do the popups that open the page. The address it is opened with
  holds a code in place of the key, good for one sign-in by the same user
  within two minutes (`POST /page`, `POST /page/sign-in`).
- The web page is for daily use, no longer for troubleshooting: what a device
  and this computer do for each other is switched on its Settings tab, where it
  took a command before; buttons are there when they can do something; and it
  has help.
- "Send to" in Nautilus, Nemo, Caja, Dolphin and Thunar. The first three list
  the devices that are there; they need their Python extension package
  (`python3-nautilus` and the like).
- `rust-connect open [file or link...]`, which those use: it sends to the only
  device there is, or asks on the screen which. `sms:` links begin a message on
  the web page, `tel:` links go to the phone, and `kdeconnect://<id>/` opens
  that device's files.
- Commands for what only the API or the web page could do: `lock`, `unlock`,
  `battery`, `signal`, `calls`, `contacts`, `notifications` (reply, press a
  button, dismiss), `notify`, `run` (another device's commands), `type`,
  `media`, `volume` and `id`. `share` takes links and, with `--text`, a text;
  `ping` a message; `devices` has `--available`, `--ids` and `--names`.
- The command line takes a device by its name.
- Completion in bash, zsh and fish, of device names too. The package and the
  install script put it in place; `rust-connect completion <shell>` prints it.
- `message` in `POST /ping`: what the device shows instead of "Ping!".
- The commands another device offers, on the web page: run them, and open its
  list of commands on its own screen (`POST /devices/{id}/remotecommands/edit`).
  They are listed while it is away too.
- The outputs of another computer on the web page, each with its volume, mute
  and whether it is the one in use, in place of a slider that did nothing.
  `GET /devices/{id}/volume`, `enabled` in `POST /devices/{id}/volume`, and the
  event `plugin.device_volume_update`.
- What plays on the phone is a player of this desktop: media keys, the panel,
  the lock screen and `playerctl` control it. A setting per device turns that
  off (`show_players`).
- The picture of the phone's song, there and on the web page
  (`GET /devices/{id}/mpris/{player}/album-art`).
- The web page shows where a song is and goes to another place in it, and sets
  its volume, repeat and shuffle. `POST /devices/{id}/mpris/{player}/action`
  takes `position_ms`, `seek_ms`, `volume`, `loop_status` and `shuffle`, and the
  actions `FastForward` and `Rewind`.
- The devices are told how fast a player of this computer plays.
- `share_players`, a setting per device: whether it sees and controls what plays
  on this computer.
- A device that looks for this computer has it ring until somebody presses
  Stop, presses a key, moves the mouse or looks for it again, where the sound
  was played once. The volume goes up for it and back after. A setting per
  device goes back to once (`ring_until_found`).
- `rust-connect found` and `POST /computer/found` stop the ringing, the computer
  says in `ringing_for` who it rings for, and the event `plugin.ringing` says
  when that changes.
- Another computer can lock this one, through logind or the screen saver, and is
  told whether that worked and when this one is locked or unlocked. It can
  unlock it only where its settings allow that (`unlock_computer`, off).
- The web page locks and unlocks another computer, and a popup says how it went.
  It no longer offers this for phones, which cannot do it.
- `GET /devices/{id}/lock`, and the event `plugin.lock_update`.
- Messages on the web page, in place of a list to look at: search, pictures of
  the people, unread conversations in bold, web addresses as links, copying,
  and the number of texts a message takes.
- Sending pictures and files in a message, and opening or saving the ones that
  came, in full.
- Messages to several people, and replies to a group.
- A reply goes out on the SIM its conversation uses, or on one you choose.
- A new message to somebody from the contacts.
- Messages older than the newest 500 of a conversation.
- Conversations and contacts stay on this computer while the phone is away and
  after a restart. Turning the plugin off or unpairing deletes them, and one
  conversation can be removed by itself.
- `rust-connect messages`: list, read, send, and save what came with one.
- Contacts as vCard files, in `contacts/<device>` of the data directory, with
  their pictures, also in the API (`GET /api/v1/devices/{id}/contacts/{uid}/photo`).
- A setting per device that takes names and pictures from this computer's
  address book (Evolution, GNOME Contacts, KDE) and not from the phone.
- Files of any size, both ways, also empty ones. Until now 100 MB was the
  most, and an upload had to be through in 5 minutes.
- How far each file is, and a button to cancel: in a desktop popup, on the web
  page, with `rust-connect transfers` and in the API
  (`GET /api/v1/transfers`, `DELETE /api/v1/transfers/{id}`, the event `plugin.transfer_update`).
- A popup when files arrived, with buttons to open them or show them in their
  folder, and when one did not.
- Several files at once, on the command line and on the web page, where they
  can be dropped too.
- Files keep their date, both ways, and received ones are listed under the
  desktop's recent files.
- "Open when done": sent with `rust-connect share --open`, on the web page and
  in the API, and done for files from a device that asks for it. Only
  pictures, sound, video and common documents are opened by themselves.
- A copied file or picture goes to other computers and comes from them, as
  between KDE Connect desktops, up to 50 MB, or a size you set per device.
- Sending the clipboard to one device, and taking what one device copied: on
  the web page, with `rust-connect clipboard send` and `take`, and in the API.
- A setting per device that keeps what it copies off this clipboard.
- The phone's files in one step: "Browse files" on the web page or
  `rust-connect browse` asks the phone, mounts them and opens the file
  manager. `rust-connect mount` and `unmount` do without it.
- They are in a folder with the phone's name, with each storage the phone
  offers under its own name, and in the side panel of GTK's and KDE's file
  managers.
- A setting per device that mounts its files whenever it connects.
- A popup when the phone refuses to show its files, or mounting them failed.
- A setting per device that refuses its files.
- A setting per device for which links from it open by themselves: none, those
  shared as links as before, or also one that a shared text ends with. A
  popup shows the others, with a button to open them.
- The popup for a shared text has buttons to open the text in an editor and
  the link it ends with.
- `%1` in the folder for a device's files stands for the device's name, and on
  the web page the folder can be chosen in the desktop's own dialog.
- Sending a text or link from the web page.
- Settings per device for what happens here during a call: pause what plays,
  lower or mute the sound, mute the microphone, and whether it is all put back
  afterwards. Ringing and talking have choices of their own.
- A popup for a call on the phone, with the caller's name and photo and a
  button that silences it, and one for a missed call.
- Popups when a device's battery is low, full, or has charged to a level you
  choose. They go away once that is no longer true, and a button makes the
  device ring.
- How long a device's battery lasts, or takes to be full, on the web page and
  in the API.
- This computer's battery is sent to the devices.
- The mobile signal on the web page, with both SIMs of a phone that has two.
- A sound of your own for when a device looks for this computer, with a
  button on the web page to try it.
- Settings per device for the desktop notifications it is sent: with or
  without their picture and text, the least urgency, without those that go
  away after a time of their own, and per application whether they are sent and which texts
  are not. The pictures are new: until now none was sent.
- A setting per device that sends it desktop notifications only while nobody is
  at this computer. None is sent while "do not disturb" is on.
- Notifications of GTK programs that go straight to GNOME are sent to the
  devices as well.
- A notification dismissed on this computer goes away on the devices that can
  do that, and one dismissed on a device goes away here (on GNOME only those
  of GTK programs: it lets no other program close the rest).
- A setting per device for the screen edge that hands the mouse and keyboard
  over to it. Until now every device was behind the left one.
- Commands per device, on the web page's Settings tab, with
  `rust-connect commands` and in the API. The device gets a change at once,
  without a restart. Lock, restart, log out, power off and suspend are there
  to choose from. "Add a command" on the phone opens the web page at that
  device's commands. The config file's commands are for every device, as
  before.
- A pairing request pops up on the desktop with the device's name and key, to
  accept or reject there.
- Rejecting a pairing request, and taking back one sent from here: on the web
  page, with `rust-connect pair --cancel` and in the API.
- Why a pairing failed: nobody answered, the other device refused, the clocks
  differ, or the device was out of reach.
- The key and both certificate fingerprints of a paired device, on the web
  page, with `rust-connect encryption` and in the API. The key is there for
  devices paired from now on.
- Renaming this computer while it runs, on the web page under "This computer",
  with `rust-connect computer --name` and in the API.
- Hiding this computer, so that only paired devices find it or connect. It
  hides itself, and says so in a popup, when four devices that are not paired
  are connected at once.
- Addresses this computer also announces itself to, for a VPN or a network
  that blocks broadcasts. They are kept.
- "Search again" on the web page, and `rust-connect search`.
- A command finds the device that started it in `RUST_CONNECT_DEVICE_ID`,
  `RUST_CONNECT_DEVICE_NAME` and `RUST_CONNECT_DEVICE_TYPE`.
- A phone's notification can be answered from its popup: the application's own
  buttons, a reply field where the desktop has one (a "Reply" button that opens
  the web page where it has none), and "Copy" for a one-time code in it.
- The web page's list of notifications has the same buttons and reply field,
  with each one's picture and phone, and "Dismiss all".
- Clicking the popup of an SMS opens its conversation on the web page.
- `isClearable` in the API's notifications: whether the phone lets go of one.

### Changed

- Outputs with nothing plugged in, such as a screen's, are not offered to the
  phone.
- `POST /devices/{id}/volume` needs the `name` of the output. Without it nothing
  happened.
- `POST /devices/{id}/clipboard/request` is gone: it asked the device for its
  clipboard in a way no device answers. `POST /devices/{id}/clipboard/take`
  puts what the device sent last on the clipboard.
- The event `plugin.share_progress` is gone; `plugin.transfer_update` says
  more.
- This computer is called by its host name, without "-RustConnect" after it,
  and shows up as a laptop or tablet where it is one.
- A paired device that is away is looked for every 30 seconds at the address it
  had last.
- A device that is not paired leaves the list once it is gone.
- This computer announces itself on every network it is on, not only the one
  with the default route.
- When port 1716 is taken the next free one is used, up to 1764.
- A second daemon on the same data folder refuses to start.
- Unpairing a device ends the commands it started, and rejects its pairing
  request if one is waiting.
- Asking a device to pair that is out of reach fails at once, instead of
  waiting for an answer that cannot come.
- Answering "no" to `rust-connect pair` rejects the request. Before, it was
  left to run out.
- A pairing request nobody answers is called off on the device too.
- A chat's popup shows its messages with who wrote each, one without text
  shows what the phone announces it with, and each says which phone it is
  from.
- A notification that is silent on the phone makes no sound here.
- A notification closed here is cleared on the phone also with desktops that
  tell only the program that showed it, such as dunst.
- When a device looks for this computer, it plays KDE Connect's own ring if
  the Oxygen sound theme is installed, and unmutes every output for it, not
  only the default one. Without the theme it is the same alarm as before.

### Fixed

- A device stays connected when it is unpaired, here or on it, or when a pairing
  is refused, as with KDE Connect. It can be paired again at once; before, it
  could stay out of sight until it looked for this computer again.
- A paired device that asks to pair anew starts afresh: the notifications,
  players and mounted files it had here are let go of.
- The phone shows what a player here is doing now. It could be one step behind:
  "playing" after a pause.
- `rust-connect messages <device-id> show` shows the whole conversation. Before,
  it was only the newest message until the web page had opened it.
- A loudspeaker whose name has an accent or is in another script is shown with it
  on the phone, not as "(null)".
- The files of a mounted phone belong to you, so that programs that check this can
  save to them. Settings of your own for ssh no longer get in the way of mounting.
- Several files from a desktop arrived only in part when one took longer than
  30 seconds: the next one was fetched too early and lost.
- Connecting to the KDE Connect that is now in development (27.04). It says
  less about itself before the connection is encrypted, which was refused,
  and refuses connections that do not say which device they are for.
- A device that hangs up because both sides connected at the same moment is
  tried once more.
- Two computers that connected to each other at the same moment could end up
  without a connection: each kept the one the other had closed.
- A device's name, type and features are taken from what it says over the
  encrypted connection, not from what came before it, which anyone on the
  network can write.
- An announcement in the name of a paired device, but with an older protocol
  version, is refused. It was meant to be, and was not.

## [0.4.0] - 2026-12-12

### Added

- Settings per device, on the web page's new Settings tab, with
  `rust-connect settings` and in the API: the folder its files are saved in,
  whether what is copied here is sent to it, and whether that includes
  passwords. What happens without a change is the same as before.

## [0.3.3] - 2026-12-12

### Fixed

- A packet that needs longer than 100 ms to send no longer ends the
  connection, as long as the phone keeps taking it. Copying a very long text,
  or a slow network, could drop the link.
- When accepting a pairing fails after the phone was told yes, the phone is
  told no again. Before, it went on showing this computer as paired.
- Accepting a pairing twice, for example with a double click, sends the phone
  one yes. Android takes a second one for a new request and drops the pairing.
- Deleting a connected device also drops what it had sent: its notifications,
  battery level, messages and calls. Before, they stayed until a restart.
- `rust-connect pair` stops waiting after the 35 seconds it announces, also
  when the daemon does not answer. Before, it could take twice as long.
- A battery level outside 0 to 100 is no longer shown, and a device that
  reports having no battery no longer keeps its last level.
- One contact without an id no longer stops all contacts from syncing.
- Typing from the phone logs how many characters had no key on a US keyboard
  and were left out. Before, they disappeared without a trace.
- Names and texts a phone sends can no longer add lines of their own to the
  log.

## [0.3.2] - 2026-12-12

### Security

- A device that is not paired is sent only identity and pairing packets.
  Before, any device on the network that opened a link also received
  clipboard changes, media player state and volume levels. All earlier
  versions are affected.
- A saved pairing whose certificate fingerprint is missing is ignored at
  startup, and the device has to be paired again. Before, the next device
  to use its id was let in as the paired one.
- A pairing covers only the link that carries the paired certificate. Before,
  a device that used the phone's id and connected while the user was pairing
  could have been treated as the phone.

### Added

- A Find My Phone button on the web page, and `rust-connect ring <device>`.

### Changed

- API requests that need a phone answer 400 "Device is not connected" while
  it is away, and 404 for a device rust-connect does not know. Some answered
  503 with an internal message, the remote input and remote command requests
  404, and the others 400 for an unknown device too.

### Removed

- The web page's "Request from Phone" (clipboard) and "Request Update from
  Device" (battery) buttons. Android answers neither request; both arrive on
  their own.

### Fixed

- Contact names that are not plain ASCII now display correctly. An
  Android phone sends them in its vCards as quoted-printable (`=C3=A9`
  for `é`), split over several lines once longer than 23 bytes; the
  daemon showed the `=XX` codes, and only the first line of a longer name.
  Thanks to Han Ming (@hanming5), #114.
- The web page empties a phone's tabs when it disconnects or when another
  phone is selected, and fills the open one again when it is back.
- The web page shows the Paired and Connected badges for the selected phone.
- The web page shows when each notification came.
- Conversations on the web page get their names when the phone's contacts
  arrive or change after the messages do.
- On connect the phone is asked for its texts, contacts and notifications
  once, not three times, so it answers the next request much sooner.
- A paired phone that connects and then says nothing for 10 s is
  disconnected and asked to connect again, up to three times. After a quick
  restart of the service, Android could show the desktop as away while the
  desktop showed the phone as connected.
- A packet that arrived while the connection's 30 s idle check ran could
  end the connection.
- A packet the phone sent right behind its greeting, on a connection that
  rust-connect had opened, was lost.
- A packet that needs longer than 30 s to arrive no longer ends the
  connection, as long as it keeps arriving.
- Typing from the phone's keyboard: spaces, digits, punctuation, capitals
  and whole strings all arrive. Input is paced so a long text is not lost,
  and text that would take more than 10 s to type is refused. US layout.
- A clipboard, media or volume change in the moment a phone connects no
  longer breaks that connection.
- A phone's files that take longer than 10 s to mount are shown as mounted
  once they are, and released if the phone has left by then. ssh gives up
  on an unreachable phone after 8 s, with its own error.
- Unpairing a phone or stopping the service also releases its files when a
  program still has them open.
- Every open web page sees an unmount, also one that finishes late.
- Stopping the service no longer warns about an unmount that failed when
  nothing was mounted.
- Mouse, keyboard and presenter input from the phone works after a reboot.
  A service that started before the login could not open `/dev/uinput` and
  never tried again.
- A ping from the phone pops up on the desktop, with its message.
- Text shared from the phone goes on the desktop's clipboard, and a popup
  shows it. It is still kept as a file in the download folder.
- The phone's Run Command screen shows a command's output and whether it
  worked, and its stop button works. Commands are no longer killed after
  30 s.
- A config file without `device_name` no longer renames the desktop to "Rust
  Connect Device"; it keeps the name made from the host name.
- The web UI's call list shows who called and when.
- "Find my device" from the phone makes a sound under the systemd unit.
  The sandbox killed the audio player for asking for realtime priority;
  that request is now refused with an error. If a player fails, the next
  installed one is tried.
- Browsing the phone's files works under the systemd unit. The mount runs
  outside the unit's sandbox through `systemd-run --user`, and the unit's
  exceptions for it are gone. Both this and the alarm need the new unit
  file installed with the new binary. If you added the `sftp-fuse.conf`
  drop-in, remove it.
- The release binary and the `.deb` run on Debian 12 and Ubuntu 22.04.
  Earlier releases needed a newer glibc than those have while the package
  asked for 2.17, so it installed there and then could not start.
- The phone's "file server is not running" message is no longer stored as
  a login. It restarts a mount that is in use.

## [0.3.1] - 2026-12-11

### Fixed

- Texts from an Android phone land in their own conversations. The app
  sends a message's thread, id and SIM as `thread_id`, `_id` and `sub_id`;
  the daemon read other names, so every text went into one thread 0 and
  the newest could be dropped. Threads are kept in date order, a full
  thread drops its oldest by date, and a text sent again is kept once.
  With more conversations than the 200 kept, the newest 200 stay, in
  whatever order the phone sends them. The API keeps its field names.
  Fixes #109.
- An image on the Wayland clipboard is no longer sent to the phone as
  text. Its bytes went out as a 1.6 MB clipboard packet on every connect,
  which dropped the link every few seconds while the image was there.
- The web UI's SMS thread view labels sent and received texts the right
  way round, and counts queued and failed outgoing texts as sent.

## [0.3.0] - 2026-12-10

### Added

- Plugins can be turned on or off per device (API, CLI) and in
  config.toml. Fixes #102. `GET /api/v1/devices/{id}/plugins` lists each
  plugin's state and where it comes from; `PUT .../plugins/{name}` sets
  it (404 `PLUGIN_NOT_FOUND` for a name the daemon does not have). Each
  change is announced on the event stream as
  `device.plugin_settings_changed`, with the plugin and its new state.
  Per-device settings live in `plugin-settings.json` in the data
  directory; unpairing keeps them, as in KDE Connect, and removing the
  device drops them. A copy that does not parse is renamed to
  `plugin-settings.json.bad-<time>` and kept, and one that cannot be read
  is left alone and no change is saved until the daemon restarts.
- Clearing a phone notification's popup on the desktop clears it on the
  phone too. The daemon watches the notification server's
  `NotificationClosed` signal and acts only when the user dismissed one
  of its own popups (reason 2); a popup that expired, or one the daemon
  closed because the phone cleared it, sends nothing back. When the phone
  is not connected the dismissal is not delivered and the notification is
  kept, so the phone's next re-send does not pop it up again. The popup
  ids are saved with the notification server that handed them out, so
  after a daemon restart a popup the old process posted can still be
  dismissed, once the watch sees that same server (same bus, same unique
  name) owning the notification name; under another server, or with no
  server saved, the ids are forgotten (what was on screen still counts as
  shown). They are also forgotten when the server is replaced while the
  daemon runs. A server that sends `NotificationClosed`
  only to the client that posted the popup (dunst) is not covered. The
  watch starts only in the running daemon (never in tests) and retries
  with a growing wait when the session bus is missing or drops.

### Changed

- screensaver-inhibit, sendnotifications and shareinputdevices are now
  off by default, as in KDE Connect; turn one on with `[plugins] enable`
  or per device. Fixes #102.
- A route that sends to a connected device answers 409 `PLUGIN_DISABLED`
  when the plugin behind it is turned off for that device, and the API
  spec now says so. A device that is not connected is still reported as
  not connected first. `POST /api/v1/clipboard` sends only to the
  devices the clipboard plugin is on for; the others count as neither
  sent nor failed.
- `POST /api/v1/devices/{id}/notification` (and the web UI's test
  notification) now sends as the sendnotifications plugin, the one that
  sends notifications to the phone in KDE Connect. Since that plugin is
  off by default, the route answers 409 `PLUGIN_DISABLED` until it is
  turned on for the device. It used to send while the notification
  plugin was on. Turning sendnotifications on for a device also forwards
  your desktop's notifications to it, as in KDE Connect; there is no
  switch for the route alone. When the request sets no `ticker`, the
  default (all the phone shows) now carries the text too, `title: text`,
  not `appName: title`, and an empty `text` is left out of the packet,
  as KDE Connect leaves it out.
- An mDNS resolve now answers with our UDP identity to the resolved
  address and lets the peer dial us, which is what both reference
  implementations do. Until now the daemon dialed the resolved SRV port
  directly; kdeconnectd can announce SRV port 0 (its announcer captures
  the TCP port before the listener binds), so every such dial failed and
  only the reverse-connection fallback ever connected it. The resolve
  log line (`mdns_device_resolved`) now carries `srv_port`, so a peer
  announcing 0 is visible in the journal. One regression, accepted: a
  peer whose only private address is IPv6 used to be reached by a
  direct dial from the resolve and is now skipped (`mdns_resolve_skipped`
  with `reason = "ipv6_only"`), because the TCP listener is IPv4-only
  and a unicast there would invite a dial nothing answers. A peer that
  also has an IPv4 address still connects over UDP broadcast or by
  dialing us over IPv4; one with no IPv4 address at all, which the old
  direct dial could still reach outbound, is unreachable on this leg
  until the listener is dual-stack. The
  resolve also no longer creates a device-list entry: an unknown peer
  used to appear in `/api/v1/devices` (and so the web UI and the
  `devices` command) merely for being mDNS-resolved, with no
  capabilities; it now appears once a link completes, which is also how
  both references behave. (vk #1101)
- The mDNS identity unicast is rate-limited per peer address, the same
  one-second window the outbound dial it replaced already used. Without
  it the resolve leg would have been the one discovery path a spoofed
  announce could drive unthrottled. (vk #1101)

### Fixed

- A file share whose request packet cannot be sent answers with that
  failure's own status (503 for a dropped link, 400 for a packet type the
  phone does not take, 409 for a plugin that is off) instead of 500. A
  share to a device the share plugin is off for is refused before the
  upload takes a transfer slot.
- `rust-connect` commands that take a device refuse an empty device
  argument. An empty string matched every device id as a prefix, so with
  one device known, `unpair ""` unpaired it.
- A failed write to `wl-copy`, `xclip` or `xsel` no longer leaves the tool
  behind as a zombie process; the tool is stopped and reaped, and the
  write error is reported as before.
- The mDNS send-storm sensor no longer reports a false storm, or a
  negative send rate, after a failed metrics fetch or a counter reset:
  either one starts a new baseline instead of being compared.
- A file or icon transfer from a phone linked over an IPv6 link-local
  address is dialled on the link's interface (its scope id is kept); the
  dial used to fail.

- Phone notifications already on the desktop no longer pop up again when
  rust-connect restarts, whether it was stopped cleanly or crashed, as long
  as `$XDG_RUNTIME_DIR` is set (without it the daemon warns at start and
  keeps the memory in RAM only). Which ones were shown is kept in
  `$XDG_RUNTIME_DIR/rust-connect/notifications-shown.json` (the phone's id
  and a hash of the content, never the text), written each time a popup
  appears or is cleared, when the phone disconnects and when the daemon
  shuts down. The folder is emptied at reboot, so after a reboot the phone's
  notifications pop up once more. The memory holds at most 500 notifications
  per phone; past that, the ones closest to expiring are forgotten and pop
  up again if the phone re-sends them. The packaged systemd unit creates the
  folder and lets the daemon write to it. A phone notification whose desktop
  post failed is posted again on its next re-send instead of being treated
  as already shown. After a restart, until the notification server is
  confirmed unchanged (see Added), a cancel from the phone cannot close a
  popup shown before the restart, and a changed notification appears as a
  new popup beside the old one instead of replacing it.
- Desktop notifications no longer need `DISPLAY` or `WAYLAND_DISPLAY` in the
  daemon's environment, and a failure to show one is logged as a warning
  once per outage (later failures in the same outage log at debug level)
  instead of a warning per notification.
- The identity unicast (the mDNS resolve and the reverse-connection fallback
  after a failed dial) still goes to UDP 1716, where stock phones listen, and
  now also goes to the configured `udp_port` when that is different. Two nodes
  that both set the same custom `udp_port` can now find each other this way,
  and a custom-port node still reaches a stock phone.

## [0.2.0] - 2026-09-07

### Added

- mDNS storm sensor: the browse loop samples `ServiceDaemon::get_metrics`
  every 60 s, sums the outbound-packet-send counters (`register-resend`,
  `unregister-resend`, `respond`, and the three `cache-refresh-*` packets),
  and logs `event = "mdns_send_storm"` at WARN with the moved deltas when
  sends per minute cross `MDNS_STORM_THRESHOLD_PER_MIN` (600/min ≈ 10/s,
  ~12× the steady-state rate). A failed `get_metrics` is logged once at
  DEBUG and skipped — the sensor never ends the browse loop.
- `GET /api/v1/events` sends a `: keepalive` comment every 15 seconds so
  a dead upstream surfaces as a closed connection within ~15s rather
  than a half-open socket the client believes is still live. Cadence
  sits below typical reverse-proxy idle timeouts.
- `GET /api/v1/events` includes a `kind` discriminator on every event
  frame, in `<enum>.<variant>` form (`device.discovered`,
  `device.state_changed`, `plugin.notification`, …). Existing
  `event_type` / `type` fields are preserved unchanged so existing
  consumers keep working; the `kind` key namespaces the two source
  enums on a single shared vocabulary.
- `GET /api/v1/events` carries an `id: <n>` line on every snapshot,
  event, and lagged frame: a per-connection counter starting at 1 with
  no gaps (keepalives carry none and consume none), for correlating
  frames in a client log. `Last-Event-ID` resume is not implemented.
- `GET /api/v1/events` ships a named `event: snapshot` frame as the
  first frame on every (re)connect, carrying the same JSON
  `GET /api/v1/devices` returns in its `data` envelope (full
  `pair_state` + `verification_key` overlay applied), and again in the
  same chunk as every `lagged` frame. Lets a fresh or lagged subscriber
  render the device pane without a follow-up REST call.
- The binary knows its build: `rust-connect --version` prints
  `<version> (<git sha>[-dirty])` and `GET /api/v1/health` carries a
  `build` object with `version`, `git_sha`, and `dirty`, so an installed
  daemon can be compared to `origin/main` (vk #973).
- Split-brain detector: an identity announcing from one of this host's own
  addresses under a foreign device id logs `split_brain_suspected` (three
  such incidents in a month competed for the paired phones), and a port
  1716 bind failure names the process holding the port instead of
  guessing.

- The systemd journal is now the log sink under systemd, as structured
  records: every log line's `event` field is a journal field, so
  `journalctl --user -u rust-connect EVENT=split_brain_suspected` works
  and the journal no longer holds two lines per event with terminal
  colour codes. On a terminal the output is text; `LOG_FORMAT=json` still
  selects JSON lines.
- `GET /api/v1/devices` documents its `page` and `limit` query parameters
  (it honoured them before; the spec did not say so).

### Changed

- Every REST response body is a typed schema in the OpenAPI spec: the
  `GenericResponse` alias (`data: {}`) is gone, each endpoint returns a
  named struct, and `tests/openapi_lint.rs` pins the count of untyped
  200 bodies at zero. Wire shapes are unchanged; per-endpoint
  serialization tests compare each struct to the literal it replaced.
- The `X-Request-ID` response header and the envelope's
  `metadata.request_id` are now the same id, and it is the id the
  `api_request` / `api_response` log lines carry. They were three
  independent UUIDs.
- The per-IP API rate limiter is off when the API binds a loopback
  address (the default): every local client was 127.0.0.1 and shared one
  100-requests-per-minute bucket. A non-loopback bind keeps the limiter,
  and its counter update is now atomic.
- The systemd unit no longer sets `RUST_LOG`; `log_level` in config.toml
  is the source of truth and `RUST_LOG` (in a drop-in) is the override.
- Dropped an unused `config` crate (a 54-crate subtree) and three unused
  dev-dependencies; 273 → 250 crates in a production build.
- The tool catalogue at `GET /api/v1/tools` moved from a hand-written
  match in the API layer onto the `Plugin` trait itself. Each plugin
  that owns a REST route now declares its `Tool` entries from
  `tools()`; the API layer walks the registry, applies
  `is_backend_available`, and dedupes+sorts. Wire shape (JSON, OpenAPI
  schema) is byte-identical. Pinned by `tests/route_table_lint.rs`
  (nine-name pin, default-empty pin, and a device-route ratchet).

### Fixed

- `cargo test` on the same host as a running daemon no longer reaches it:
  a failing dial inside the suite used to unicast the fixture identity to
  `<peer>:1716` as the reverse-connection fallback, which on the daemon
  host is the live daemon, and test builds could bind the production port
  alongside it. Test builds now use a port outside the KDE Connect range
  for both, and refuse the production port outright.
- A split-brain identity (a foreign device id announcing from one of this
  host's own addresses) is now refused, not just logged: no registry
  record, no dial. Previously the daemon warned and then registered and
  dialed the other daemon anyway.
- The deb's postinst no longer runs `systemctl --global enable`, which
  started a daemon in every user manager on the host, greeter users
  included (Fedora's `gdm-greeter` ran its own instance at every boot with
  a fresh identity, dialed paired phones, and held port 1716 until login).
  Upgrading now removes a prior global enable; enabling is per user with
  `systemctl --user enable --now rust-connect.service`.
  Pinned by `tests/packaging_lint.rs`.
- `devices.json` was written as `{}` on every save: the device registry
  borrowed its paired-ids handle from a pairing handler that was then
  discarded, so no device ever counted as paired for persistence or for the
  unpaired-eviction cap. Device records now survive a restart.
- SFTP mounts target the address of the authenticated link, never the `ip`
  the packet claims, and the `user`/`path` fields are validated before they
  become sshfs arguments (a `user` beginning `-oProxyCommand=` was command
  execution from a paired peer).
- A send that fails or times out now tears the link down instead of leaving
  a half-written packet queued ahead of the next one, which the peer then
  dropped along with it.
- `cargo test` no longer announces fixture identities to real KDE Connect
  peers on the LAN: test builds use a test-only mDNS service type.

## [0.1.0] - 2026-08-05

First public release. Everything below is the initial feature set rather
than a delta against a previous version.

### Added

- KDE Connect protocol on the LAN: UDP discovery, TCP transport, TLS 1.2
  with mutual authentication and TOFU certificate pinning, and SAS pairing
  byte-compatible with the Android app's `PairingHandler`.
- 25 plugins: ping, battery, notification, sms, clipboard, share, mpris,
  telephony, pausemusic, connectivity, sftp, mousepad, lock, systemvolume,
  findmyphone, findthisdevice, presenter, contacts, runcommand,
  sendnotifications, remotekeyboard, digitizer, screensaver-inhibit,
  remotecommands, and shareinputdevices.
- Real desktop integration for clipboard (wl-clipboard, both directions
  with echo suppression) and MPRIS (zbus on the session bus, player
  discovery plus play/pause/seek/volume relay). Both degrade to a logged
  no-op rather than failing when the session is unavailable.
- REST API at `/api/v1/` with an OpenAPI spec at `/api-docs/openapi.json`
  and Swagger UI at `/docs`.
- SSE event stream at `/api/v1/events`, carrying device and plugin events
  on one connection.
- Embedded troubleshooting web UI served from the binary at `/ui`.
- CLI client mode: `status`, `devices`, `pair`, `unpair`, `ping`, `share`,
  and `clipboard` drive a running daemon over its REST API, with `--json`
  output, `--api-url` / `--api-key` (and `RUST_CONNECT_API_URL` /
  `RUST_CONNECT_API_KEY`) overrides, device-id prefix matching, and
  distinct exit codes for API errors (1) and an unreachable daemon (2).
- Multipart file upload on the share endpoint, streamed rather than
  buffered.
- cargo-fuzz targets over `PacketSerializer::deserialize` and the UDP
  identity decode path, with a seeded corpus covering valid packets and
  boundary cases, a 60-second CI smoke pass per target on protocol PRs,
  and a weekly ten-minute run.
- systemd **user** unit plus an installer script, and a Debian package
  build. The unit is deliberately a user unit: identity, pairing state,
  desktop notifications, and downloads all live inside the session.

### Changed

- Trust-core rewrite. Pairing semantics now match the Android app rather
  than approximating it: peer certificates are verified before any write,
  identities are cross-checked and target fields honored, self-connections
  are refused on both dial paths, expired pending requests are treated as
  not-paired, the 1800-second staleness gate applies only to `pair: true`,
  and received device names are sanitized the way Android sanitizes them.
- openssl removed from production dependencies. Certificate handling uses
  rcgen, x509-parser, and sha2; openssl remains a dev-dependency for test
  fixtures only.
- CLI migrated to clap.
- rustls pinned to TLS 1.2 with the `tls12` feature explicitly enabled.
  It is not a default feature under `default-features = false`, and KDE
  Connect requires TLS 1.2, so omitting it is a silent interop break.

### Fixed

- Pairing: plugin init packets are sent on every pairing-completion path;
  stale self-keyed paired entries are pruned; the SAS is available on
  daemon-initiated pairing because the peer certificate is staged first.
- Connections: same-certificate duplicate inbound connections are
  deduplicated against a healthy existing link instead of replacing it.
- Notifications: the reply handle is captured from `requestReplyId`.
- SMS: conversations are requested with the request packet.
- Contacts: vCard 2.1 group prefixes are stripped when parsing fields.
- runcommand: timeouts kill the whole process group, and streamed output
  is capped.
- Device records and notification history report consistent state;
  capabilities are read on the inbound path and `paired_at` comes from the
  pairing record.

### Security

- Hardening pass covering the REST API bind default, API key file
  permissions, and share-transfer size caps.
- The runcommand allowlist ships empty: the advertised command list is
  `{}` and every request is refused until an operator configures one.
- `cargo audit` and `cargo deny` run in CI, weekly as well as per-PR, so
  new advisories surface between commits.

[Unreleased]: https://github.com/georgeglarson/rust-connect/compare/v0.8.15...HEAD
[0.8.15]: https://github.com/georgeglarson/rust-connect/compare/v0.8.14...v0.8.15
[0.8.14]: https://github.com/georgeglarson/rust-connect/compare/v0.8.13...v0.8.14
[0.8.13]: https://github.com/georgeglarson/rust-connect/compare/v0.8.12...v0.8.13
[0.8.12]: https://github.com/georgeglarson/rust-connect/compare/v0.8.11...v0.8.12
[0.8.11]: https://github.com/georgeglarson/rust-connect/compare/v0.8.10...v0.8.11
[0.8.10]: https://github.com/georgeglarson/rust-connect/compare/v0.8.9...v0.8.10
[0.8.9]: https://github.com/georgeglarson/rust-connect/compare/v0.8.8...v0.8.9
[0.8.8]: https://github.com/georgeglarson/rust-connect/compare/v0.8.7...v0.8.8
[0.8.7]: https://github.com/georgeglarson/rust-connect/compare/v0.8.6...v0.8.7
[0.8.6]: https://github.com/georgeglarson/rust-connect/compare/v0.8.5...v0.8.6
[0.8.5]: https://github.com/georgeglarson/rust-connect/compare/v0.8.4...v0.8.5
[0.8.4]: https://github.com/georgeglarson/rust-connect/compare/v0.8.3...v0.8.4
[0.8.3]: https://github.com/georgeglarson/rust-connect/compare/v0.8.2...v0.8.3
[0.8.2]: https://github.com/georgeglarson/rust-connect/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/georgeglarson/rust-connect/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/georgeglarson/rust-connect/compare/v0.7.1...v0.8.0
[0.7.1]: https://github.com/georgeglarson/rust-connect/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/georgeglarson/rust-connect/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/georgeglarson/rust-connect/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/georgeglarson/rust-connect/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/georgeglarson/rust-connect/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/georgeglarson/rust-connect/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/georgeglarson/rust-connect/compare/v0.3.3...v0.4.0
[0.3.3]: https://github.com/georgeglarson/rust-connect/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/georgeglarson/rust-connect/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/georgeglarson/rust-connect/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/georgeglarson/rust-connect/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/georgeglarson/rust-connect/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/georgeglarson/rust-connect/releases/tag/v0.1.0
