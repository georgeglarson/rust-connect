# Plugin settings parity audit (2026-12-09)

Prompted by issue #102: rust-connect shipped without KDE Connect's per-device plugin on/off switch and without upstream's `EnabledByDefault: false` defaults. That gap is fixed in the same change as this audit. This audit asks the next question: which other per-plugin settings does upstream expose that rust-connect lacks?

Upstream: kdeconnect-kde at `cefe09d5` (2026-12-09); paths relative to `plugins/`. rust-connect: `c2e7ef5`. Method: every `kdeconnect_*_config.qml` page, plus every `config()->get*` call under `plugins/`. The `stateConfig` reads in mousepad and shareinputdevices store portal restore tokens and `sftp/config-sftp.h.cmake` is build-time; neither is a user setting.

Statuses: PRESENT (configurable), HARDCODED (behaves as upstream's default, not changeable), DIFFERENT (behaves unlike upstream's default), MISSING (feature absent).

| # | plugin | key | upstream default | controls | rust-connect | evidence (upstream; rust) |
|---|---|---|---|---|---|---|
| 1 | clipboard | `autoShare` (legacy `sendUnknown`) | true | push local clipboard changes automatically | HARDCODED | `clipboard/clipboardplugin.cpp:52-54,67,151`; `src/plugins/clipboard/mod.rs:123-157` |
| 2 | clipboard | `sendPassword` | true | also push content a password manager flags `x-kde-passwordManagerHint=secret` | HARDCODED (hint never read) | `clipboardplugin.cpp:56-59,68`, `clipboard/clipboardlistener.cpp:80-81`; no hint match in `src/plugins/clipboard/` |
| 3 | clipboard | `maxClipboardFileSizeMB` | 50 | cap for copied files/images | MISSING (file/image clipboard absent; functional-coverage Task 3.1) | `clipboardplugin.cpp:100,107,123-125`; `src/plugins/clipboard/mod.rs:443-460` |
| 4 | findthisdevice | `ringtone` | Oxygen-Im-Phone-Ring.ogg | sound when the phone rings this PC | DIFFERENT (bundled two-tone WAV, fixed) | `findthisdevice/findthisdeviceplugin.cpp:31`; `src/plugins/findthisdevice.rs:18-20,47` |
| 5 | pausemusic | `conditionTalking` | false | pause only once the call is answered | HARDCODED | `pausemusic/pausemusicplugin.cpp:33-43`; `src/plugins/pausemusic.rs:20-22,33-35` |
| 6 | pausemusic | `actionPause` | true | pause players during a call | HARDCODED | `pausemusicplugin.cpp:47,66`; `pausemusic.rs:33-35` |
| 7 | pausemusic | `actionMute` | false | mute sinks during a call | HARDCODED (backend exists, constant gates it) | `pausemusicplugin.cpp:48,55-63`; `pausemusic.rs:77` |
| 8 | pausemusic | `actionResume` | true | resume/unmute when the call ends | HARDCODED | `pausemusicplugin.cpp:50,117,128-130`; `pausemusic.rs:28-35,323` |
| 9 | presenter | `current` | PresenterRedDot.qml | laser-pointer overlay style | MISSING (no overlay; moves the real cursor) | `presenter/presenterplugin.cpp:85`; `src/plugins/presenter.rs:20-27,38-39` |
| 10 | runcommand | `commands` | `{}` | commands the phone can run here | PRESENT, but global, config-file only, restart needed; `canAddCommand=false` | `runcommand/runcommandplugin.cpp:64-66,82,193,195`; `src/config/settings.rs:43-50`, `src/plugins/runcommand/mod.rs:254-262` |
| 11 | sendnotifications | `generalPersistent` | false | when on, skip notifications that set a positive timeout | HARDCODED | `sendnotifications/dbusnotificationslistener.cpp:287`; `src/plugins/sendnotifications.rs:204` |
| 12 | sendnotifications | `generalIncludeBody` | true | include the body | HARDCODED | `dbusnotificationslistener.cpp:312-317,340`; `sendnotifications.rs:129-152` |
| 13 | sendnotifications | `generalSynchronizeIcons` | true | send the notification image | DIFFERENT (never sends an icon) | `dbusnotificationslistener.cpp:345-349`; `sendnotifications.rs:199,238` |
| 14 | sendnotifications | `generalUrgency` | 0 | minimum urgency to forward | HARDCODED | `dbusnotificationslistener.cpp:295-306`; `sendnotifications.rs:214-238` |
| 15 | sendnotifications | `applications` (+ `blacklistExpression`) | all active, empty regex | per-app off / content regex (config-file only upstream) | HARDCODED | `notificationslistener.cpp:38,47-77`; `sendnotifications.rs:214-238` |
| 16 | share | `incoming_path` | Downloads; `%1` = device name | where received files go | HARDCODED (`dirs::download_dir()`, no `%1`) | `share/shareplugin.cpp:44-49`; `src/plugins/share.rs:201-202` |
| 17 | shareinputdevices | `edge` | Left (2) | which screen edge hands input over | HARDCODED (`with_edge` test-only) | `shareinputdevices/shareinputdevicesplugin.cpp:122-131`; `src/plugins/shareinputdevices/mod.rs:99-100,509-517` |

Totals: PRESENT 1, HARDCODED 12, DIFFERENT 2, MISSING 2.

Not covered: upstream's global KNotification events (`kdeconnect.notifyrc`); behaviour of `dirs::download_dir()` vs Qt `DownloadLocation` with no XDG dir set; upstream behaviour was read from source, not run.

The table is the state on 2026-12-09. Built since: 1, 2 and 16 (0.4.0); 4 to 8 (2026-12-12). What is left is listed in [`ROADMAP.md`](../../ROADMAP.md).

Follow-up: [#110](https://github.com/georgeglarson/rust-connect/issues/110).
