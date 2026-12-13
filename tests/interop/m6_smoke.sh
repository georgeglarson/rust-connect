#!/usr/bin/env bash
# M6: programs made for KDE Connect, with rust-connect as their daemon.
#
# kdeconnectd is the other device here. rust-connect has a session bus of its
# own, where it takes the name org.kde.kdeconnect, and KDE's command line tool
# and the QML module of its Plasma widget talk to it there.
#
# RC_M6_SABOTAGE=no-bus starts rust-connect without that bus: every check
# after the pairing must fail.

set -u

RC_BIN="${RC_M6_BIN:-}"
RC_SABOTAGE="${RC_M6_SABOTAGE:-}"
MILESTONE_PREFIX="m6"
WORK_PREFIX="rc-m6"

# shellcheck source=tests/interop/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
FAILURES=()

# ------------------------------------------------------- a bus for rust-connect
# The sweep at the end finds it by its path.
mkdir -p "$WORK/rust-bus"
sed "s|<listen>.*</listen>|<listen>unix:path=$WORK/rust-bus/bus</listen>|" \
    "$WORK/bus.conf" >"$WORK/rust-bus/bus.conf"
dbus-daemon --config-file="$WORK/rust-bus/bus.conf" --fork || die "second dbus-daemon failed"
RUST_BUS="unix:path=$WORK/rust-bus/bus"
[[ "$RC_SABOTAGE" == "no-bus" ]] || RC_DBUS_SESSION_BUS="$RUST_BUS"

# A program of KDE's that has rust-connect for its daemon.
theirs() { env "${KDE_ENV[@]}" "DBUS_SESSION_BUS_ADDRESS=$RUST_BUS" "$@"; }
cli() { theirs "$KDE_CLI" "$@" 2>>"$WORK/cli.err"; }
kde_log_has() { grep -qF -- "$1" "$KDE_LOG"; }

# ---------------------------------------------------------------- the devices
start_kde
start_rust
nudge_kde_for_discovery
wait_for_mutual_discovery 60
[[ -n "$RUST_ID" ]] || die "discovery failed"

# kdeconnectd writes the hyphens of an id as underscores.
is_us() { [[ "$(cli --my-id | tr - _)" == "$RUST_ID" ]]; }
is_us
check "--my-id is the id of rust-connect" "$?" "$(cli --my-id)"
listed() { [[ "$(cli --list-devices --id-name-only)" == *"$KDE_ID $KDE_NAME"* ]]; }
wait_for 10 "the device in --list-devices" listed
check "--list-devices has the other device" "$?" "$(cli --list-devices)"

# ---------------------------------------------------------------- pairing
wait_for 30 "kde device object" kde_device_ready_for_pairing "$RUST_ID"
cli -d "$KDE_ID" --pair
kde_is_asked() { [[ "$(kde_pair_state_as_int "$RUST_ID")" == "2" ]]; }
wait_for 20 "the request at kdeconnectd" kde_is_asked
check "--pair asks the device" "$?" "pair state $(kde_pair_state_as_int "$RUST_ID")"
[[ "$RC_SABOTAGE" == "no-bus" ]] && rust_pair "$KDE_ID" >/dev/null
wait_for 20 "the request at kdeconnectd" kde_is_asked
kde_accept_pairing "$RUST_ID" >/dev/null
wait_for_paired_both "$RUST_ID" "$KDE_ID" || die "not paired"
is_available() { [[ "$(cli --list-available --id-only)" == "$KDE_ID" ]]; }
wait_for 10 "the device in --list-available" is_available
check "--list-available has it once it is paired" "$?" "$(cli --list-available)"
cli -d "$KDE_ID" --encryption-info | grep -q "SHA256 fingerprint of remote device certificate is: ..:"
check "--encryption-info has the fingerprints" "$?" "$(cli -d "$KDE_ID" --encryption-info)"

