#!/usr/bin/env bash
# Shows HDR on the built-in panel with plain sway instead of Poise, on a text console of its own, and then
# with Poise, and reads the panel's registers and the kernel's display state in each. It tells a fault of
# Poise from one of the kernel or the panel: docs/HARDWARE.md, "HDR".
#
#   as root, from a Poise login:  dev/hdr-control-run.sh <sway> <swaybg>     (store paths, about 30 s)
#   the panel's HDR registers:    dev/hdr-control-run.sh <sway> <swaybg> <folder with 1.png to 5.png>
#
# The second form stays in sway and shows five pictures in HDR, and before each it writes a little more of what
# the kernel's own Intel backlight code (intel_dp_aux_hdr_enable_backlight) would have written: the number of
# the first picture seen names the missing write. The kernel does not run that code on an eDP 1.5 panel.
#
# Only the built-in screen counts: about 5 s SDR (blue), 10 s HDR (green), then Poise again, 5 s in HDR. Other
# screens are grey meanwhile. All is put back at the end, when the script is stopped, and after 90 s by a timer
# of its own if the script was killed. The readings go to ~/.local/state/poise/hdr-control/<time>/.
set -euo pipefail
export PATH="$PATH:/run/current-system/sw/bin"
VT=8 # above logind's own consoles, so no login prompt starts on it
UNIT=hdr-control-run
RESCUE=hdr-control-rescue
DEBUG=/sys/module/drm/parameters/debug

environment() {
    LOGIN="$(id -un "$TARGET_UID")"
    LOGIN_HOME="$(getent passwd "$LOGIN" | cut -d: -f6)"
    PATH="$PATH:/etc/profiles/per-user/$LOGIN/bin:$LOGIN_HOME/.nix-profile/bin"
    RUN="/run/user/$TARGET_UID"
    HOST="$(pgrep -u "$LOGIN" -ox poise-host)" || { echo "Poise is not running under poise-host. Nothing was changed."; exit 1; }
    SOCK="$RUN/sway-ipc.$TARGET_UID.$HOST.sock"
    CTL="$RUN/$UNIT.sock"
}
as() { timeout 5 runuser -u "$LOGIN" -- env XDG_RUNTIME_DIR="$RUN" "$@"; }
poise() { as poisectl -s "$SOCK" "$@"; }
screens() { poise debug dump | jq -c '[.backend.gpus[].outputs[] | {name, lit, hdr: .hdr.on, refused: .hdr.refused}]'; }

# Poise takes the card once when its console comes back, so sway must be gone before that.
restore() {
    systemctl stop "$UNIT" 2>/dev/null
    chvt "$HOME_VT"
    sleep 1.5
    for _ in 1 2 3; do poise output eDP-1 hdr off >/dev/null && break; sleep 1; done
    if ! screens | jq -e 'length > 0 and all(.[]; .lit)' >/dev/null; then
        chvt "$VT"; sleep 1; chvt "$HOME_VT"; sleep 2
    fi
    [[ -n "$OLD_DEBUG" ]] && echo "$OLD_DEBUG" >"$DEBUG"
    rm -f "$CTL"
}

if [[ "${1:-}" == --restore ]]; then
    TARGET_UID="$2" HOME_VT="$3" OLD_DEBUG="$4"
    set +e
    environment
    restore
    exit 0
fi

