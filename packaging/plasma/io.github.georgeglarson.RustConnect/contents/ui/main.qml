pragma ComponentBehavior: Bound

import QtQuick
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.plasmoid
import org.kde.plasma.workspace.dbus as DBus

import "../code/devices.mjs" as Devices

PlasmoidItem {
    id: root

    readonly property bool inPanel: [
        PlasmaCore.Types.TopEdge,
        PlasmaCore.Types.RightEdge,
        PlasmaCore.Types.BottomEdge,
        PlasmaCore.Types.LeftEdge,
    ].includes(Plasmoid.location)

    /// Whether anything answers for KDE Connect here.
    readonly property bool isRunning: service.registered
    property var here: []
    property int paired: 0
    readonly property var bus: Devices.ask(call)

    /// Nothing else keeps a reply until it is there.
    readonly property var waiting: new Set()

    function call(path, iface, member, given, signature) {
        return new Promise((resolve, reject) => {
            const reply = DBus.SessionBus.asyncCall({
                service: Devices.SERVICE, path, iface, member, arguments: given, signature,
            });
            waiting.add(reply);
            reply.finished.connect(() => {
                waiting.delete(reply);
                if (reply.isError) {
                    reject(new Error(reply.error.message));
                } else {
                    resolve(Devices.plain(reply.value));
                }
            });
        });
    }

    property int turn: 0

    function refresh() {
        // Asked of a service that is not there, the bus would start one.
        if (!isRunning) {
            ++turn;
            here = [];
            paired = 0;
            return;
        }
        const asked = ++turn;
        bus.devices().then(now => {
            if (asked !== turn) {
                return;
            }
            paired = now.paired;
            if (JSON.stringify(now.here) !== JSON.stringify(here)) {
                here = now.here;
            }
        }).catch(error => {
            console.warn("Rust Connect:", error.message);
            later.restart();
        });
    }

    function openPage() {
        Qt.openUrlExternally("kdeconnect:/");
    }

    onIsRunningChanged: refresh()

    DBus.DBusServiceWatcher {
        id: service
        busType: DBus.BusType.Session
        watchedService: Devices.SERVICE
    }

    // A device that comes says several things at once.
    Timer {
        id: soon
        interval: 100
        onTriggered: root.refresh()
    }

    // It did not answer, and may say nothing that has this asked again.
    Timer {
        id: later
        interval: 5000
        onTriggered: root.refresh()
    }

    Instantiator {
        model: Kept {
            keys: root.isRunning ? Devices.watched(root.here).map(one => `${one.path} ${one.iface}`) : []
        }
        delegate: Listener {
            required property string key
            path: key.split(" ")[0]
            iface: key.split(" ")[1]
            onHeard: soon.restart()
        }
        // It may have said something before it was listened to.
        onObjectAdded: soon.restart()
    }

    Plasmoid.icon: "rust-connect"
    Plasmoid.status: here.length > 0 ? PlasmaCore.Types.ActiveStatus : PlasmaCore.Types.PassiveStatus
    Plasmoid.backgroundHints: inPanel ? PlasmaCore.Types.NoBackground : PlasmaCore.Types.DefaultBackground
    toolTipSubText: here.map(device => device.battery ? `${device.name}: ${device.battery.charge}%` : device.name).join("\n")

    Plasmoid.contextualActions: [
        PlasmaCore.Action {
            text: i18n("Open Rust Connect")
            icon.name: "configure"
            onTriggered: root.openPage()
        }
    ]

    compactRepresentation: Compact {
        widget: root
    }
    fullRepresentation: Full {
        widget: root
    }

    Component.onCompleted: refresh()
}
