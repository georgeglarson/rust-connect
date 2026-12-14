import QtQuick
import org.kde.plasma.workspace.dbus as DBus

/// Everything one object says that changes what is shown.
DBus.SignalWatcher {
    signal heard

    busType: DBus.BusType.Session
    service: "org.kde.kdeconnect"

    // The names are those of the signals, after "dbus".
    function dbusactiveChanged() { heard(); }
    function dbusallNotificationsRemoved() { heard(); }
    function dbusautoShareDisabledChanged() { heard(); }
    function dbuscommandsChanged() { heard(); }
    function dbusdeviceListChanged() { heard(); }
    function dbusdeviceVisibilityChanged() { heard(); }
    function dbusnameChanged() { heard(); }
    function dbusnotificationPosted() { heard(); }
    function dbusnotificationRemoved() { heard(); }
    function dbusnotificationUpdated() { heard(); }
    function dbuspairStateChanged() { heard(); }
    function dbuspluginsChanged() { heard(); }
    function dbusreachableChanged() { heard(); }
    function dbusready() { heard(); }
    function dbusrefreshed() { heard(); }
    function dbusremoteStateChanged() { heard(); }

    // Said by the same objects, and nothing of it is shown.
    function dbusannouncedNameChanged() {}
    function dbuscustomDevicesChanged() {}
    function dbusdeviceAdded() {}
    function dbusdeviceRemoved() {}
    function dbuskeyPressReceived() {}
    function dbuslinkProvidersChanged() {}
    function dbuslinksChanged() {}
    function dbuspairingFailed() {}
    function dbuspairingRequestsChanged() {}
    function dbusstatusIconNameChanged() {}
    function dbustypeChanged() {}
}