SWAY="$1/bin"; SWAYBG="$2/bin"; STEPS="${3:-}"
[[ -x "$SWAY/sway" && -x "$SWAYBG/swaybg" ]] || { echo "No sway or swaybg there."; exit 1; }
[[ -z "$STEPS" || -r "$STEPS/5.png" ]] || { echo "No pictures in $STEPS."; exit 1; }
TARGET_UID="${PKEXEC_UID:-${SUDO_UID:?run it through sudo or pkexec}}"
environment
HOME_VT="$(fgconsole)"
[[ "$HOME_VT" != "$VT" ]] || { echo "Console $VT is in use. Nothing was changed."; exit 1; }
[[ "$(cat /sys/class/drm/card*-eDP-1/dpms)" == On ]] || { echo "The built-in screen is off: open the lid, wake it. Nothing was changed."; exit 1; }
AUX=
for d in /sys/class/drm/card*-eDP-1/drm_dp_aux*; do [[ -e "$d" ]] && AUX="/dev/${d##*/}"; done
[[ -n "$AUX" ]] || { echo "No AUX device for eDP-1. Nothing was changed."; exit 1; }
# The card's place in debugfs, by its PCI address.
DRI="/sys/kernel/debug/dri/$(basename "$(readlink -f /sys/class/drm/card*-eDP-1/device/device)")"
OLD_DEBUG="$(cat "$DEBUG" 2>/dev/null || true)"

OUT="$LOGIN_HOME/.local/state/poise/hdr-control/$(date +%Y%m%d-%H%M%S)"
as mkdir -p "$OUT"
START="$(date '+%F %T')"
exec > >(tee "$OUT/output.txt") 2>&1

