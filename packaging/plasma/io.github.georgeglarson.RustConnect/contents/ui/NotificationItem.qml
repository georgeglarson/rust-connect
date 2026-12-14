pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Layouts
import org.kde.kirigami as Kirigami
import org.kde.plasma.components as PlasmaComponents

PlasmaComponents.ItemDelegate {
    id: root

    required property var notification
    property bool isReplying: false
    property bool isSending: false

    signal dismissed
    signal replied(said: string)

    function send() {
        if (answer.text !== "" && !isSending) {
            isSending = true;
            replied(answer.text);
        }
    }

    /// One that did not go can be sent again.
    function answered(went: bool) {
        isSending = false;
        if (went) {
            stop();
        }
    }

    function stop() {
        answer.text = "";
        isReplying = false;
    }

    text: notification?.title ?? ""
    // All of it, or a line of each.
    checkable: true

    contentItem: ColumnLayout {
        spacing: Kirigami.Units.smallSpacing

        RowLayout {
            Kirigami.Icon {
                source: root.notification?.icon || "notifications"
                implicitWidth: Kirigami.Units.iconSizes.smallMedium
                implicitHeight: implicitWidth
            }
            PlasmaComponents.Label {
                Layout.fillWidth: true
                text: root.notification?.app ?? ""
                textFormat: Text.PlainText
                elide: Text.ElideRight
                opacity: 0.8
            }
            PlasmaComponents.ToolButton {
                visible: root.notification?.repliable ?? false
                enabled: !root.isReplying
                icon.name: "mail-reply-sender"
                text: i18n("Reply")
                display: PlasmaComponents.AbstractButton.IconOnly
                PlasmaComponents.ToolTip.text: text
                PlasmaComponents.ToolTip.visible: hovered
                onClicked: {
                    root.isReplying = true;
                    answer.forceActiveFocus();
                }
            }
            PlasmaComponents.ToolButton {
                visible: root.notification?.dismissable ?? false
                icon.name: "window-close"
                text: i18n("Dismiss")
                display: PlasmaComponents.AbstractButton.IconOnly
                PlasmaComponents.ToolTip.text: text
                PlasmaComponents.ToolTip.visible: hovered
                onClicked: root.dismissed()
            }
        }

        Kirigami.Heading {
            Layout.fillWidth: true
            visible: text !== ""
            level: 4
            text: root.notification?.title ?? ""
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            elide: Text.ElideRight
            maximumLineCount: root.checked ? 1000 : 1
        }
        PlasmaComponents.Label {
            Layout.fillWidth: true
            visible: text !== ""
            text: root.notification?.text ?? ""
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            elide: Text.ElideRight
            maximumLineCount: root.checked ? 1000 : 1
        }

        RowLayout {
            visible: root.isReplying

            PlasmaComponents.ToolButton {
                icon.name: "dialog-cancel"
                text: i18n("Cancel")
                display: PlasmaComponents.AbstractButton.IconOnly
                onClicked: root.stop()
            }
            PlasmaComponents.TextArea {
                id: answer
                Layout.fillWidth: true
                readOnly: root.isSending
                placeholderText: i18nc("@info:placeholder", "Reply to %1…", root.notification?.app ?? "")
                wrapMode: TextEdit.Wrap
                Keys.onPressed: event => {
                    const isEnter = event.key === Qt.Key_Return || event.key === Qt.Key_Enter;
                    if (isEnter && !(event.modifiers & Qt.ShiftModifier)) {
                        root.send();
                        event.accepted = true;
                    } else if (event.key === Qt.Key_Escape) {
                        root.stop();
                        event.accepted = true;
                    }
                }
            }
            PlasmaComponents.ToolButton {
                enabled: answer.text !== "" && !root.isSending
                icon.name: "document-send"
                text: i18n("Send")
                onClicked: root.send()
            }
        }
    }
}
