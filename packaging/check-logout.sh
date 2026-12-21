#!/bin/bash
# Logs in to a desktop, out of it and in again, with the service running all
# the while, and asks each time whether it is part of that desktop.
#
#   packaging/check-logout.sh <directory> [image]
#
# <directory> has the bare binary, as a release does. Needs podman; nothing on
# this computer is changed. The image is a Fedora, whose sway tells systemd
# when it comes and goes.
#
# The desktop is a real sway without a monitor, and systemd is a real one: how
# a desktop closes, and in which order, is what no stand-in in the tests of
# the program gets right.
set -euo pipefail

FILES=$(realpath "$1")
IMAGE=${2:-docker.io/library/fedora:latest}
PACKAGING=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

name=rust-connect-logout-$$
setup=$(mktemp -d)
trap 'podman rm -f -t 0 "$name" >/dev/null 2>&1 || true; podman rmi -f "$name" >/dev/null 2>&1 || true; rm -r -- "$setup"' EXIT

cp "$PACKAGING/rust-connect.service" "$FILES/rust-connect" "$setup"
cat > "$setup/sway.conf" <<'EOF'
xwayland disable
exec /usr/libexec/sway-systemd/session.sh
EOF
cat > "$setup/prepare.sh" <<'EOF'
set -e
dnf install -y -q --setopt=install_weak_deps=False systemd systemd-pam \
    dbus-daemon dbus-libs util-linux sway sway-systemd wl-clipboard >/tmp/dnf.log 2>&1 \
    || { cat /tmp/dnf.log >&2; exit 1; }
useradd -m newcomer
mkdir -p /var/lib/systemd/linger && touch /var/lib/systemd/linger/newcomer
EOF
cat > "$setup/install.sh" <<'EOF'
set -e
cd /home/newcomer
install -Dm755 /tmp/setup/rust-connect .local/bin/rust-connect
install -Dm644 -t .config/systemd/user /tmp/setup/rust-connect.service
mkdir -p .config/systemd/user/default.target.wants
ln -s ../rust-connect.service .config/systemd/user/default.target.wants/
chown -R newcomer: .
EOF
cat > "$setup/Containerfile" <<EOF
FROM $IMAGE
COPY prepare.sh /tmp/prepare.sh
RUN bash /tmp/prepare.sh
COPY . /tmp/setup
RUN bash /tmp/setup/install.sh
CMD ["/sbin/init"]
EOF
echo "==> Preparing a system with sway"
podman build -q -t "$name" "$setup" >/dev/null
# Privileged for the sandbox the service puts itself in.
podman run -d --name "$name" --privileged --systemd=always "$name" >/dev/null

# Runs standard input as the user, outside of the desktop.
as_user() {
    # shellcheck disable=SC2016
    podman exec -i --user newcomer "$name" bash -c '
        export HOME=/home/newcomer XDG_RUNTIME_DIR=/run/user/$(id -u)
        export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
        export PATH="$HOME/.local/bin:$PATH"
        cd && exec bash -eo pipefail'
}

fail() {
    echo "FAILED: $1" >&2
    as_user <<<'systemctl --user --no-pager --lines 0 status rust-connect' >&2 || true
    podman exec "$name" journalctl --no-pager -o short-precise \
        | grep -v ' API re' | tail -n 80 >&2 || true
    exit 1
}

until_it_works() { # <what> <command>
    for _ in $(seq 60); do
        if as_user <<<"$2" >/dev/null 2>&1; then return; fi
        sleep 0.5
    done
    fail "$1"
}

starts() {
    podman exec "$name" journalctl --no-pager -o cat -t rust-connect | grep -c 'daemon starting' || true
}

log_in() {
    echo "==> Logging in"
    as_user <<<'WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
        setsid sway -c /tmp/setup/sway.conf >>sway.log 2>&1 &'
    until_it_works "sway did not start" 'systemctl --user is-active graphical-session.target'
}

log_out() {
    echo "==> Logging out"
    # It ends before it answers.
    # shellcheck disable=SC2016
    as_user <<<'swaymsg -s "$(ls $XDG_RUNTIME_DIR/sway-ipc.*)" exit || true' >/dev/null 2>&1
    until_it_works "sway did not end" '! pgrep -x sway && ! systemctl --user is-active graphical-session.target'
}

# It looks for a desktop every few seconds.
has_started() { # <times> <when>
    for _ in $(seq 60); do
        [ "$(starts)" -lt "$1" ] || break
        sleep 0.5
    done
    [ "$(starts)" = "$1" ] || fail "$2 the service has started $(starts) times, not $1"
}

# A new word on the clipboard of the desktop each time.
is_part_of_the_desktop() {
    until_it_works "after login $1 the service is not part of the desktop" "
        export \$(systemctl --user show-environment | grep ^WAYLAND_DISPLAY=)
        wl-copy 'login $1'
        sleep 0.3
        rust-connect clipboard | grep -F 'login $1'"
    echo "    what is copied reaches the service"
}

until_it_works "the service did not start" 'rust-connect status'
as_user <<<'rust-connect --version'
has_started 1 "before any login"
for login in 1 2 3; do
    log_in
    # Once at boot, and once for each login.
    has_started $((login + 1)) "after login $login"
    is_part_of_the_desktop "$login"
    log_out
    # Time to look for a desktop once more, and to find none.
    sleep 4
    until_it_works "after logout $login the service does not run" 'rust-connect status'
    has_started $((login + 1)) "after logout $login"
done
echo "==> The service is part of the desktop after each login"
