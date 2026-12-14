#!/bin/bash
# Put the launcher, its icon, the file managers' "Send to" entries and the
# widget for Plasma below a data directory:
# install.sh <data directory> [<path of the program>]
set -euo pipefail

DATA="$1"
PROGRAM="${2:-rust-connect}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PO="${HERE}/../../po"

# The languages, where gettext is there to put them in. Without it what is
# installed here speaks English; the program has its own.
LANGUAGES=
if command -v msgfmt >/dev/null && command -v msggrep >/dev/null; then
    LANGUAGES="$(cat "${PO}/LINGUAS")"
else
    echo "No gettext here: the desktop's entries will be in English" >&2
fi

# put <kind for msgfmt> <file> <mode> <below the data directory>
put() {
    install -D -m "$3" "${HERE}/$2" "${DATA}/$4"
    if [ -n "${LANGUAGES}" ]; then
        env -u LINGUAS msgfmt "--$1" --template="${HERE}/$2" \
            -d "${PO}" -o "${DATA}/$4"
    fi
}

# Those of a language that is gone, or that gettext is no longer there for.
rm -f "${DATA}"/locale/*/LC_MESSAGES/rust-connect.mo

# messages <files it is used in> <below the data directory> <name>
messages() {
    for language in ${LANGUAGES}; do
        local to="${DATA}/$2/${language}/LC_MESSAGES"
        local found
        found="$(msggrep --location="$1" "${PO}/${language}.po")"
        # It may have none of these yet.
        if [ -n "${found}" ]; then
            mkdir -p "${to}"
            msgfmt -o "${to}/$3.mo" - <<< "${found}"
            chmod 644 "${to}/$3.mo"
        fi
    done
}

# A desktop session may not have the program's directory in its PATH.
entry() {
    put desktop "$1" "$3" "$2"
    sed -i "s|^Exec=rust-connect |Exec=${PROGRAM} |" "${DATA}/$2"
}

# The name is what desktops know the program by (APP_ID in shortcuts.rs).
entry rust-connect.desktop applications/io.github.georgeglarson.RustConnect.desktop 644
entry rust-connect-send.desktop Thunar/sendto/rust-connect.desktop 644
# Plasma runs one of the user's own only when it is executable.
entry rust-connect-dolphin.desktop kio/servicemenus/rust-connect.desktop 755

put xml rust-connect.metainfo.xml 644 \
    "metainfo/io.github.georgeglarson.RustConnect.metainfo.xml"
install -D -m 644 "${HERE}/rust-connect.svg" \
    "${DATA}/icons/hicolor/scalable/apps/rust-connect.svg"
for manager in nautilus nemo caja; do
    install -D -m 644 "${HERE}/rust_connect_send.py" \
        "${DATA}/${manager}-python/extensions/rust_connect_send.py"
done
messages "packaging/desktop/*.py" locale rust-connect

# The widget for Plasma's panel. Nothing of an older one stays, and that one
# only goes when the new one is all there.
ID=io.github.georgeglarson.RustConnect
WIDGET="plasma/plasmoids/${ID}"
OURS="${HERE}/../plasma/${ID}"
NEW="${DATA}/${WIDGET}.new"
rm -rf "${NEW}"
(cd "${OURS}" && find . -type f) | while read -r file; do
    install -D -m 644 "${OURS}/${file}" "${NEW}/${file}"
done
messages "packaging/plasma/${ID}/contents/ui/*.qml" "${WIDGET}.new/contents/locale" \
    "plasma_applet_${ID}"
# It is described as the launcher is.
LAUNCHER="${DATA}/applications/${ID}.desktop"
sed -n 's/[\\"]/\\&/g; s/^Comment\[\(.*\)\]=\(.*\)$/        "Description[\1]": "\2",/p' \
    "${LAUNCHER}" > "${NEW}/described"
sed -i "/^        \"Description\"/r ${NEW}/described" "${NEW}/metadata.json"
rm "${NEW}/described"
rm -rf "${DATA:?}/${WIDGET}"
mv "${NEW}" "${DATA}/${WIDGET}"