rd() { timeout 5 dd if="$AUX" bs=16 iflag=skip_bytes,count_bytes skip=$(($1)) count="$2" status=none | od -An -v -tx1 | xargs || true; }
# wr <register> <hex bytes>: what the panel then holds is read back, as it may refuse a write.
wr() {
    local -a bytes
    read -ra bytes <<<"$2"
    [[ ${#bytes[@]} -gt 0 ]] || return 0
    printf '%b' "$(printf '\\x%s' "${bytes[@]}")" | timeout 5 dd of="$AUX" bs=16 oflag=seek_bytes seek=$(($1)) conv=notrunc status=none || echo "write $1 failed"
    echo "wrote $1: $2, reads $(rd "$1" "${#bytes[@]}")"
}
regs() {
    echo "== $1"
    echo "link $(rd 0x100 2) status $(rd 0x202 6) | power $(rd 0x600 1) | features $(rd 0x2210 1) | intel caps+ctrl $(rd 0x340 16) nits $(rd 0x354 6)"
    echo "vesa rev+caps $(rd 0x700 5) ctrl $(rd 0x720 4) target $(rd 0x734 3) | psr $(rd 0x170 1) replay $(rd 0x1b0 2) sink $(rd 0x2006 4)"
    local dir="$OUT/${1//[ ,]/_}"
    mkdir -p "$dir"
    cp "$DRI/state" "$dir/state.txt" 2>/dev/null || true
    cp "$DRI/i915_display_info" "$dir/display_info.txt" 2>/dev/null || true
    for f in "$DRI"/eDP-1/*psr* "$DRI"/eDP-1/*bpc* "$DRI"/eDP-1/*dsc*; do
        [[ -f "$f" ]] && timeout 2 cat "$f" >"$dir/${f##*/}.txt" 2>/dev/null || true
    done
    { grep -A25 '^connector.*eDP-1' "$dir/state.txt" | grep -iE 'colorspace|bpc|crtc=' | xargs; } 2>/dev/null || true
    { head -2 "$dir/i915_psr_status.txt" | xargs; } 2>/dev/null || true
}
sway() { as "$SWAY/swaymsg" -s "$CTL" "$@"; }
log() { journalctl -u "$UNIT" --since "$START" --no-pager -o cat; }

CONF="$(mktemp)"
OLD_CTRL="" OLD_NITS="" OLD_MODE=""
finish() {
    trap - EXIT
    trap '' INT TERM HUP
    set +e
    [[ -n "$OLD_CTRL" ]] && wr 0x344 "$OLD_CTRL" && wr 0x354 "$OLD_NITS" && wr 0x721 "$OLD_MODE"
    restore
    log >"$OUT/sway.log"
    dmesg --since "$START" >"$OUT/kernel.log" 2>/dev/null || journalctl -k --since "$START" --no-pager >"$OUT/kernel.log"
    echo "== back"
    screens
    systemctl stop "$RESCUE.timer" 2>/dev/null
    rm -f "$CONF"
    chown -R "$LOGIN" "$OUT"
    echo "Saved in $OUT"
}
# From here on the timer puts all back, whatever happens to this script.
SELF="/run/$RESCUE.sh"
install -m 700 "$0" "$SELF"
systemctl stop "$RESCUE.timer" 2>/dev/null || true
systemd-run --quiet --collect --unit="$RESCUE" --on-active=90 --timer-property=AccuracySec=1 \
    "$(command -v bash)" "$SELF" --restore "$TARGET_UID" "$HOME_VT" "$OLD_DEBUG"
trap finish EXIT
trap 'exit 130' INT TERM HUP

cat >"$CONF" <<CONF
xwayland disable
output * bg #404040 solid_color
output eDP-1 bg #2050c0 solid_color
CONF
chmod 644 "$CONF"

[[ -n "$OLD_DEBUG" ]] && echo 0x104 >"$DEBUG" # the mode sets and the panel's link, into the kernel log
regs "Poise SDR"
systemd-run --quiet --collect --unit="$UNIT" --uid="$LOGIN" \
    -p PAMName=login -p TTYPath="/dev/tty$VT" -p StandardInput=tty -p StandardOutput=journal -p StandardError=journal \
    -p TTYReset=yes -p TTYVHangup=yes -p RuntimeMaxSec=60 -p TimeoutStopSec=5 \
    --setenv=XDG_RUNTIME_DIR="$RUN" --setenv=XDG_SEAT=seat0 --setenv=XDG_VTNR="$VT" --setenv=XDG_SESSION_TYPE=wayland --setenv=XDG_SESSION_CLASS=user \
    --setenv=SWAYSOCK="$CTL" --setenv=WLR_RENDERER=vulkan --setenv=PATH="$SWAY:$SWAYBG:/run/current-system/sw/bin" \
    "$SWAY/sway" -d -c "$CONF"
chvt "$VT"
for _ in {1..40}; do [[ -S "$CTL" ]] && sway -t get_outputs >/dev/null 2>&1 && break; sleep 0.25; done
[[ -S "$CTL" ]] || { echo "sway did not start:"; log | tail -20; exit 1; }
sleep 3
regs "sway SDR"
sway "output eDP-1 hdr on" >/dev/null || true
sway "output eDP-1 bg #20a040 solid_color" >/dev/null || true
sleep 5
regs "sway HDR"
OUTPUTS="$(sway -t get_outputs -r || true)"
jq -c '[.[] | {name, active, hdr, features}]' <<<"$OUTPUTS" || true
if jq -e 'any(.[]; .name == "eDP-1" and .hdr)' <<<"$OUTPUTS" >/dev/null; then echo "sway turned HDR on for eDP-1"
else echo "SWAY DID NOT TURN HDR ON: its picture says nothing about HDR"; fi
sleep 4
if [[ -n "$STEPS" ]]; then
    OLD_MODE="$(rd 0x721 1)" OLD_NITS="$(rd 0x354 4)" OLD_CTRL="$(rd 0x344 1)"
    [[ -n "$OLD_MODE" && -n "$OLD_NITS" && -n "$OLD_CTRL" ]] || { echo "The panel's registers cannot be read. Nothing was written."; exit 1; }
    for step in 1 2 3 4 5; do
        echo "-- picture $step"
        case $step in
            2) wr 0x354 "2c 01 00 00" ;;                            # brightness, 300 nits
            3) wr 0x344 "13" ;;                                     # and decode PQ and BT.2020
            4) wr 0x346 "f1 01 f1 01"; wr 0x344 "9b" ;;             # and all the kernel sets
            5) wr 0x721 "00" ;;                                     # and VESA brightness control off
        esac
        sway "output * bg $STEPS/$step.png fill" >/dev/null || true
        sleep 5
    done
    regs "sway HDR after the writes"
    exit 0
fi
systemctl stop "$UNIT" || true
chvt "$HOME_VT"
sleep 3
poise output eDP-1 hdr on >/dev/null
sleep 3
regs "Poise HDR"
screens
sleep 2
