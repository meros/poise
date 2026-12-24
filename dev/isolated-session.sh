#!/usr/bin/env bash
# Run a command with its own D-Bus session bus and its own XDG_RUNTIME_DIR, so a second desktop can
# run beside the one that is logged in. Everything the command starts inherits both.
#
#   dev/isolated-session.sh <command> [args...]
#
# One user has one session bus and one runtime directory, and desktop programs use both to find
# "the" running instance: a second Posture would exit and hand its work to the first, take over
# its pid file, or answer on its notification name. With a private bus and directory the two
# desktops do not see each other. Things that belong to the user and not to a desktop (PipeWire,
# PulseAudio, the systemd user manager, the SSH agent) are linked in from the real directory.
set -euo pipefail

if (( $# == 0 )); then
    echo "usage: ${0##*/} <command> [args...]" >&2
    exit 2
fi

REAL="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
PRIVATE="$(mktemp -d "$REAL/poise-session.XXXXXX")"
BUS_PID=""

# shellcheck disable=SC2329 # called by the trap
cleanup() {
    trap '' INT TERM HUP
    if [[ -n "$BUS_PID" ]]; then
        # The services on the private bus (portals, keyring, dconf) exit when it goes.
        kill "$BUS_PID" 2>/dev/null || true
        sleep 0.5
    fi
    # gvfs and the document portal mount the user's files under the runtime directory. Never
    # delete through a mount: unmount, then stay on this file system.
    local mnt
    while read -r _ mnt _; do
        [[ "$mnt" == "$PRIVATE"/* ]] || continue
        fusermount3 -uz "$mnt" 2>/dev/null || fusermount -uz "$mnt" 2>/dev/null || true
    done </proc/self/mounts
    rm -rf --one-file-system "$PRIVATE" 2>/dev/null || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

shopt -s nullglob dotglob
for entry in "$REAL"/*; do
    name="${entry##*/}"
    case "$name" in
        # The session bus and what lives on it.
        bus | dbus-1 | at-spi | gvfs | gvfsd | doc | .flatpak* | .dbus-proxy) continue ;;
        # A second keyring daemon quits the one whose control socket it finds here, and that one
        # serves the real session.
        keyring | keyring-tpm.*) continue ;;
        # Compositors, and programs that keep one instance per desktop.
        wayland-* | sway-ipc* | i3 | xwls-* | poise* | posture* | swaypplet* | elephant | pam-race.sock | Alacritty-*) continue ;;
    esac
    if [[ "$name" == pulse ]]; then
        # libpulse refuses a directory that is a link.
        mkdir -m 700 "$PRIVATE/pulse"
        ln -s "$entry"/* "$PRIVATE/pulse/"
        continue
    fi
    ln -s "$entry" "$PRIVATE/$name"
done
shopt -u nullglob dotglob

export XDG_RUNTIME_DIR="$PRIVATE"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$PRIVATE/bus"
unset DBUS_SESSION_BUS_PID DBUS_STARTER_ADDRESS DBUS_STARTER_BUS_TYPE
unset GNOME_KEYRING_CONTROL AT_SPI_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY SWAYSOCK I3SOCK

# No --systemd-activation: services start as children of this bus, not in the user manager, which
# belongs to the other desktop. No --syslog: their output goes where the command's goes.
dbus-daemon --session --nofork --nopidfile --address="$DBUS_SESSION_BUS_ADDRESS" &
BUS_PID=$!
for _ in $(seq 100); do
    [[ -S "$PRIVATE/bus" ]] && break
    kill -0 "$BUS_PID" 2>/dev/null || break
    sleep 0.05
done
if [[ ! -S "$PRIVATE/bus" ]]; then
    echo "isolated-session: the private session bus did not start" >&2
    exit 1
fi

set +e
"$@"
exit $?
