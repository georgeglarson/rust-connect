#!/bin/bash
# Follows the install steps of README.md on a clean system, word for word, and
# asks the program that came of it for an answer.
#
#   packaging/check-install.sh <image> <directory>
#
# <image> is debian:12, ubuntu:22.04, fedora:latest, archlinux:latest or one of
# their other versions. <directory> has what a release has: the .deb and the
# bare binary. Needs podman; nothing on this computer is changed.
#
# With "this-machine" as the image it installs the .deb right here, for a
# machine that is thrown away. A container does not have the limits Ubuntu puts
# on a user's programs (AppArmor), which kept the service from starting.
#
# The container has systemd and a user who is logged in, as any desktop has.
# What rust-connect itself needs is left out on purpose: the steps must bring
# it.
set -euo pipefail

IMAGE=$1
FILES=$(realpath "$2")
README="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/README.md"

# The block of commands in the README that has this text in it.
steps() {
    awk -v text="$1" '
        /^```bash$/ {inside = 1; block = ""; next}
        /^```$/ {if (inside && index(block, text)) {printf "%s", block; found = 1; exit}; inside = 0; next}
        inside {block = block $0 "\n"}
        END {exit !found}' "$README" || { echo "README.md has no steps with: $1" >&2; exit 1; }
}

# The command in the running text that starts like this.
command_in_text() {
    grep -o "\`$1 [^\`]*\`" "$README" | tr -d '`' | head -1 | grep . \
        || { echo "README.md does not say: $1" >&2; exit 1; }
}

# The answers to "Do you want to continue?" are in the settings, so that the
# commands can stay as they are.
case $IMAGE in
    this-machine)
        [ -n "${CI:-}" ] || { echo "this-machine is for CI: it installs the package here" >&2; exit 1; }
        prepare=
        library=
        install=$(steps 'apt install')
        ;;
    *debian:* | *ubuntu:*)
        prepare='apt-get update -qq
            DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd systemd-sysv dbus-user-session libpam-systemd sudo curl >/dev/null
            echo "APT::Get::Assume-Yes \"true\";" > /etc/apt/apt.conf.d/yes'
        library=
        install=$(steps 'apt install')
        ;;
    *fedora:*)
        prepare='dnf install -y -q systemd sudo curl util-linux >/dev/null
            echo assumeyes=True >> /etc/dnf/dnf.conf'
        library=$(command_in_text 'dnf install')
        install=$(steps 'install -Dm755')
        ;;
    *archlinux:*)
        prepare='pacman -Syu --noconfirm --quiet sudo >/dev/null'
        library="yes | $(command_in_text 'pacman -S')"
        install=$(steps 'install -Dm755')
        ;;
    *) echo "no install steps are known for $IMAGE" >&2; exit 1 ;;
esac
api=$(steps 'curl -H @-')

if [ "$IMAGE" = this-machine ]; then
    echo 'APT::Get::Assume-Yes "true";' | sudo tee /etc/apt/apt.conf.d/yes >/dev/null
    sudo apt-get update -qq
    sudo loginctl enable-linger "$USER"
    exec_as_root() { sudo "$@"; }
    exec_as_user() { "$@"; }
else
    echo "==> $IMAGE: preparing a system with a user"
    name=rust-connect-install-$$
    setup=
    trap 'podman rm -f -t 0 "$name" >/dev/null 2>&1; podman rmi -f "$name" >/dev/null 2>&1 || true; [ -z "$setup" ] || rm -r -- "$setup"' EXIT
    # As files, since the podman of Ubuntu 24.04 knows no here-documents.
    setup=$(mktemp -d)
    cat > "$setup/prepare.sh" <<EOF
set -e
$prepare
useradd -m -s /bin/bash newcomer
echo 'newcomer ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/newcomer
mkdir -p /var/lib/systemd/linger && touch /var/lib/systemd/linger/newcomer
EOF
    cat > "$setup/Containerfile" <<EOF
FROM $IMAGE
COPY prepare.sh /tmp/prepare.sh
RUN bash /tmp/prepare.sh
CMD ["/sbin/init"]
EOF
    podman build -q -t "$name" "$setup" >/dev/null
    # Privileged for the sandbox the service puts itself in.
    podman run -d --name "$name" --privileged --systemd=always "$name" >/dev/null
    exec_as_root() { podman exec -i "$name" "$@"; }
    exec_as_user() { podman exec -i --user newcomer "$name" "$@"; }
fi

# Runs standard input as the user, in a shell like the one of a terminal.
as_user() {
    # shellcheck disable=SC2016
    exec_as_user bash -c '
        export XDG_RUNTIME_DIR=/run/user/$(id -u) USER=$(id -un)
        export HOME=$(getent passwd "$USER" | cut -d: -f6)
        export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
        mkdir -p ~/Downloads && cd ~/Downloads && exec bash -leo pipefail'
}

until_it_works() { # <what> <command>
    for _ in $(seq 60); do
        if as_user <<<"$2" >/dev/null 2>&1; then return; fi
        sleep 0.5
    done
    echo "FAILED on $IMAGE: $1" >&2
    as_user <<<"$2" >&2 || true
    exec_as_root journalctl --no-pager -n 25 >&2 || true
    exit 1
}

until_it_works "the user's session did not start" 'systemctl --user show-environment'

# A downloaded file may not be run as it is.
for file in "$FILES"/rust-connect "$FILES"/rust-connect_*_amd64.deb; do
    # shellcheck disable=SC2016,SC2094 # it is another home, and another file
    exec_as_user bash -c 'cat > "$(getent passwd "$(id -un)" | cut -d: -f6)/Downloads/$0"' "$(basename "$file")" < "$file"
done

if [ -n "$library" ]; then
    echo "==> sudo $library"
    exec_as_root bash -ec "$library" >/dev/null
fi
echo "==> The steps:"
echo "$install"
if [ -n "$library" ]; then
    # They end with the daemon, which is left running. The README says what it
    # means when the shell does not look in ~/.local/bin; here it does.
    # shellcheck disable=SC2016
    path='export PATH="$HOME/.local/bin:$PATH"'
    as_user <<<"$path
$install" > >(sed 's/^/    /' | tail -n 15) 2>&1 &
else
    as_user <<<"$install" 2>&1 | sed 's/^/    /' | tail -n 15
    path=:
fi

echo "==> Does it answer?"
until_it_works "the daemon does not answer" "$path; rust-connect status"
as_user <<<"$path; rust-connect --version; rust-connect status; rust-connect devices"
as_user <<<"${api/curl /curl -sSf }" | grep -q '"status":"ok"' \
    || { echo "FAILED on $IMAGE: the API example of the README" >&2; exit 1; }
if [ -z "$library" ]; then
    as_user <<<'systemctl --user is-enabled rust-connect.service && systemctl --user is-active rust-connect.service'
fi
echo "==> $IMAGE: the install steps of the README work"
