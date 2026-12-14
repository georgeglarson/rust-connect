#!/bin/bash
# Put the launcher, its icon, the file managers' "Send to" entries and the
# widget for Plasma below a data directory:
# install.sh <data directory> [<path of the program>]
set -euo pipefail

DATA="$1"
PROGRAM="${2:-rust-connect}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# A desktop session may not have the program's directory in its PATH.
entry() {
    install -D -m "$3" "${HERE}/$1" "${DATA}/$2"
    sed -i "s|^Exec=rust-connect |Exec=${PROGRAM} |" "${DATA}/$2"
}

# The name is what desktops know the program by (APP_ID in shortcuts.rs).
entry rust-connect.desktop applications/io.github.georgeglarson.RustConnect.desktop 644
entry rust-connect-send.desktop Thunar/sendto/rust-connect.desktop 644
# Plasma runs one of the user's own only when it is executable.
entry rust-connect-dolphin.desktop kio/servicemenus/rust-connect.desktop 755

install -D -m 644 "${HERE}/rust-connect.metainfo.xml" \
    "${DATA}/metainfo/io.github.georgeglarson.RustConnect.metainfo.xml"
install -D -m 644 "${HERE}/rust-connect.svg" \
    "${DATA}/icons/hicolor/scalable/apps/rust-connect.svg"
for manager in nautilus nemo caja; do
    install -D -m 644 "${HERE}/rust_connect_send.py" \
        "${DATA}/${manager}-python/extensions/rust_connect_send.py"
done

# The widget for Plasma's panel. Nothing of an older one stays, and that one
# only goes when the new one is all there.
WIDGET=plasma/plasmoids/io.github.georgeglarson.RustConnect
OURS="${HERE}/../plasma/io.github.georgeglarson.RustConnect"
NEW="${DATA}/${WIDGET}.new"
rm -rf "${NEW}"
(cd "${OURS}" && find . -type f) | while read -r file; do
    install -D -m 644 "${OURS}/${file}" "${NEW}/${file}"
done
rm -rf "${DATA:?}/${WIDGET}"
mv "${NEW}" "${DATA}/${WIDGET}"
