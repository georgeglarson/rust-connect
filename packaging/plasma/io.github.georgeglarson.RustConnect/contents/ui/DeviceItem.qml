pragma ComponentBehavior: Bound

import QtCore
import QtQuick
import QtQuick.Dialogs as QtDialogs
import QtQuick.Layouts
import org.kde.kirigami as Kirigami
import org.kde.plasma.components as PlasmaComponents
import org.kde.plasma.extras as PlasmaExtras

PlasmaComponents.ItemDelegate {
    id: root

    required property var bus
    required property string deviceId
    /// As `devices()` has it; null for the moment it goes away.
    required property var device

    readonly property var notifications: device?.notifications ?? []
    property bool showsNotifications: false
    property string problem: ""

    /// Show why, if it does not work. Promises whether it did.
    function tell(asked) {
        problem = "";
        return asked.then(() => true, error => {
            problem = error.message;
            return false;
        });
    }

    /// The same for what answers with why it did not work.
    function tellWhy(asked) {
        return tell(asked.then(why => {
            if (why) {
                throw new Error(why);
            }
        }));
    }

    hoverEnabled: false
    down: false
    background: Item {}
    padding: Kirigami.Units.largeSpacing

    QtDialogs.FileDialog {
        id: files
        title: i18n("Please choose a file")
        currentFolder: StandardPaths.standardLocations(StandardPaths.HomeLocation)[0]
        modality: Qt.NonModal
        fileMode: QtDialogs.FileDialog.OpenFiles
        onAccepted: root.tell(root.bus.share(root.deviceId, selectedFiles))
    }

    PlasmaExtras.Menu {
        id: menu
        visualParent: more
        placement: PlasmaExtras.Menu.BottomPosedLeftAlignedPopup

        PlasmaExtras.MenuItem {
            icon: "document-share"
            visible: root.device?.canShare ?? false
            text: i18n("Share file")
            onClicked: files.open()
        }
        PlasmaExtras.MenuItem {
            icon: "klipper"
            visible: root.device?.canSendClipboard ?? false
            text: i18n("Send Clipboard")
            onClicked: root.tell(root.bus.sendClipboard(root.deviceId))
        }
        PlasmaExtras.MenuItem {
            icon: "irc-voice"
            visible: root.device?.canRing ?? false
            text: i18n("Ring my phone")
            onClicked: root.tell(root.bus.ring(root.deviceId))
        }
        PlasmaExtras.MenuItem {
            icon: "document-open-folder"
            visible: root.device?.canBrowse ?? false
            text: i18n("Browse this device")
            onClicked: root.tellWhy(root.bus.browse(root.deviceId))
        }
        PlasmaExtras.MenuItem {
            icon: "message-new"
            visible: root.device?.hasMessages ?? false
            text: i18n("SMS Messages")
            onClicked: root.tell(root.bus.messages(root.deviceId))
        }
    }

    DropArea {
        anchors.fill: parent
        onDropped: drop => {
            if (drop.hasUrls && root.device?.canShare) {
                root.tell(root.bus.share(root.deviceId, drop.urls));
                drop.accepted = true;
            }
        }
    }

    contentItem: ColumnLayout {
        spacing: Kirigami.Units.smallSpacing

        RowLayout {
            spacing: Kirigami.Units.smallSpacing

            Kirigami.Heading {
                Layout.fillWidth: true
                level: 2
                text: root.device?.name ?? ""
                textFormat: Text.PlainText
                elide: Text.ElideRight
                maximumLineCount: 1
            }

            PlasmaComponents.ToolButton {
                id: monitor
                visible: !!root.device?.monitor
                icon.name: "krdc"
                text: i18n("Virtual Display")
                display: PlasmaComponents.AbstractButton.IconOnly
                checked: root.device?.monitor?.active ?? false
                PlasmaComponents.ToolTip.text: text
                PlasmaComponents.ToolTip.visible: hovered
                onClicked: root.tellWhy(root.bus.monitor(root.deviceId, !root.device.monitor.active))
            }

            Kirigami.Icon {
                id: signalIcon
                visible: !!root.device?.signal && valid
                source: root.device?.signal?.icon ?? ""
                implicitWidth: Kirigami.Units.iconSizes.small
                implicitHeight: implicitWidth

                HoverHandler {
                    id: overSignal
                }
                PlasmaComponents.ToolTip.text: root.device?.signal?.text ?? ""
                PlasmaComponents.ToolTip.visible: overSignal.hovered
            }
            PlasmaComponents.Label {
                visible: !!root.device?.signal && !signalIcon.valid
                text: root.device?.signal?.text ?? ""
                textFormat: Text.PlainText
            }

            Kirigami.Icon {
                visible: !!root.device?.battery
                source: root.device?.battery?.icon ?? ""
                implicitWidth: Kirigami.Units.iconSizes.small
                implicitHeight: implicitWidth
            }
            PlasmaComponents.Label {
                visible: !!root.device?.battery
                text: i18nc("Battery charge percentage", "%1%", root.device?.battery?.charge ?? 0)
                textFormat: Text.PlainText
            }

            PlasmaComponents.ToolButton {
                id: more
                icon.name: "application-menu"
                text: i18n("More options…")
                display: PlasmaComponents.AbstractButton.IconOnly
                PlasmaComponents.ToolTip.text: text
                PlasmaComponents.ToolTip.visible: hovered
                onClicked: menu.openRelative()
            }
        }

        PlasmaComponents.Label {
            Layout.fillWidth: true
            visible: text !== ""
            text: root.problem
            textFormat: Text.PlainText
            color: Kirigami.Theme.negativeTextColor
            wrapMode: Text.Wrap
        }

        RowLayout {
            visible: root.device?.canType ?? false

            PlasmaComponents.Label {
                text: i18n("Remote Keyboard")
            }
            PlasmaComponents.TextField {
                Layout.fillWidth: true
                // Typed there and not here.
                Keys.onPressed: event => {
                    root.tell(root.bus.type(root.deviceId, event.key, event.modifiers, event.text));
                    event.accepted = true;
                }
            }
        }

        RowLayout {
            visible: root.notifications.length > 0

            PlasmaComponents.ToolButton {
                Layout.fillWidth: true
                icon.name: root.showsNotifications ? "arrow-down" : LayoutMirroring.enabled ? "arrow-left" : "arrow-right"
                text: i18n("Notifications")
                onClicked: root.showsNotifications = !root.showsNotifications
            }
            PlasmaComponents.ToolButton {
                visible: root.notifications.some(one => one.dismissable)
                icon.name: "edit-clear-history"
                text: i18n("Dismiss all notifications")
                display: PlasmaComponents.AbstractButton.IconOnly
                PlasmaComponents.ToolTip.text: text
                PlasmaComponents.ToolTip.visible: hovered
                onClicked: root.notifications.filter(one => one.dismissable)
                    .forEach(one => root.tell(root.bus.dismiss(root.deviceId, one.id)))
            }
        }

        Repeater {
            model: Kept {
                keys: root.showsNotifications ? root.notifications.map(one => one.id) : []
            }
            delegate: NotificationItem {
                id: item
                required property string key
                Layout.fillWidth: true
                notification: root.notifications.find(one => one.id === key) ?? null
                onDismissed: root.tell(root.bus.dismiss(root.deviceId, key))
                onReplied: said => root.tell(root.bus.reply(root.deviceId, key, said)).then(went => item.answered(went))
            }
        }

        RowLayout {
            visible: (root.device?.commands.length ?? 0) > 0 || (root.device?.canAddCommand ?? false)

            PlasmaComponents.Label {
                Layout.fillWidth: true
                text: i18n("Run command")
            }
            PlasmaComponents.ToolButton {
                visible: root.device?.canAddCommand ?? false
                icon.name: "list-add"
                text: i18n("Add command")
                display: PlasmaComponents.AbstractButton.IconOnly
                PlasmaComponents.ToolTip.text: text
                PlasmaComponents.ToolTip.visible: hovered
                onClicked: root.tell(root.bus.editCommands(root.deviceId))
            }
        }

        Repeater {
            model: root.device?.commands ?? []
            delegate: PlasmaComponents.ItemDelegate {
                id: command
                required property var modelData
                Layout.fillWidth: true
                text: modelData.name
                onClicked: root.tell(root.bus.run(root.deviceId, modelData.key))
                contentItem: ColumnLayout {
                    spacing: 0
                    PlasmaComponents.Label {
                        Layout.fillWidth: true
                        text: command.modelData.name
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                    }
                    PlasmaComponents.Label {
                        Layout.fillWidth: true
                        text: command.modelData.command
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        font: Kirigami.Theme.smallFont
                        opacity: 0.7
                    }
                }
            }
        }
    }
}
