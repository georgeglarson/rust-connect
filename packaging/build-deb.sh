#!/bin/bash
# Build host requirements (NOT installed by this script — install them
# yourself before running):
#   - Rust toolchain (rustup)
#   - pkg-config, libssl-dev, libdbus-1-dev, libxkbcommon-dev
#     libxkbcommon-dev is required because the shareinputdevices M3
#     EI transport links libxkbcommon unconditionally (the xkbcommon
#     crate's #[link]); the release binary's DT_NEEDS includes
#     libxkbcommon.so.0, so the .deb's Depends line in
#     packaging/deb/DEBIAN/control carries libxkbcommon0 too. This
#     script only invokes cargo + dpkg-deb; it does not install
#     apt packages itself.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

case "${1:-amd64}" in
    amd64)  TARGET="x86_64-unknown-linux-gnu" ;;
    arm64)  TARGET="aarch64-unknown-linux-gnu" ;;
    *) echo "ERROR: Unsupported architecture: ${1:-amd64} (supported: amd64, arm64)"; exit 1 ;;
esac
ARCH="${1:-amd64}"

VERSION=$(grep '^version' "$PROJECT_DIR/Cargo.toml" | head -1 | sed 's/.*"\(.*\)".*/\1/')
if [ -z "$VERSION" ]; then
    echo "ERROR: Could not extract version from Cargo.toml"
    exit 1
fi

DEB_DIR="${SCRIPT_DIR}/deb"
DEB_NAME="rust-connect_${VERSION}_${ARCH}"
BINARY="target/${TARGET}/release/rust-connect"

echo "==> Building rust-connect ${VERSION} for ${ARCH} (${TARGET})..."

cd "$PROJECT_DIR"
cargo build --release --target "$TARGET"

[ -f "$BINARY" ] || { echo "ERROR: Binary not found at $BINARY"; exit 1; }

echo "==> Assembling .deb package..."

rm -rf "${DEB_DIR:?}/usr" "${DEB_DIR:?}/lib" "${DEB_DIR:?}/etc"
mkdir -p "${DEB_DIR}/usr/bin"
mkdir -p "${DEB_DIR}/usr/lib/systemd/user"

cp "$BINARY" "${DEB_DIR}/usr/bin/rust-connect"
chmod 755 "${DEB_DIR}/usr/bin/rust-connect"

COMPLETIONS="${SCRIPT_DIR}/completions"
install -D -m 644 "${COMPLETIONS}/rust-connect.bash" \
    "${DEB_DIR}/usr/share/bash-completion/completions/rust-connect"
install -D -m 644 "${COMPLETIONS}/rust-connect.fish" \
    "${DEB_DIR}/usr/share/fish/vendor_completions.d/rust-connect.fish"
install -D -m 644 "${COMPLETIONS}/_rust-connect" \
    "${DEB_DIR}/usr/share/zsh/vendor-completions/_rust-connect"

"${SCRIPT_DIR}/desktop/install.sh" "${DEB_DIR}/usr/share"

install -D -m 644 "${SCRIPT_DIR}/firewall/rust-connect.xml" \
    "${DEB_DIR}/usr/lib/firewalld/services/rust-connect.xml"
install -D -m 644 "${SCRIPT_DIR}/firewall/ufw" \
    "${DEB_DIR}/etc/ufw/applications.d/rust-connect"

install -D -m 644 "${SCRIPT_DIR}/udev/70-rust-connect.rules" \
    "${DEB_DIR}/usr/lib/udev/rules.d/70-rust-connect.rules"
install -D -m 644 "${SCRIPT_DIR}/udev/rust-connect.conf" \
    "${DEB_DIR}/usr/lib/modules-load.d/rust-connect.conf"

# rust-connect is a USER service (session DBus, $HOME, ~/Downloads — see the
# unit's own comment), so the unit ships to /usr/lib/systemd/user/, not
# /lib/systemd/system/. The shipped unit's ExecStart points at ~/.local/bin,
# which is where install-user-service.sh puts the binary for a from-source
# install; a packaged install puts it in /usr/bin instead, so rewrite it here.
# One template, two destinations, substitution made explicit.
cp "${SCRIPT_DIR}/rust-connect.service" "${DEB_DIR}/usr/lib/systemd/user/rust-connect.service"
sed -i 's|^ExecStart=.*|ExecStart=/usr/bin/rust-connect|' \
    "${DEB_DIR}/usr/lib/systemd/user/rust-connect.service"
chmod 644 "${DEB_DIR}/usr/lib/systemd/user/rust-connect.service"

grep -q '^ExecStart=/usr/bin/rust-connect$' \
    "${DEB_DIR}/usr/lib/systemd/user/rust-connect.service" \
    || { echo "ERROR: ExecStart rewrite failed"; exit 1; }

sed -i "s/^Version: .*/Version: $VERSION/" "${DEB_DIR}/DEBIAN/control"
sed -i "s/^Architecture: .*/Architecture: $ARCH/" "${DEB_DIR}/DEBIAN/control"

# The oldest glibc this binary starts on is decided by the system it was built
# on, so read it from the binary. With a fixed number here the package
# installed on systems where the program could not start.
GLIBC=$("${SCRIPT_DIR}/glibc-floor.sh" "$BINARY") || { echo "ERROR: Could not read the glibc version from $BINARY"; exit 1; }
sed -i "s/libc6 (>= [0-9.]*)/libc6 (>= $GLIBC)/" "${DEB_DIR}/DEBIAN/control"
grep -q "^Depends: .*libc6 (>= $GLIBC)" "${DEB_DIR}/DEBIAN/control" \
    || { echo "ERROR: libc6 dependency rewrite failed"; exit 1; }
echo "==> Needs glibc ${GLIBC} or newer"

chmod 755 "${DEB_DIR}/DEBIAN/postinst"
chmod 755 "${DEB_DIR}/DEBIAN/prerm"
chmod 755 "${DEB_DIR}/DEBIAN/postrm"

DEB_PATH="${SCRIPT_DIR}/${DEB_NAME}.deb"
dpkg-deb --build --root-owner-group "$DEB_DIR" "$DEB_PATH"

echo "==> Built: ${DEB_PATH}"
echo "    Install: sudo dpkg -i ${DEB_PATH}"
echo "    Start:   systemctl --user start rust-connect"
