#!/usr/bin/env bash
# Runs dev/overlay-colour-probe.c on the built-in screen, on a text console of its own beside a running Poise:
# does the card change colours when a picture moves to an overlay plane (issue #300)?
#
#   as root, from a Poise login:  dev/overlay-colour-run.sh <overlay-colour-probe> [seconds to look]
#
# Build the program with
#   nix shell nixpkgs#gcc nixpkgs#pkg-config nixpkgs#libdrm.dev -c sh -c \
#     'cc -O2 -o overlay-colour-probe dev/overlay-colour-probe.c $(pkg-config --cflags --libs libdrm)'
#
# Without seconds the card's checksum decides, in about 1 min, and squares on the screen mean nothing. With them
# (8 is good) somebody looks: four grey parts, with one to four white bars in the corner. In which does a square
# in the middle come and go? The end says what they were. Then Poise is back. A timer brings it back after 2 min
# if this script was killed.
set -euo pipefail
export PATH="$PATH:/run/current-system/sw/bin"
VT=8 # above logind's own consoles, so no login prompt starts on it
RESCUE=overlay-colour-rescue
PROBE="${1:?usage: overlay-colour-run.sh <overlay-colour-probe> [seconds to look]}" LOOK="${2:-0}"
[[ -x "$PROBE" ]] || { echo "No program at $PROBE."; exit 1; }
[[ $(id -u) == 0 ]] || { echo "Run it as root."; exit 1; }
HOME_VT="$(fgconsole)"
[[ "$HOME_VT" != "$VT" ]] || { echo "Console $VT is in use. Nothing was changed."; exit 1; }
node=(/sys/class/drm/card*-eDP-1)
[[ "$(cat "${node[0]}/dpms" 2>/dev/null)" == On ]] || { echo "The built-in screen is off. Nothing was changed."; exit 1; }
card="${node[0]##*/}" card="${card%%-*}"
# The card's place in debugfs, by its PCI address.
dri="/sys/kernel/debug/dri/$(basename "$(readlink -f "${node[0]}/device/device")")"
[[ -e "$dri/state" ]] || { echo "No $dri. Nothing was changed."; exit 1; }

restore() {
    trap - EXIT
    chvt "$HOME_VT"
    systemctl stop "$RESCUE.timer" 2>/dev/null || true
}
systemctl stop "$RESCUE.timer" 2>/dev/null || true
systemd-run --quiet --collect --unit="$RESCUE" --on-active=120 --timer-property=AccuracySec=1 \
    "$(command -v chvt)" "$HOME_VT"
trap restore EXIT
trap 'exit 130' INT TERM HUP

chvt "$VT"
sleep 1
timeout -k 2 90 "$PROBE" "/dev/dri/$card" "$dri" eDP-1 "$LOOK" || echo "the probe ended with $?"
