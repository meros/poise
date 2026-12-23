#!/usr/bin/env bash
# Shows HDR on the built-in Intel panel for about 8 s and sets, one after the other, the panel's own HDR
# registers, which the kernel leaves alone on eDP 1.5 panels. docs/HARDWARE.md, "HDR on the built-in
# panel", has the result of the run of 2026-12-23 (black in every step) and what the registers mean.
#
#   as root, from a Poise login under poise-host, with a second screen on:  dev/hdr-panel-trial.sh
#
# The panel is dark for these seconds; a bar on the other screen names the step. Registers and HDR are
# put back at the end, also when it is stopped. Still dark: Ctrl+Alt+F3, Poise then turns HDR off.
# Only for a panel that starts with 0x344 = 10; anything else and it changes nothing.
set -euo pipefail
export PATH="$PATH:/run/current-system/sw/bin"
TARGET_UID="${PKEXEC_UID:-${SUDO_UID:?run it through sudo or pkexec}}"
LOGIN="$(id -un "$TARGET_UID")"
PATH="$PATH:/etc/profiles/per-user/$LOGIN/bin:$(getent passwd "$LOGIN" | cut -d: -f6)/.nix-profile/bin"
AUX="${TRIAL_AUX:-}"
if [[ -z "$AUX" ]]; then
    for d in /sys/class/drm/card*-eDP-1/drm_dp_aux*; do [[ -e "$d" ]] && AUX="/dev/${d##*/}"; done
fi
[[ -n "$AUX" ]] || { echo "No AUX device for eDP-1. Nothing was changed."; exit 1; }
RUN="/run/user/$TARGET_UID"
HOST="$(pgrep -u "$LOGIN" -ox poise-host)" || { echo "Poise is not running under poise-host. Nothing was changed."; exit 1; }
SOCK="$RUN/sway-ipc.$TARGET_UID.$HOST.sock"

as() { timeout 5 runuser -u "$LOGIN" -- env XDG_RUNTIME_DIR="$RUN" "$@"; }
dump() { as poisectl -s "$SOCK" debug dump | jq -c '[.backend.gpus[].outputs[] | {name, lit, hdr: .hdr.on, refused: .hdr.refused, format: .swapchain_fourcc}]'; }
rd() { timeout 5 dd if="$AUX" bs=16 iflag=skip_bytes,count_bytes skip=$(($1)) count="$2" status=none | od -An -v -tx1 | xargs; }
wr() { timeout 5 dd of="$AUX" bs=16 oflag=seek_bytes seek=$(($1)) conv=notrunc status=none; }
regs() { echo "$1 | caps+ctrl $(rd 0x340 8) | nits $(rd 0x354 4) | vesa $(rd 0x720 2) $(rd 0x734 3)"; }
bar() { as env WAYLAND_DISPLAY="$WD" timeout 3 swaynag -o "$OTHER" -y overlay -t warning -m "$1" >/dev/null 2>&1 & }

WD="$(as env DBUS_SESSION_BUS_ADDRESS="unix:path=$RUN/bus" systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')"
OTHER="$(as poisectl -s "$SOCK" debug dump | jq -r '[.backend.gpus[].outputs[] | select(.name != "eDP-1" and .lit) | .name][0] // empty')"
[[ -n "$OTHER" ]] || { echo "No second screen is on. Nothing was changed."; exit 1; }
CTRL="$(rd 0x344 1)"
[[ "$CTRL" == 10 ]] || { echo "The panel starts in another state ($CTRL). Nothing was changed."; exit 1; }

finish() {
    trap - EXIT
    set +e
    printf '\x10' | wr 0x344
    printf '\0\0\0\0' | wr 0x354
    printf '\0\0\0\0' | wr 0x346
    for _ in 1 2 3; do
        as poisectl -s "$SOCK" output eDP-1 hdr off >/dev/null && break
        sleep 1
    done
    sleep 2.5
    regs "after"
    dump
    [[ "$(rd 0x344 1)" == 10 ]] || { printf '\x10' | wr 0x344; echo "put back once more: $(rd 0x344 1)"; }
    dump | jq -e '.[] | select(.name == "eDP-1") | .hdr | not' >/dev/null ||
        echo "HDR IS STILL ON: press Ctrl+Alt+F3, Poise turns it off before the text console."
}
trap finish EXIT
trap 'exit 130' INT TERM HUP

regs "before"
dump
bar "HDR trial: step 1, HDR on"
as poisectl -s "$SOCK" output eDP-1 hdr on >/dev/null
sleep 2.5
regs "step 1 (HDR on)"
dump
bar "Step 2: the panel gets a brightness"
printf '\xc8\0\0\0' | wr 0x354 # 200 nits
regs "step 2 (200 nits)"
sleep 2.5
bar "Step 3: the panel gets its HDR mode"
printf '\xe1\x03\xf1\x01' | wr 0x346 # content: 993 nits peak, 497 average
printf '\x93' | wr 0x344             # PQ decode, BT.2020, level over AUX, SDP colorimetry
regs "step 3 (HDR mode)"
sleep 2.5
