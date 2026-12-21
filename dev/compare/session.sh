#!/usr/bin/env bash
# Start one compositor with its dev/compare config, run the measurements in it, stop it.
# docs/COMPARE.md says how and when to use it.
#
#   dev/compare/session.sh SETUP            at the real screen, from a text console (tty)
#   dev/compare/session.sh SETUP --vkms     on the vkms card (agents; no screen, no input)
#
#   SETUP: poise | poise-fx | sway | niri | hyprland | hyprland-fx
#
# Options:
#   --quick        a short pass (seconds per scene, 2 runs): checks the tool, measures nothing
#   --out DIR      where the results go (default results/compare/<setup>-<date>)
#   --force        run although the battery or charger check fails (results are marked)
#   -- ARGS        more arguments for runner.sh
#
# Environment (real screen): COMPARE_OUTPUT=eDP-1 COMPARE_MODE=2880x1800@120 COMPARE_SCALE=2,
# POISE_BIN (default: poise on PATH, the owner's nix profile install).
#
# Safety: the owner's configs are never read or written; each compositor gets a config file
# made from dev/compare/configs/. With --vkms nothing touches card0, the input devices, the
# owner's sway or its D-Bus session: sway, niri and Hyprland run in a bubblewrap sandbox that
# shows them only the vkms card and no input devices; Poise gets --drm-device and --no-libinput.
set -euo pipefail
# shellcheck source=dev/compare/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

SETUP="${1:-}"
[[ -n "$SETUP" ]] && shift || true
compositor_of "$SETUP" >/dev/null 2>&1 \
    || die "usage: session.sh <$(IFS='|'; echo "${SETUPS[*]}")> [--vkms] [--quick] [--out DIR] [--force]"
COMP="$(compositor_of "$SETUP")"
VKMS=0
QUICK=0
FORCE=0
OUT=""
RUNNER_ARGS=()
while (($#)); do
    case "$1" in
        --vkms) VKMS=1 ;;
        --quick) QUICK=1 ;;
        --force) FORCE=1 ;;
        --out) OUT="$2"; shift ;;
        --) shift; RUNNER_ARGS=("$@"); break ;;
        *) die "unknown argument $1" ;;
    esac
    shift
done
STAMP="$(date +%Y%m%d-%H%M%S)"
OUT="${OUT:-$ROOT/results/compare/$SETUP-$STAMP}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
LOG="$OUT/compositor.log"
BIN_COMPARE="$(compare_bin)"

# --- Where: the output, the card, the checks ---
WARNINGS=()
if ((VKMS)); then
    SEAT="${VKMS_SEAT:-seat-vkms}"
    CARD=""
    for c in /sys/class/drm/card*; do
        [[ "$(basename "$c")" =~ ^card[0-9]+$ ]] || continue
        realpath "$c/device" | grep -qE '/faux/|vkms' || continue
        node="/dev/dri/$(basename "$c")"
        [[ "$(udevadm info --query=property --property=ID_SEAT --value "$node" 2>/dev/null)" == "$SEAT" ]] \
            && CARD="$node" && break
    done
    [[ -n "$CARD" ]] || die "no vkms card on seat $SEAT (dev/vkms-setup.sh)"
    CARDNAME="$(basename "$CARD")"
    CONN=""
    for st in /sys/class/drm/"$CARDNAME"-*/status; do
        [[ "$st" == *Writeback* ]] && continue
        [[ "$(cat "$st")" == connected ]] && { CONN="$(dirname "$st")"; break; }
    done
    [[ -n "$CONN" ]] || die "no connected connector on $CARD"
    OUTPUT="${COMPARE_OUTPUT:-$(basename "$CONN" | sed "s/^$CARDNAME-//")}"
    MODE="${COMPARE_MODE:-$(head -n1 "$CONN/modes")@60}"
    SCALE="${COMPARE_SCALE:-1}"
    say "vkms: $CARD, output $OUTPUT $MODE scale $SCALE"
