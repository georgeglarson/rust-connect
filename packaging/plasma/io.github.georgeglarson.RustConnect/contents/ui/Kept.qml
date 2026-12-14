import QtQuick

/// A list that keeps what is shown for each of `keys` as the others come and
/// go. A plain list begins anew each time, and loses what is being typed.
ListModel {
    id: root

    property var keys: []

    function placeOf(key, from) {
        for (let i = from; i < count; ++i) {
            if (get(i).key === key) {
                return i;
            }
        }
        return -1;
    }

    onKeysChanged: {
        for (let i = count - 1; i >= 0; --i) {
            if (!keys.includes(get(i).key)) {
                remove(i);
            }
        }
        keys.forEach((key, i) => {
            const at = placeOf(key, i);
            if (at < 0) {
                insert(i, { key });
            } else if (at !== i) {
                move(at, i, 1);
            }
        });
    }
}
