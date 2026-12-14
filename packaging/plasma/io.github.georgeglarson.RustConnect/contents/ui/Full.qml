pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.kirigami as Kirigami
import org.kde.plasma.components as PlasmaComponents
import org.kde.plasma.extras as PlasmaExtras

PlasmaExtras.Representation {
    id: root

    required property var widget

    Layout.minimumWidth: Kirigami.Units.gridUnit * 18
    Layout.minimumHeight: Kirigami.Units.gridUnit * 12
    Layout.preferredWidth: Kirigami.Units.gridUnit * 22
    Layout.preferredHeight: Kirigami.Units.gridUnit * 22
    collapseMarginsHint: true

    PlasmaComponents.ScrollView {
        anchors.fill: parent
        contentWidth: availableWidth
        QQC2.ScrollBar.horizontal.policy: QQC2.ScrollBar.AlwaysOff

        contentItem: ListView {
            id: list
            clip: true
            // All of them stay, with what is being typed in them.
            cacheBuffer: 100000
            model: Kept {
                keys: root.widget.here.map(one => one.id)
            }
            delegate: DeviceItem {
                required property string key
                width: ListView.view.width
                deviceId: key
                bus: root.widget.bus
                device: root.widget.here.find(one => one.id === key) ?? null
            }

            PlasmaExtras.PlaceholderMessage {
                anchors.centerIn: parent
                width: parent.width - Kirigami.Units.gridUnit * 2
                visible: list.count === 0
                iconName: root.widget.paired > 0 ? "network-disconnect" : "rust-connect"
                text: {
                    if (!root.widget.isRunning) {
                        return i18n("Rust Connect is not running");
                    }
                    return root.widget.paired > 0
                        ? i18np("Paired device is unavailable", "All paired devices are unavailable", root.widget.paired)
                        : i18n("No paired devices");
                }
                helpfulAction: QQC2.Action {
                    enabled: root.widget.isRunning && root.widget.paired === 0
                    text: i18n("Pair a Device…")
                    icon.name: "list-add"
                    onTriggered: root.widget.openPage()
                }
            }
        }
    }
}