else
    [[ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]] || die "run this from a text console (Ctrl+Alt+F3), not inside a session"
    [[ "$(tty 2>/dev/null)" == /dev/tty* ]] || WARNINGS+=("not started from a tty: $(tty 2>/dev/null || echo none)")
    OUTPUT="${COMPARE_OUTPUT:-eDP-1}"
    MODE="${COMPARE_MODE:-2880x1800@120}"
    SCALE="${COMPARE_SCALE:-2}"
    BAT=/sys/class/power_supply/BAT0
    cap="$(cat "$BAT/capacity" 2>/dev/null || echo 0)"
    status="$(cat "$BAT/status" 2>/dev/null || echo unknown)"
    ac="$(cat /sys/class/power_supply/AC/online 2>/dev/null || echo unknown)"
    ((cap >= 40 && cap <= 80)) || WARNINGS+=("battery at $cap %, not between 40 and 80 %")
    [[ "$status" == Discharging ]] || WARNINGS+=("battery status is $status, not Discharging: unplug the charger")
    [[ "$ac" == 0 ]] || WARNINGS+=("AC adapter online=$ac")
    if ((${#WARNINGS[@]})) && ! ((FORCE)); then
        printf 'compare: %s\n' "${WARNINGS[@]}" >&2
        die "fix the above or pass --force (the results then carry the warnings)"
    fi
fi
W="${MODE%%x*}"
rest="${MODE#*x}"
H="${rest%%@*}"
HZ="${rest#*@}"

# --- The compositor ---
CONFIG="$OUT/config.$(basename "$(config_template "$SETUP")" | sed 's/.*\.//')"
render_config "$(config_template "$SETUP")" "$CONFIG" "$OUTPUT" "$W" "$H" "$HZ" "$SCALE"

if ((VKMS)); then
    RUNTIME="$(mktemp -d -t compare-run.XXXXXX)"
    chmod 700 "$RUNTIME"
    export XDG_RUNTIME_DIR="$RUNTIME"
    export LIBSEAT_BACKEND=noop
    unset DBUS_SESSION_BUS_ADDRESS
fi
[[ -n "${XDG_RUNTIME_DIR:-}" ]] || die "XDG_RUNTIME_DIR is not set (log in on the tty first)"
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK I3SOCK NIRI_SOCKET HYPRLAND_INSTANCE_SIGNATURE WAYLAND_SOCKET
export XDG_SESSION_TYPE=wayland

IPC_SOCK="$XDG_RUNTIME_DIR/compare-ipc.$$.sock"
case "$COMP" in
    poise)
        PBIN="${POISE_BIN:-$(command -v poise || true)}"
        [[ -x "$PBIN" ]] || die "no poise binary (set POISE_BIN or install it)"
        VERSION="$("$PBIN" --version 2>/dev/null | tail -n1 || true)"
        CMD=("$PBIN" --drm --no-startup --config "$CONFIG" --ipc-socket "$IPC_SOCK")
        ((VKMS)) && CMD+=(--seat "$SEAT" --drm-device "$CARD" --no-libinput)
        export POISE_SYSTEMD_SESSION=0
        COMM_RE='^\.?poise'
        ;;
    sway)
        PKG="$(store_path sway)"
        [[ -n "$PKG" ]] || die "cannot get sway from $NIXPKGS"
        VERSION="$("$PKG/bin/sway" --version)"
        CMD=("$PKG/bin/sway" -c "$CONFIG")
        COMM_RE='^sway$'
        ;;
    niri)
        PKG="$(store_path niri)"
        [[ -n "$PKG" ]] || die "cannot get niri from $NIXPKGS"
        VERSION="$("$PKG/bin/niri" --version)"
        CMD=("$PKG/bin/niri" -c "$CONFIG")
        COMM_RE='^niri$'
        ;;
    hyprland)
        PKG="$(store_path hyprland)"
        [[ -n "$PKG" ]] || die "cannot get Hyprland from $NIXPKGS"
        VERSION="$("$PKG/bin/Hyprland" --version 2>/dev/null | head -n1)"
        CMD=("$PKG/bin/start-hyprland" --path "$PKG/bin/Hyprland" -- -c "$CONFIG")
        COMM_RE='^\.?Hyprland'
        ;;
esac

if [[ "$COMP" != poise ]]; then
    # The system's Mesa, as the Poise package's wrapper does: a GBM from the pinned nixpkgs with
    # the system's EGL driver crashes niri and Hyprland when the two Mesa versions differ.
    # shellcheck source=nix/system-gl.sh
    source "$ROOT/nix/system-gl.sh"
fi

if ((VKMS)) && [[ "$COMP" != poise ]]; then
    # A sandbox that holds only the vkms card: no card0, no render node, no input devices, and
    # a udev database in which the card belongs to the default seat (libseat noop says seat0).
    BWRAP="$(store_path bubblewrap)/bin/bwrap"
    [[ -x "$BWRAP" ]] || die "cannot get bubblewrap from $NIXPKGS"
    UDEV="$RUNTIME/udev-data"
    mkdir -p "$UDEV"
    devnum="$(cat "/sys/class/drm/$CARDNAME/dev")"
    grep -v '^E:ID_SEAT=' "/run/udev/data/c$devnum" >"$UDEV/c$devnum"
    SB=("$BWRAP" --dev-bind / / --tmpfs /dev/input --tmpfs /dev/dri --dev-bind "$CARD" "$CARD"
        --tmpfs /sys/class/input --tmpfs /sys/class/drm --bind "$UDEV" /run/udev/data --die-with-parent)
    # niri starts here but draws nothing: it needs a card that can render, and with a render
    # node it opens that GPU's display card too, which must stay out of reach.
    links=(/sys/class/drm/"$CARDNAME" /sys/class/drm/"$CARDNAME"-*)
    for l in "${links[@]}"; do
        SB+=(--symlink "$(readlink "$l")" "$l")
    done
    export WLR_DRM_DEVICES="$CARD" WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
    export AQ_DRM_DEVICES="$CARD"
    CMD=("${SB[@]}" -- "${CMD[@]}")