# ---------------------------------------------------------------- doing things
start_notif_server
start_notify_monitor
shown() { grep -qF -- "$1" "$NOTIFY_MONITOR_LOG"; }
cli -d "$KDE_ID" --ping-msg "hello from their tool"
wait_for 10 "the ping at kdeconnectd" shown "hello from their tool"
check "--ping-msg is shown by the device" "$?" "nothing of it in $NOTIFY_MONITOR_LOG"

echo "m6 file" >"$WORK/m6 file.txt"
KDE_DOWNLOADS="$KDE_HOME/home/Downloads"
mkdir -p "$KDE_DOWNLOADS"
cli -d "$KDE_ID" --share "$WORK/m6 file.txt"
arrived() { cmp -s "$WORK/m6 file.txt" "$KDE_DOWNLOADS/m6 file.txt"; }
wait_for 20 "the file at kdeconnectd" arrived
check "--share sends a file" "$?" "$(ls "$KDE_DOWNLOADS")"

cli -d "$KDE_ID" --share "https://example.org/m6"
got_link() { grep -F "shareReceived" "$MONITOR_LOG" | grep -qF "https://example.org/m6"; }
wait_for 10 "the link at kdeconnectd" got_link
check "--share sends a link" "$?" "no shareReceived of it in $MONITOR_LOG"

cli -d "$KDE_ID" --ring
wait_for 10 "the ring at kdeconnectd" kde_log_has "kdeconnect.plugin.findthisdevice"
check "--ring reaches the device" "$?" "nothing in $KDE_LOG"

# ---------------------------------------------------------------- the widget
# What the Plasma widget is built from: its list of devices, and a plugin of
# one of them.
cat >"$WORK/widget.qml" <<EOF
import QtQuick
import QtQml.Models
import org.kde.kdeconnect as KDEConnect

Item {
    Instantiator {
        model: KDEConnect.DevicesModel {
            displayFilter: KDEConnect.DevicesModel.Paired | KDEConnect.DevicesModel.Reachable
        }
        delegate: QtObject {
            required property string name
            required property string deviceId
            readonly property var share: KDEConnect.PluginChecker {
                device: KDEConnect.DeviceDbusInterfaceFactory.create(deviceId)
                pluginName: "share"
                onAvailableChanged: {
                    if (!available) return;
                    console.warn("WIDGET", name, deviceId);
                    KDEConnect.ShareDbusInterfaceFactory.create(deviceId).shareUrls(["file://$WORK/widget.txt"]);
                }
            }
        }
    }
}
EOF
echo "from the widget" >"$WORK/widget.txt"
if command -v qml-qt6 >/dev/null && [[ -d "$KDE_PREFIX/lib64/qml/org/kde/kdeconnect" ]]; then
    theirs QML_IMPORT_PATH="$KDE_PREFIX/lib64/qml" qml-qt6 "$WORK/widget.qml" >"$WORK/widget.log" 2>&1 &
    disown $! 2>/dev/null || true
    wait_for 20 "the device in the widget" grep -qF "WIDGET $KDE_NAME $KDE_ID" "$WORK/widget.log"
    check "the widget's list has the device and its plugins" "$?" "$(tail -5 "$WORK/widget.log")"
    wait_for 20 "the widget's file" cmp -s "$WORK/widget.txt" "$KDE_DOWNLOADS/widget.txt"
    check "the widget sends a file" "$?" "$(ls "$KDE_DOWNLOADS")"
else
    log "SKIP: the widget needs qml-qt6 and the QML module of KDE Connect"
fi

# ---------------------------------------------------------------- the end
cli -d "$KDE_ID" --unpair
wait_for 20 "kdeconnectd without the pairing" kde_is_unpaired "$RUST_ID"
check "--unpair ends the pairing on both" "$?" "pair state $(kde_pair_state_as_int "$RUST_ID")"

finish_milestone "M6 SMOKE"
