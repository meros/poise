#!/usr/bin/env bash
# Shows HDR on the built-in panel with plain sway instead of Poise, on a text console of its own, and then
# with Poise, and reads the panel's registers in each. It tells a fault of Poise from one of the kernel or
# the panel: docs/history/hardware-probe.md, "HDR on the built-in panel".
#
#   as root, from a Poise login:  dev/hdr-control-run.sh <sway> <swaybg>     (store paths, about 30 s)
#
# Sway: about 5 s SDR (blue), 10 s HDR (green), then it exits. Poise: 5 s HDR. All is put back at the end, also when
# the script is stopped.
set -euo pipefail
export PATH="$PATH:/run/current-system/sw/bin"
SWAY="$1/bin"; SWAYBG="$2/bin"
[[ -x "$SWAY/sway" && -x "$SWAYBG/swaybg" ]] || { echo "No sway or swaybg there."; exit 1; }
TARGET_UID="${PKEXEC_UID:-${SUDO_UID:?run it through sudo or pkexec}}"
LOGIN="$(id -un "$TARGET_UID")"
PATH="$PATH:/etc/profiles/per-user/$LOGIN/bin:$(getent passwd "$LOGIN" | cut -d: -f6)/.nix-profile/bin"
RUN="/run/user/$TARGET_UID"
VT=8 # above logind's own consoles, so no login prompt starts on it
UNIT=hdr-control-run
HOME_VT="$(fgconsole)"
AUX=
for d in /sys/class/drm/card*-eDP-1/drm_dp_aux*; do [[ -e "$d" ]] && AUX="/dev/${d##*/}"; done
[[ -n "$AUX" ]] || { echo "No AUX device for eDP-1. Nothing was changed."; exit 1; }
HOST="$(pgrep -u "$LOGIN" -ox poise-host)" || { echo "Poise is not running under poise-host. Nothing was changed."; exit 1; }
SOCK="$RUN/sway-ipc.$TARGET_UID.$HOST.sock"

poise() { timeout 5 runuser -u "$LOGIN" -- env XDG_RUNTIME_DIR="$RUN" poisectl -s "$SOCK" "$@"; }
rd() { timeout 5 dd if="$AUX" bs=16 iflag=skip_bytes,count_bytes skip=$(($1)) count="$2" status=none | od -An -v -tx1 | xargs || true; }
regs() {
    echo "== $1"
    echo "link $(rd 0x100 2) status $(rd 0x202 6) | features $(rd 0x2210 1) | intel caps+ctrl $(rd 0x340 8) nits $(rd 0x354 4)"
    echo "vesa rev+caps $(rd 0x700 5) ctrl $(rd 0x720 4) target $(rd 0x734 3) | psr $(rd 0x170 1) replay $(rd 0x1b0 1) sink $(rd 0x2006 4)"
    for f in /sys/kernel/debug/dri/*/eDP-1/i915_psr_status; do [[ -r "$f" ]] && head -3 "$f"; done
    grep -hE 'eDP-1|bpp|colorspace' /sys/kernel/debug/dri/*/i915_display_info 2>/dev/null | head -8 || true
}

CTL="$RUN/$UNIT.sock"
sway() { timeout 5 runuser -u "$LOGIN" -- "$SWAY/swaymsg" -s "$CTL" "$@"; }
log() { journalctl -u "$UNIT" --since "$START" --no-pager -o cat; }

CONF="$(mktemp)"
START="$(date '+%F %T')"
finish() {
    trap - EXIT
    set +e
    poise output eDP-1 hdr off >/dev/null
    systemctl stop "$UNIT" 2>/dev/null
    chvt "$HOME_VT"
    rm -f "$CONF" "$CTL"
}
trap finish EXIT
trap 'exit 130' INT TERM HUP

cat >"$CONF" <<CONF
xwayland disable
output * bg #2050c0 solid_color
CONF
chmod 644 "$CONF"

regs "Poise, SDR"
systemd-run --quiet --collect --unit="$UNIT" --uid="$LOGIN" \
    -p PAMName=login -p TTYPath="/dev/tty$VT" -p StandardInput=tty -p StandardOutput=journal -p StandardError=journal \
    -p TTYReset=yes -p TTYVHangup=yes -p RuntimeMaxSec=60 \
    --setenv=XDG_RUNTIME_DIR="$RUN" --setenv=XDG_SEAT=seat0 --setenv=XDG_VTNR="$VT" --setenv=XDG_SESSION_TYPE=wayland --setenv=XDG_SESSION_CLASS=user \
    --setenv=SWAYSOCK="$CTL" --setenv=WLR_RENDERER=vulkan --setenv=PATH="$SWAY:$SWAYBG:/run/current-system/sw/bin" \
    "$SWAY/sway" -d -c "$CONF"
chvt "$VT"
for _ in {1..40}; do [[ -S "$CTL" ]] && sway -t get_outputs >/dev/null 2>&1 && break; sleep 0.25; done
[[ -S "$CTL" ]] || { echo "sway did not start:"; log | tail -20; exit 1; }
sleep 4
regs "sway, SDR"
sway "output eDP-1 hdr on"
sway "output * bg #20a040 solid_color"
sleep 5
regs "sway, HDR"
sleep 5
sway exit >/dev/null 2>&1 || true
sleep 1
LOG="$(log)"
if grep -q 'Enabling HDR on output eDP-1' <<<"$LOG"; then echo "sway turned HDR on"
else echo "SWAY DID NOT TURN HDR ON: its picture says nothing about HDR"; fi
grep -iE 'hdr|10-bit|2101010|XR30|failed|error' <<<"$LOG" | grep -v extension | tail -20 || true
chvt "$HOME_VT"
sleep 4
poise output eDP-1 hdr on >/dev/null
sleep 3
regs "Poise, HDR"
sleep 2