fi

# Wayland sockets before the start, to find the new one.
mapfile -t BEFORE < <(wayland_sockets)

LAUNCHER=""
# shellcheck disable=SC2329 # called by the EXIT trap
cleanup() {
    if [[ -n "$LAUNCHER" ]] && kill -0 "$LAUNCHER" 2>/dev/null; then
        kill -TERM "$LAUNCHER" 2>/dev/null || true
        [[ -n "${CPID:-}" ]] && kill -TERM "$CPID" 2>/dev/null || true
        for _ in $(seq 1 20); do kill -0 "$LAUNCHER" 2>/dev/null || break; sleep 0.5; done
        kill -KILL "$LAUNCHER" 2>/dev/null || true
        [[ -n "${CPID:-}" ]] && kill -KILL "$CPID" 2>/dev/null || true
    fi
    ((VKMS)) && rm -rf "$RUNTIME"
    return 0
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

say "starting $SETUP ($VERSION), log $LOG"
if ((VKMS)); then
    setsid timeout --kill-after=10 "${COMPARE_TIMEOUT:-7200}" "${CMD[@]}" >"$LOG" 2>&1 </dev/null &
else
    "${CMD[@]}" >"$LOG" 2>&1 &
fi
LAUNCHER=$!

SOCKET=""
CPID=""
for _ in $(seq 1 120); do
    kill -0 "$LAUNCHER" 2>/dev/null || { tail -n 30 "$LOG" >&2; die "$SETUP exited during startup"; }
    CPID="$(compositor_pid "$LAUNCHER" "$COMM_RE" || true)"
    for s in $(wayland_sockets); do
        [[ " ${BEFORE[*]} " == *" $s "* ]] || SOCKET="$s"
    done
    [[ -n "$SOCKET" && -n "$CPID" ]] && break
    sleep 0.5
done
[[ -n "$SOCKET" ]] || { tail -n 30 "$LOG" >&2; die "$SETUP made no Wayland socket in 60 s"; }
[[ -n "$CPID" ]] || die "cannot find the $COMP process under pid $LAUNCHER"
export WAYLAND_DISPLAY="$SOCKET"

# The compositor's own IPC, for output facts and screen off/on.
case "$COMP" in
    poise) export SWAYSOCK="$IPC_SOCK" ;;
    sway)
        for _ in $(seq 1 20); do
            SWAYSOCK="$(first_match "$XDG_RUNTIME_DIR"/sway-ipc.*."$CPID".sock)"
            [[ -n "$SWAYSOCK" ]] && break
            sleep 0.25
        done
        export SWAYSOCK
        ;;
    niri)
        NIRI_SOCKET="$(first_match "$XDG_RUNTIME_DIR"/niri."$SOCKET"."$CPID".sock)"
        export NIRI_SOCKET
        ;;
    hyprland)
        # The newest instance folder is the one just started.
        HYPRLAND_INSTANCE_SIGNATURE="$(find "$XDG_RUNTIME_DIR/hypr" -mindepth 1 -maxdepth 1 -type d \
            -printf '%T@ %f\n' 2>/dev/null | sort -rn | head -n1 | cut -d' ' -f2)"
        export HYPRLAND_INSTANCE_SIGNATURE
        ;;
esac
say "$SETUP is up: pid $CPID, WAYLAND_DISPLAY=$SOCKET"

ARGS=(--setup "$SETUP" --compositor "$COMP" --pid "$CPID" --out "$OUT" --config "$CONFIG"
      --version "$VERSION" --output "$OUTPUT" --mode "$MODE" --scale "$SCALE")
((VKMS)) && ARGS+=(--vkms)
((QUICK)) && ARGS+=(--quick)
for w in "${WARNINGS[@]}"; do ARGS+=(--warning "$w"); done
status=0
COMPARE_BIN="$BIN_COMPARE" "$COMPARE_DIR/runner.sh" "${ARGS[@]}" "${RUNNER_ARGS[@]}" || status=$?
kill -0 "$CPID" 2>/dev/null || { say "the compositor died during the run"; status=1; }
say "results in $OUT (exit $status)"
exit "$status"
