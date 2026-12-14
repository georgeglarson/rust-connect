import QtQuick
import org.kde.kirigami as Kirigami
import org.kde.plasma.plasmoid

DropArea {
    id: root

    required property PlasmoidItem widget

    // To be dropped on a device in the list.
    onEntered: drag => {
        if (drag.hasUrls) {
            widget.expanded = true;
        }
    }

    MouseArea {
        anchors.fill: parent
        onClicked: root.widget.expanded = !root.widget.expanded
    }

    Kirigami.Icon {
        anchors.fill: parent
        source: Plasmoid.icon
    }
}
