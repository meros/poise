#!/usr/bin/env bash
# Run `poise --drm` on the virtual KMS card (vkms) and check the real DRM/KMS backend: no screen,
# no VT, no root, never the real GPU. Run it before a run on real hardware.
#
#   dev/run-vkms.sh            start, run the checks, save screenshots, stop (exit 0 = pass)
#   dev/run-vkms.sh --keep     start and keep running (Ctrl+C / SIGTERM stops it); prints the
#                              WAYLAND_DISPLAY / SWAYSOCK to point clients and poisectl at
#   dev/run-vkms.sh -- ARGS    extra poise arguments after --, such as --renderer vulkan. The renderer
#                              that draws at the end must then be the one asked for, or with
#                              POISE_VULKAN_FAIL=start|frame|lost, which breaks Vulkan, GLES.
#                              Without one: GLES, or with POISE_TEST_AUTO_SOFTWARE=1 Vulkan
#
# Needs the vkms card from dev/vkms-setup.sh (as root once, or the NixOS module nix/vkms.nix).
#
# Safety, all enforced here and in poise:
#   - only a card whose udev ID_SEAT is $VKMS_SEAT (seat-vkms, never seat0) is used, and poise
#     gets it as its only --drm-device on --seat $VKMS_SEAT: card0 is never opened;
#   - LIBSEAT_BACKEND=noop: no logind/seatd session, no VT, no DRM master taken from anyone;
#   - --no-libinput: your keyboard and mouse are never read (the user is in group input);
#   - --no-startup, POISE_SYSTEMD_SESSION=0, a private XDG_RUNTIME_DIR and a minimal config: the
#     running sway session, its systemd environment and its sockets are left alone.
#
# Environment:
#   POISE_BIN=<path>     use this binary (and poisectl next to it) instead of building
#   POISE_PROFILE=debug  cargo profile to build (default debug; release is slower to build)
#   POISE_TEST_GIVE_WAY=1  with two screens: each frame waits for one of the other screen, as on a
#                        real GPU that is slow (drm/turns.rs), and the checks see that some did
#   VKMS_SEAT=seat-vkms  udev seat of the vkms card
#   VKMS_OUT=<dir>       where logs, dumps and screenshots go (default: a new temp dir)
#   VKMS_TIMEOUT=900     hard limit in seconds for poise (also with --keep)
#   VKMS_RESTORE_DELAY_MS=10000  how long the GPU restore helper sleeps on each return to the
#                        session, so the checks see Poise answer while it waits (0: no delay)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SEAT="${VKMS_SEAT:-seat-vkms}"
PROFILE="${POISE_PROFILE:-debug}"
LIMIT="${VKMS_TIMEOUT:-900}"
KEEP=0
EXTRA=()
while (($#)); do
    case "$1" in
        --keep) KEEP=1 ;;
        --) shift; EXTRA=("$@"); break ;;
        *) echo "run-vkms: unknown argument $1" >&2; exit 2 ;;
    esac
    shift
done

say() { echo "run-vkms: $*"; }
die() { echo "run-vkms: FAIL: $*" >&2; exit 1; }

# 1. The card: a faux/vkms DRM node on our seat. Never anything on seat0.
CARD=""
for c in /sys/class/drm/card*; do
    [[ "$(basename "$c")" =~ ^card[0-9]+$ ]] || continue
    realpath "$c/device" | grep -qE '/faux/|vkms' || continue
    node="/dev/dri/$(basename "$c")"
    seat="$(udevadm info --query=property --property=ID_SEAT --value "$node" 2>/dev/null || true)"
    if [[ "$seat" == "$SEAT" ]]; then
        CARD="$node"
        break
    fi
    say "skipping $node: ID_SEAT='${seat}', not $SEAT"
done
if [[ -z "$CARD" ]]; then
    echo "run-vkms: no vkms card on udev seat $SEAT." >&2
    echo "run-vkms: create it once as root: $ROOT/dev/vkms-setup.sh (or import nixosModules.vkms)." >&2
    exit 3
fi
[[ -r "$CARD" && -w "$CARD" ]] || die "$CARD is not read/writable by $(id -un) (group $(stat -c %G "$CARD"))"

# One run at a time: the next lines plug screens in, which another run would see. Poise holds the
# lock too, so a run that was killed keeps the card for as long as its Poise lives. The path is
# fixed: not every shell has XDG_RUNTIME_DIR.
exec 8>/tmp/poise-vkms.lock
if ! flock -n 8; then
    say "waiting for another run on $CARD"
    flock -w 900 8 || die "another run still has $CARD"
fi
# Every screen plugged in, however the run before ended. (1 is connected, 2 is not.)
SCREENS="/sys/kernel/config/vkms/${VKMS_INSTANCE:-poise}/connectors"
plug_all() {
    local st
    for st in "$SCREENS"/*/status; do
        [[ -w "$st" && "$(cat "$st")" != 1 ]] && echo 1 >"$st"
    done
    return 0
}
plug_all
CONNECTED=0
if [[ -r "$SCREENS/connector0/status" ]]; then
    # What sysfs says of a screen is from the last time that someone asked the card.
    for st in "$SCREENS"/*/status; do
        [[ "$(cat "$st")" == 1 ]] && CONNECTED=$((CONNECTED + 1))
    done
else
    for st in /sys/class/drm/"$(basename "$CARD")"-*/status; do
        [[ "$st" == *Writeback* ]] && continue
        [[ "$(cat "$st")" == connected ]] && CONNECTED=$((CONNECTED + 1))
    done
fi
say "card $CARD ($CONNECTED connected connectors)"

# 2. Binaries.
if [[ -n "${POISE_BIN:-}" ]]; then
    BIN="$POISE_BIN"
    CTL="${POISECTL_BIN:-$(dirname "$BIN")/poisectl}"
else
    say "building poise + poisectl ($PROFILE)..."
    if [[ "$PROFILE" == release ]]; then
        (cd "$ROOT" && cargo build --release --bin poise --bin poisectl --bin lock-fader --bin busy-window --bin scanout-window --bin kms-check)
    else
        (cd "$ROOT" && cargo build --bin poise --bin poisectl --bin lock-fader --bin busy-window --bin scanout-window --bin kms-check)
    fi
    BIN="$ROOT/target/$PROFILE/poise"
    CTL="$ROOT/target/$PROFILE/poisectl"
fi
FADER="$(dirname "$BIN")/lock-fader"
BUSY_WINDOW="$(dirname "$BIN")/busy-window"
SCANOUT_WINDOW="$(dirname "$BIN")/scanout-window"
KMS_CHECK="$(dirname "$BIN")/kms-check"

# 3. A private world: runtime dir, config, state, output dir.
OUT="${VKMS_OUT:-$(mktemp -d -t poise-vkms.XXXXXX)}"
mkdir -p "$OUT"
RUNTIME="$(mktemp -d -t poise-vkms-run.XXXXXX)"
chmod 700 "$RUNTIME"
CONFIG="$OUT/config.toml"
[[ -e "$CONFIG" ]] || : >"$CONFIG"
IPC_SOCK="$RUNTIME/sway-ipc.sock"
AI_SOCK="$RUNTIME/poise-ai.sock"
LOG="$OUT/poise.log"

export XDG_RUNTIME_DIR="$RUNTIME"
export XDG_STATE_HOME="$OUT/state"
export XDG_CONFIG_HOME="$OUT/config-home"
export XDG_SESSION_TYPE=wayland
export LIBSEAT_BACKEND=noop
export POISE_SYSTEMD_SESSION=0
export POISE_LOG_JOURNAL=0
export POISE_TEST_LIGHT_FAILURES=1
RESTORE_DELAY_MS="${VKMS_RESTORE_DELAY_MS:-10000}"
((RESTORE_DELAY_MS > 0)) && export POISE_TEST_GPU_RESTORE_DELAY_MS="$RESTORE_DELAY_MS"
export POISE_LOG="${POISE_LOG:-info,poise_backend=debug,smithay=warn}"
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK I3SOCK POISE_AI_SOCK

# GL: the system Mesa like run-tty.sh. vkms has no render node: Mesa's GBM falls back to
# kms_swrast (llvmpipe) on the card node.
if [[ -d /run/opengl-driver/lib ]]; then
    # Apps Poise launches get the values from before this block.
    source "$ROOT/dev/mark-gl-env.sh"
    GLVND="${POISE_LIBGLVND:-$(cd "$ROOT" && timeout 60 nix eval --raw --inputs-from . nixpkgs#libglvnd.out 2>/dev/null || true)}"
    if [[ -n "$GLVND" && -e "$GLVND/lib/libEGL.so.1" ]]; then
        export LD_LIBRARY_PATH="$GLVND/lib:/run/opengl-driver/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    else
        export LD_LIBRARY_PATH="/run/opengl-driver/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    fi
    vendor=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json
    [[ -e "$vendor" ]] && export __EGL_VENDOR_LIBRARY_FILENAMES="$vendor"
    [[ -d /run/opengl-driver/lib/gbm ]] && export GBM_BACKENDS_PATH=/run/opengl-driver/lib/gbm
    [[ -d /run/opengl-driver/lib/dri ]] && export LIBGL_DRIVERS_PATH=/run/opengl-driver/lib/dri
fi

POISE_PID=""
cleanup() {
    if [[ -n "$POISE_PID" ]] && kill -0 "$POISE_PID" 2>/dev/null; then
        kill -TERM "$POISE_PID" 2>/dev/null || true
        for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 "$POISE_PID" 2>/dev/null || break; sleep 0.5; done
        kill -KILL "$POISE_PID" 2>/dev/null || true
    fi
    plug_all
    rm -rf "$RUNTIME"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# While nobody has the card: the fake card of poise-kms' tests must answer as this one does.
if ((!KEEP)) && [[ -x "$KMS_CHECK" ]]; then
    timeout 60 "$KMS_CHECK" "$CARD" || die "the fake card of poise-kms is not like the real one"
    say "ok   the fake card of poise-kms answers as this one"
fi

say "starting poise on $CARD (log: $LOG)"
# setsid: no controlling terminal, so poise never treats a VT as its own.
setsid timeout --kill-after=10 "$LIMIT" "$BIN" --drm --seat "$SEAT" --drm-device "$CARD" \
    --no-libinput --no-startup --config "$CONFIG" \
    --ipc-socket "$IPC_SOCK" --ai-socket "$AI_SOCK" "${EXTRA[@]}" \
    >"$LOG" 2>&1 </dev/null &
POISE_PID=$!

for _ in $(seq 1 120); do
    kill -0 "$POISE_PID" 2>/dev/null || { tail -n 40 "$LOG" >&2; die "poise exited during startup"; }
    [[ -S "$IPC_SOCK" ]] && timeout 3 "$CTL" -s "$IPC_SOCK" ping >/dev/null 2>&1 && break
    sleep 0.5
done
[[ -S "$IPC_SOCK" ]] || die "IPC socket never appeared"
WAYLAND_NAME="$(grep -o 'POISE_READY WAYLAND_DISPLAY=[^ ]*' "$LOG" | head -n1 | cut -d= -f2)"

dump() { timeout 5 "$CTL" -s "$IPC_SOCK" debug dump; }
ipc() { timeout 5 "$CTL" -s "$IPC_SOCK" "$@" >/dev/null; }

if ((KEEP)); then
    say "running. WAYLAND_DISPLAY=$WAYLAND_NAME XDG_RUNTIME_DIR=$RUNTIME"
    say "          SWAYSOCK=$IPC_SOCK POISE_AI_SOCK=$AI_SOCK"
    say "          $CTL -s $IPC_SOCK debug dump | seat - cursor move 10 10"
    wait "$POISE_PID" || true
    exit 0
fi

# 4. Checks. Wait for the first frames (llvmpipe is slow on the first shader compile).
FAILS=0
check() { # check <description> <jq expression on the dump that must be true>
    if jq -e "$2" "$OUT/dump.json" >/dev/null; then
        say "ok   $1"
    else
        say "FAIL $1"
        FAILS=$((FAILS + 1))
    fi
}
outputs='[.backend.gpus[].outputs[]]'
expect() { # expect <description> <wanted> <got>
    if [[ "$2" == "$3" ]]; then
        say "ok   $1"
    else
        say "FAIL $1: wanted '$2', got '$3'"
        FAILS=$((FAILS + 1))
    fi
}
# No flip timeouts, and no present errors but the one that POISE_TEST_LIGHT_FAILURES asks for. It
# comes with the first light after 10 s in the dark, and on a slow machine that is any `power on`.
check_errors() { # check_errors <description> [<jq expression that must be true too>]
    local asked
    asked="$(grep -c 'KMS frame present failed: POISE_TEST_LIGHT_FAILURES' "$LOG" || true)"
    check "$1" "(${2:-true}) and ($outputs | all(.stats.flip_timeouts == 0)
        and (map(.stats.present_errors) | add) <= $asked)"
}
# Until nothing moves. A fixed wait is not enough: an animation goes on by at most 50 ms a frame, so
# where a frame takes 300 ms it lasts six times as long.
rest() {
    local still=0 frames="" now
    for _ in $(seq 1 200); do
        now="$(dump | jq -r "$outputs | if any(.needs_redraw or .vblank_pending) then \"\" else map(.stats.frames_presented) | add end" || true)"
        if [[ -n "$now" && "$now" == "$frames" ]]; then still=$((still + 1)); else still=0; fi
        ((still >= 5)) && return
        frames="$now"
        sleep 0.1
    done
    say "     something still moves after 20 s"
}
for _ in $(seq 1 60); do
    dump >"$OUT/dump.json" || true
    jq -e "$outputs | length > 0 and all(.stats.frames_presented > 0)" "$OUT/dump.json" >/dev/null 2>&1 && break
    sleep 0.5
done
cp "$OUT/dump.json" "$OUT/dump-start.json"

check "exactly one GPU, the vkms card" "(.backend.gpus | length) == 1 and .backend.gpus[0].node == \"$CARD\""
# Outputs are keyed by CRTC, so two connectors on one CRTC show up here as a missing output.
check "one output per connected connector ($CONNECTED; bare-metal bug: eDP-1 + DP-3 shared a CRTC)" "$outputs | length == $CONNECTED"
check "every output on its own CRTC" \
    "$outputs | (map(.crtc) | unique | length) == length"
check "every output presented a frame" "$outputs | all(.stats.frames_presented > 0)"
check "every output's primary plane scans out a framebuffer" \
    ".backend.gpus[0].planes as \$planes | $outputs | all(.crtc as \$c
     | any(\$planes[]; .type == \"primary\" and .bound_crtc == \$c and .fb != null))"

check "the dump has what the kernel says of each screen: its link, its colours and its tables" \
    "($outputs | all(.kernel | .link_status == \"Good\" and .dpms == \"On\" and .hdr_metadata != \"unknown\"))
     and ([.backend.gpus[].crtcs[] | select(.active)] | length > 0 and all(has(\"degamma\") and has(\"ctm\") and .gamma.highest != 0))"

# Idle: no client, no animation. Then pointer motion alone must produce new frames (bare-metal
# bug: motion marked the output dirty but nothing rendered an idle output; the screen froze).
sleep 1.5
dump >"$OUT/dump-idle.json"
for i in $(seq 1 10); do
    ipc seat - cursor move 7 5
    sleep 0.05
done
sleep 0.5
dump >"$OUT/dump.json"
cp "$OUT/dump.json" "$OUT/dump-after-motion.json"
idle_frames="$(jq "[.backend.gpus[].outputs[].stats.frames_presented] | add" "$OUT/dump-idle.json")"
check "pointer motion on an idle desktop presents new frames (idle: $idle_frames)" \
    "[.backend.gpus[].outputs[].stats.frames_presented] | add > $idle_frames"
check "no flip timeouts" "$outputs | all(.stats.flip_timeouts == 0)"
check "no present errors" "$outputs | all(.stats.present_errors == 0)"
check "no DRM errors, session active" ".backend.state.drm_errors == 0 and .backend.state.session_active == true"

# Night light: the ramp goes to the card with a commit of its own, as the picture stays, and sets no mode.
if [[ -n "$WAYLAND_NAME" ]] && command -v gammastep >/dev/null; then
    crtcs='[.backend.gpus[].crtcs[] | select(.active)]'
    modesets="$(jq "[$outputs[].modesets] | add" "$OUT/dump.json")"
    env -u LD_LIBRARY_PATH WAYLAND_DISPLAY="$WAYLAND_NAME" gammastep -m wayland -P -O 3000 >>"$OUT/clients.log" 2>&1 &
    night=$!
    for _ in $(seq 1 40); do
        dump >"$OUT/dump-night.json"
        jq -e "$crtcs | all(.gamma != null)" "$OUT/dump-night.json" >/dev/null && break
        sleep 0.25
    done
    cp "$OUT/dump-night.json" "$OUT/dump.json"
    check "night light is in the card's table, with less blue than red" \
        "$crtcs | length > 0 and all(.gamma.entries == 256 and .gamma.last[2] < .gamma.last[0])"
    kill "$night" && wait "$night" || true
    for _ in $(seq 1 40); do
        dump >"$OUT/dump.json"
        jq -e "$crtcs | all(.gamma == null)" "$OUT/dump.json" >/dev/null && break
        sleep 0.25
    done
    check "the colours are as they were without it, and no mode was set" \
        "($crtcs | all(.gamma == null)) and ([$outputs[].modesets] | add) == $modesets"
else
    say "skip night light: gammastep not on PATH"
fi

# Client load: busy terminals plus pointer motion, so frames are rendered between a commit and the
# next tick (bare-metal bug: such a frame drew the window as an empty placeholder, it flickered).
TERM_BIN="$(command -v foot || command -v alacritty || true)"
if [[ -n "$WAYLAND_NAME" && -n "$TERM_BIN" ]]; then
    CLIENTS=()
    for _ in 1 2 3; do
        env -u LD_LIBRARY_PATH LIBGL_ALWAYS_SOFTWARE=1 WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 30 "$TERM_BIN" \
            -e sh -c 'while :; do seq 1 200; done' >>"$OUT/clients.log" 2>&1 &
        CLIENTS+=($!)
    done
    sleep 3
    dump >"$OUT/dump-load-start.json"
    for _ in $(seq 1 500); do
        ipc seat - cursor move 1 1
        sleep 0.01
    done
    dump >"$OUT/dump.json"
    cp "$OUT/dump.json" "$OUT/dump-load.json"
    load_frames="$(jq "[.backend.gpus[].outputs[].stats.frames_presented] | add" "$OUT/dump-load-start.json")"
    check "busy clients present new frames" \
        "[.backend.gpus[].outputs[].stats.frames_presented] | add > $load_frames + 100"
    check "no window drawn before its texture was uploaded" "$outputs | all(.stats.missing_textures == 0)"
    kill "${CLIENTS[@]}" 2>/dev/null || true
    wait "${CLIENTS[@]}" 2>/dev/null || true
    # A fullscreen window: each frame goes straight to the screen, or is counted with the reason.
    # Not one of the windows that close now.
    rest
    env -u LD_LIBRARY_PATH LIBGL_ALWAYS_SOFTWARE=1 WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 60 "$TERM_BIN" \
        -e sh -c 'while :; do seq 1 200; done' >>"$OUT/clients.log" 2>&1 &
    FULL=$!
    made=no
    for _ in $(seq 1 40); do
        # Refused until the window is there.
        ipc fullscreen enable 2>/dev/null && made=yes && break
        sleep 0.5
    done
    told="$outputs | map(.stats | .direct_scanout_frames + ([.scanout_refused[]] | add // 0)) | add > 0"
    for _ in $(seq 1 40); do
        dump >"$OUT/dump.json"
        jq -e "$told" "$OUT/dump.json" >/dev/null && break
        sleep 0.5
    done
    cp "$OUT/dump.json" "$OUT/dump-fullscreen.json"
    check "frames of a fullscreen window are direct, or counted by why not (fullscreen: $made)" "$told"
    say "     fullscreen: $(jq -c "[$outputs[] | {name, direct: .stats.direct_scanout_frames, refused: .stats.scanout_refused}]" "$OUT/dump.json")"
    kill "$FULL" 2>/dev/null || true
    wait "$FULL" 2>/dev/null || true
else
    say "skip client load: foot or alacritty not on PATH"
fi

# A window held by the pointer: each committed frame shows the cursor and the window from one pointer
# position, however many motions came since the last frame, and also when a refresh finds motion that
# no pass over the scene has seen yet.
if [[ -n "$WAYLAND_NAME" && -n "$TERM_BIN" ]]; then
    env -u LD_LIBRARY_PATH LIBGL_ALWAYS_SOFTWARE=1 WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 120 "$TERM_BIN" \
        >>"$OUT/clients.log" 2>&1 &
    HELD=$!
    for _ in $(seq 1 100); do
        dump | jq -e '.keyboard_focus.window != null' >/dev/null && break
        sleep 0.2
    done
    rest
    ipc 'floating_snap off'
    ipc 'floating enable, resize set 400 300, move absolute position 100 100'
    rest
    ipc 'poise_motion_abs 250 200'
    ipc 'poise_key 125 1'
    ipc 'poise_button 272 1'
    ipc 'poise_key 125 0'
    # Two seconds of motion, several reports to a refresh. A busy machine draws fewer frames in
    # that time, so there it goes on until there are enough to check, for 20 s at most.
    held_frames() { dump | jq -r "[$outputs[].held_check.frames] | add"; }
    drag_from=${EPOCHREALTIME/[.,]/}
    drag_us=0
    i=0
    while ((drag_us < 2000000)) || { ((drag_us < 20000000)) && (($(held_frames) <= 20)); }; do
        i=$((i + 1))
        d=$((i % 40 < 20 ? 3 : -3))
        ipc "seat - cursor move $d 1; seat - cursor move $d 0; seat - cursor move $d 0"
        ipc "seat - cursor move $d -1; seat - cursor move $d 0"
        drag_us=$((${EPOCHREALTIME/[.,]/} - drag_from))
    done
    drag_ms=$((drag_us / 1000))
    ipc 'poise_button 272 0'
    sleep 0.5
    dump >"$OUT/dump.json"
    cp "$OUT/dump.json" "$OUT/dump-drag.json"
    refreshes=$((drag_ms * 60 / 1000)) # vkms runs at 60 Hz
    # How many refreshes a frame makes is up to the load on this machine (software rendering), so
    # that is only reported: compare `missed` and `frames` with `refreshes` on a calm one.
    check "a dragged window is drawn in frames of its own ($((i * 5)) motions, $refreshes refreshes)" \
        "[$outputs[].held_check.frames] | add > 20"
    check "the cursor plane and the held window are from the same pointer position in all of them" \
        "[$outputs[].held_check.apart] | add == 0"
    say "     drag frames: $(jq -c "[$outputs[] | {name, held_check, drag}]" "$OUT/dump.json")"
    kill "$HELD" 2>/dev/null || true
    wait "$HELD" 2>/dev/null || true
else
    say "skip the drag check: foot or alacritty not on PATH"
fi

# A turned or mirrored screen: what the kernel is told, and that it takes it. The numbers are its
# DRM_MODE_ROTATE_* (against the clock, sway's are with it) and DRM_MODE_REFLECT_X, which comes first.
turned="$(jq -r "[$outputs[].name][0]" "$OUT/dump.json")"
rotation() {
    dump >"$OUT/dump.json"
    jq -c --arg n "$turned" '.backend.gpus[0] | (.outputs[] | select(.name == $n)) as $o
        | [(.planes[] | select(.plane == $o.primary_plane and .bound_crtc == $o.crtc) | .rotation)] | unique' "$OUT/dump.json"
}
for turn in 90=8 180=4 270=2 flipped=17 flipped-90=24 flipped-180=20 flipped-270=18 normal=1; do
    ipc output "$turned" transform "${turn%=*}" || true
    for _ in $(seq 1 20); do
        now="$(rotation)"
        [[ "$now" == "[${turn#*=}]" ]] && break
        sleep 0.25
    done
    expect "$turned with transform ${turn%=*}" "[${turn#*=}]" "$now"
done
rest
check_errors "no errors on a turned screen"

# Output power: `power off` must disable the CRTC in the kernel (bare-metal bug: the screen stayed
# lit with its last frame while IPC said it was off), keep the layout, and come back on request.
NAMES=($(jq -r "$outputs[].name" "$OUT/dump.json"))
dpms() { cat "/sys/class/drm/$(basename "$CARD")-$1/dpms"; }
active() { # active <output>: the CRTC's ACTIVE property, as the kernel reports it
    dump | jq -r --arg n "$1" '.backend.gpus[0] as $g | $g.outputs[] | select(.name == $n) | .crtc as $c
        | $g.crtcs[] | select(.crtc == $c) | .active'
}
planes_on() { # planes_on <output>: planes the kernel shows on its CRTC
    dump | jq -r --arg n "$1" '.backend.gpus[0] as $g | $g.outputs[] | select(.name == $n) | .crtc as $c
        | [$g.planes[] | select(.bound_crtc == $c) | .plane] | unique | length'
}
frames() { dump | jq -r --arg n "$1" '.backend.gpus[0].outputs[] | select(.name == $n) | .stats.frames_presented'; }
layout() { timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_outputs | jq -cS '[.[] | {name, rect, scale, current_mode, current_workspace}]'; }
ipc_power() { timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_outputs | jq -r --arg n "$1" '.[] | select(.name == $n) | "\(.power) \(.dpms)"'; }
is_off() { expect "$2" "Off false 0 false false" "$(dpms "$1") $(active "$1") $(planes_on "$1") $(ipc_power "$1")"; }
is_on() { expect "$2" "On true true true" "$(dpms "$1") $(active "$1") $(ipc_power "$1")"; }
cpu_ticks() { awk '{print $14 + $15}' "/proc/$(pgrep -P "$POISE_PID" -x poise || echo "$POISE_PID")/stat"; }

last="${NAMES[-1]}"
before="$(layout)"
ipc output "$last" power off
sleep 1
is_off "$last" "power off disables the CRTC and its planes"
((${#NAMES[@]} > 1)) && is_on "${NAMES[0]}" "the other output stays lit"
expect "power off keeps the layout" "$before" "$(layout)"

dark_frames="$(frames "$last")"
for i in $(seq 1 10); do ipc seat - cursor move 90 5; done
ipc reload
sleep 1
is_off "$last" "pointer motion and reload do not light it"
expect "nothing is presented while it is off" "$dark_frames" "$(frames "$last")"

ipc output "$last" power on
sleep 1
is_on "$last" "power on lights it again"
expect "power on restores mode, position and workspace" "$before" "$(layout)"
(($(frames "$last") > dark_frames)) && say "ok   power on draws a new frame" ||
    { say "FAIL power on drew no frame"; FAILS=$((FAILS + 1)); }

# Off while a busy client has a flip in flight, on again right away, several times.
if [[ -n "$WAYLAND_NAME" && -n "$TERM_BIN" ]]; then
    env -u LD_LIBRARY_PATH LIBGL_ALWAYS_SOFTWARE=1 WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 60 "$TERM_BIN" \
        -e sh -c 'while :; do seq 1 200; done' >>"$OUT/clients.log" 2>&1 &
    BUSY=$!
    sleep 2
fi
for _ in $(seq 1 8); do
    ipc 'output * power off'
    ipc 'output * power on'
done
ipc 'output * power off'
sleep 1.5
for n in "${NAMES[@]}"; do is_off "$n" "$n is off after fast toggles under load"; done
t0="$(cpu_ticks)"
sleep 3
ticks=$(($(cpu_ticks) - t0))
((ticks < 60)) && say "ok   idle while every output is off ($ticks CPU ticks in 3 s)" ||
    { say "FAIL busy while every output is off ($ticks CPU ticks in 3 s)"; FAILS=$((FAILS + 1)); }

# Capture of an output that is off completes and does not light it (see 5 for grim).
find_grim() {
    command -v grim && return
    local p
    p="$(cd "$ROOT" && timeout 120 nix build --no-link --print-out-paths --inputs-from . nixpkgs#grim 2>/dev/null || true)"
    [[ -n "$p" ]] && echo "$p/bin/grim"
}
GRIM="$(find_grim || true)"
if [[ -n "$WAYLAND_NAME" && -x "$GRIM" ]]; then
    WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 20 "$GRIM" -o "$last" "$OUT/screen-off.png" 2>>"$OUT/grim.log" &&
        say "ok   capture of an output that is off completes" ||
        { say "FAIL capture of an output that is off"; FAILS=$((FAILS + 1)); }
    is_off "$last" "capture does not light it"
fi

ipc 'output * power on'
sleep 1.5
for n in "${NAMES[@]}"; do is_on "$n" "$n is lit again"; done
expect "the layout is the same after all of it" "$before" "$(layout)"
[[ -n "${BUSY:-}" ]] && { kill "$BUSY" 2>/dev/null || true; wait "$BUSY" 2>/dev/null || true; }
dump >"$OUT/dump.json"
cp "$OUT/dump.json" "$OUT/dump-power.json"
check_errors "no flip timeouts or present errors after power changes"

# Dark for so long that the screens' buffers and the windows' textures are freed (10 s), and shorter.
# The first frame after the first long one fails, as if there were no memory: the screen must light
# a moment later. Every window is back at once, and as it was.
dark_cycle() { # dark_cycle <seconds dark> <command while dark, or :>; sets LIT_MS
    ipc 'output * power off'
    sleep "$1"
    $2
    local t
    t="$(date +%s%N)"
    ipc 'output * power on'
    for _ in $(seq 1 100); do
        dump >"$OUT/dump.json"
        jq -e "$outputs | length > 0 and all(.lit)" "$OUT/dump.json" >/dev/null && break
        sleep 0.02
    done
    LIT_MS=$((($(date +%s%N) - t) / 1000000))
}
SWAYLOCK="$(command -v swaylock || true)"
if [[ -z "$SWAYLOCK" ]]; then
    SWAYLOCK="$(cd "$ROOT" && timeout 120 nix build --no-link --print-out-paths --inputs-from . nixpkgs#swaylock 2>/dev/null || true)"
    [[ -n "$SWAYLOCK" ]] && SWAYLOCK="$SWAYLOCK/bin/swaylock"
fi
freed() { grep -c "freed the dark screens' buffers" "$LOG" || true; }
shot() { WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 20 "$GRIM" "$1" 2>>"$OUT/grim.log"; }
if [[ -n "$WAYLAND_NAME" && -n "$TERM_BIN" && -x "$GRIM" ]]; then
    STILL=()
    for i in 1 2 3; do
        env -u LD_LIBRARY_PATH LIBGL_ALWAYS_SOFTWARE=1 WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 180 "$TERM_BIN" \
            -e sh -c "printf '\\033[?25l'; seq $i 7 300; sleep 180" >>"$OUT/clients.log" 2>&1 &
        STILL+=($!)
    done
    sleep 3
    # The window under the pointer has the focus from here on: an unlock gives it that anyway.
    ipc seat - cursor move 1 1
    ipc seat - cursor move -1 -1
    # The windows may still slide to their places on a busy machine.
    rest
    shot "$OUT/before-dark.png"
    was="$(freed)"
    dark_cycle 12 :
    dump >"$OUT/dump.json"
    check "a screen that fails to light at first is lit after all" "$outputs | all(.lit)"
    expect "it failed as asked" 1 "$(grep -c 'KMS frame present failed: POISE_TEST_LIGHT_FAILURES' "$LOG" || true)"
    expect "the dark screens' buffers were freed" $((was + 1)) "$(freed)"
    sleep 1
    shot "$OUT/after-dark.png"
    check "the windows are as they were ($LIT_MS ms, one failure)" \
        "$(cmp -s "$OUT/before-dark.png" "$OUT/after-dark.png" && echo true || echo false)"
    for s in 3 12 3 12 15; do
        dark_cycle "$s" :
        say "     lit $LIT_MS ms after $s s dark"
        check "every window is drawn at once after $s s dark" "$outputs | all(.lit and .stats.missing_textures == 0)"
        sleep 0.5
        shot "$OUT/after-dark-$s.png"
        check "the windows are as they were after $s s dark" \
            "$(cmp -s "$OUT/before-dark.png" "$OUT/after-dark-$s.png" && echo true || echo false)"
    done
    # The same under a lock: lock, dark, light, unlock. The lock screen comes first, then the windows.
    if [[ -x "$SWAYLOCK" ]]; then
        env -u LD_LIBRARY_PATH WAYLAND_DISPLAY="$WAYLAND_NAME" "$SWAYLOCK" -C /dev/null -c 202020 \
            >>"$OUT/swaylock.log" 2>&1 &
        locker=$!
        for _ in $(seq 1 50); do
            dump >"$OUT/dump.json"
            jq -e '.session_locked == true' "$OUT/dump.json" >/dev/null && break
            sleep 0.1
        done
        dark_cycle 12 :
        check "lit and still locked after a dark lock ($LIT_MS ms)" \
            ".session_locked == true and ($outputs | all(.lit and .stats.missing_textures == 0))"
        kill -USR1 "$locker"
        wait "$locker" 2>/dev/null || true
        sleep 1
        dump >"$OUT/dump.json"
        check "every window is drawn at once after the unlock" \
            ".session_locked == false and ($outputs | all(.stats.missing_textures == 0))"
        shot "$OUT/after-dark-lock.png"
        check "the windows are as they were after the unlock" \
            "$(cmp -s "$OUT/before-dark.png" "$OUT/after-dark-lock.png" && echo true || echo false)"
    else
        say "skip the dark lock: no swaylock"
    fi
    # A screen unplugged, and one plugged in, while all are dark and their buffers are gone.
    plug="$SCREENS/connector1/status"
    if [[ -w "$plug" ]]; then
        unplug() { echo 2 >"$plug"; sleep 1; }
        replug() { echo 1 >"$plug"; sleep 1; }
        dark_cycle 12 unplug
        check "one screen is left and lit after an unplug in the dark" "$outputs | length == 1 and all(.lit)"
        dark_cycle 12 replug
        sleep 1
        dump >"$OUT/dump.json"
        check "both screens are lit after a plug in the dark" "$outputs | length == $CONNECTED and all(.lit)"
    else
        say "skip the unplug in the dark: $plug is not writable"
    fi
    kill "${STILL[@]}" 2>/dev/null || true
    wait "${STILL[@]}" 2>/dev/null || true
fi

# The renderer. `auto` takes no software Vulkan by itself, and this card has no GPU: then GLES draws and
# Vulkan is not even looked for. With POISE_TEST_AUTO_SOFTWARE `auto` takes it, as it does a real GPU.
# A Vulkan that cannot draw at start, or fails twice while it draws, leaves the screens to GLES with the
# reason in the dump; so does one without a driver (VK_DRIVER_FILES names no file).
renderer='.backend.renderer'
ASKED=auto
[[ " ${EXTRA[*]} " =~ \ --renderer[=\ ]([a-z]+)\  ]] && ASKED="${BASH_REMATCH[1]}"
no_loader() {
    if grep -q libvulkan "/proc/$(pgrep -P "$POISE_PID" -x poise || echo "$POISE_PID")/maps"; then
        say "FAIL the Vulkan loader is mapped"
        FAILS=$((FAILS + 1))
    fi
}
if [[ "$ASKED" == gles ]]; then
    check "GLES draws as asked" "$renderer.active == \"gles\" and $renderer.why_not == null"
    no_loader
elif [[ "$ASKED" == auto && -z "${POISE_TEST_AUTO_SOFTWARE:-}" ]]; then
    check "auto is GLES without a GPU" "$renderer.active == \"gles\" and ($renderer.why_not | contains(\"no GPU\"))"
    no_loader
elif [[ -n "${VK_DRIVER_FILES:-}" && ! -e "$VK_DRIVER_FILES" ]]; then
    check "GLES draws without a Vulkan driver" "$renderer.active == \"gles\" and $renderer.why_not != null"
elif [[ -n "${POISE_VULKAN_FAIL:-}" ]]; then
    check "GLES took over from Vulkan (POISE_VULKAN_FAIL=$POISE_VULKAN_FAIL)" \
        "$renderer.active == \"gles\" and $renderer.asked_for == \"$ASKED\" and ($renderer.why_not | contains(\"POISE_VULKAN_FAIL\"))"
    if [[ "$POISE_VULKAN_FAIL" == lost ]]; then
        check "it failed twice while it drew" ".backend.state.vulkan_failures == 2"
    fi
else
    check "Vulkan draws the screens and never failed" "$renderer.active == \"vulkan\" and .backend.state.vulkan_failures == 0"
fi
say "     renderer: $(jq -c "$renderer" "$OUT/dump.json")"

# Return to the session (a VT switch away and back, through the noop seat). Coming back, a helper
# thread brings GPU memory back before anything is drawn (bare-metal bug: the first frame after a
# return blocked the main loop for 13 s, and run-tty's watchdog would have killed Poise). The
# helper sleeps VKMS_RESTORE_DELAY_MS each time, so Poise must keep answering IPC meanwhile.
restored() { grep -c 'GPU memory restored' "$LOG" || true; }
total_frames() { dump | jq '[.backend.gpus[].outputs[].stats.frames_presented] | add'; }
return_check() { # return_check <label> <restored count to wait for> <seconds limit>
    local pings=0 failed=0 start=$SECONDS
    while (($(restored) < $2)) && ((SECONDS - start < $3)); do
        timeout 3 "$CTL" -s "$IPC_SOCK" ping >/dev/null 2>&1 || failed=$((failed + 1))
        pings=$((pings + 1))
        sleep 1
    done
    expect "$1: GPU memory restored" "$2" "$(restored)"
    expect "$1: IPC answered every ping while restoring ($pings pings)" 0 "$failed"
}
if ((RESTORE_DELAY_MS > 0)); then
    restore_round() { # restore_round <label>: away, back, away before the helper is done, back
        local before frames_wait
        before="$(restored)"
        ipc poise_test_session pause
        sleep 0.5
        ipc poise_test_session resume
        sleep 1
        frames_wait="$(total_frames)"
        ipc poise_test_session pause
        sleep 0.5
        ipc poise_test_session resume
        sleep 1
        expect "$1: nothing is drawn while GPU memory comes back" "$frames_wait" "$(total_frames)"
        dump >"$OUT/dump.json"
        check "$1: debug dump says it waits for the GPU with input held" \
            ".backend.state.gpu_restoring == true and .backend.state.input_held == true"
        # The first run is no longer waited for; the second waits behind it.
        return_check "$1" $((before + 1)) $((RESTORE_DELAY_MS * 3 / 1000 + 20))
        sleep 1
        (($(total_frames) > frames_wait)) && say "ok   $1: drawing resumes" ||
            { say "FAIL $1: nothing drawn after the restore"; FAILS=$((FAILS + 1)); }
        dump >"$OUT/dump.json"
        check_errors "$1: session active, input let through, no flip timeouts or present errors" \
            ".backend.state.session_active == true and .backend.state.input_held == false"
    }
    restore_round "return"
    expect "the layout is the same after a return" "$before" "$(layout)"
else
    say "skip return to the session: VKMS_RESTORE_DELAY_MS=0"
fi

# 5. Screenshots through the compositor's capture path (wlr-screencopy / ext-image-copy-capture).
if [[ -n "$WAYLAND_NAME" ]]; then
    if [[ -x "$GRIM" ]]; then
        for name in $(jq -r "$outputs[].name" "$OUT/dump.json"); do
            if WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 20 "$GRIM" -o "$name" "$OUT/screen-$name.png" 2>>"$OUT/grim.log"; then
                say "ok   screenshot $OUT/screen-$name.png"
            else
                say "FAIL screenshot of $name (see $OUT/grim.log)"
                FAILS=$((FAILS + 1))
            fi
        done
    else
        say "skip screenshots: grim not available"
    fi
fi

# Another monitor on a port that stays connected, and modes that the card refuses: on the last output,
# as if (vkms has neither EDIDs nor limits). The other outputs stay lit and are not set again.
monitor() { # monitor <description> <serial> <mode it must show>
    local want="$outputs | all(.lit) and any(.name == \"$last\" and (.mode | startswith(\"$3@\")))"
    for _ in $(seq 1 50); do
        dump >"$OUT/dump.json"
        jq -e "$want" "$OUT/dump.json" >/dev/null && break
        sleep 0.2
    done
    check "$1" "$want"
    expect "$1: its serial" "$2" "$(timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_outputs |
        jq -r --arg n "$last" '.[] | select(.name == $n) | .serial')"
}
others_modesets() { dump | jq -c --arg n "$last" "[$outputs[] | select(.name != \$n) | .modesets]"; }
if ((${#NAMES[@]} > 1)); then
    others="$(others_modesets)"
    ipc poise_test_monitor "$last" S1 1024x768 800x600 640x480
    sleep 1
    monitor "another monitor on a connected port" S1 1024x768
    ipc poise_test_monitor "$last" S2 800x600 640x480
    sleep 1
    monitor "a monitor with fewer modes" S2 800x600
    ipc poise_test_monitor "$last" S2 1024x768 800x600 640x480
    sleep 1
    monitor "the same monitor with more modes" S2 1024x768
    ipc poise_test_refuse_modes "$last" 800x600
    ipc poise_test_monitor "$last" S3 1024x768 800x600 640x480
    sleep 1
    monitor "a lower mode when the test refuses the best" S3 800x600
    ipc output "$last" mode 1024x768 || true
    sleep 1
    monitor "a mode that is asked for and refused changes nothing" S3 800x600
    ipc poise_test_refuse_modes "$last" 640x480 late
    ipc poise_test_monitor "$last" S4 1024x768 800x600 640x480
    sleep 1
    monitor "a lower mode when the first frame is refused" S4 640x480
    # Vulkan without a GPU draws into one layout, so there is no plainer buffer to try.
    if [[ "$(dump | jq -r .backend.renderer.active)" == vulkan ]]; then
        say "skip a plainer buffer: this Vulkan has one layout"
    else
        said() { grep -c 'the same mode with a plainer buffer follows' "$LOG" || true; }
        said_before="$(said)"
        ipc poise_test_refuse_modes "$last" 640x480 layouts
        ipc poise_test_monitor "$last" S6 1024x768 800x600 640x480
        sleep 1
        monitor "the best mode with a plainer buffer when the first frame is refused" S6 1024x768
        check "its buffer has other layouts than that of the other output" \
            "$outputs | map(.swapchain_modifiers) | unique | length > 1"
        expect "the log says what was refused" $((said_before + 1)) "$(said)"
    fi
    ipc poise_test_refuse_modes "$last" off
    ipc poise_test_monitor "$last" S5 1024x768 800x600 640x480
    sleep 1
    monitor "the best mode when nothing is refused" S5 1024x768
    # A link that goes bad: the screen is lit anew, and with a lower mode when it goes bad again.
    own_modesets() { dump | jq --arg n "$last" "$outputs[] | select(.name == \$n) | .modesets"; }
    own="$(own_modesets)"
    ipc poise_test_bad_link "$last"
    sleep 1
    monitor "the same mode after a bad link" S5 1024x768
    expect "a bad link leads to one mode set" $((own + 1)) "$(own_modesets)"
    ipc poise_test_bad_link "$last"
    sleep 1
    monitor "a lower mode when the link goes bad again" S5 800x600
    # The monitor has 800x600 at 60 and at 56 Hz.
    ipc poise_test_bad_link "$last"
    sleep 1
    ipc poise_test_bad_link "$last"
    sleep 1
    monitor "and a lower one after that" S5 640x480
    own="$(own_modesets)"
    ipc poise_test_bad_link "$last"
    ipc poise_test_bad_link "$last"
    sleep 1
    monitor "with no lower mode left it stays" S5 640x480
    expect "and no mode is set for ever" "$own" "$(own_modesets)"
    expect "no mode was set on the other outputs" "$others" "$(others_modesets)"
else
    say "skip the monitor on a connected port: one output only"
fi

# Direct scanout: a window like Chrome's and mpv's, with alpha in its format and an opaque region.
if [[ -n "$WAYLAND_NAME" && -x "$SCANOUT_WINDOW" ]]; then
    [[ -p "$OUT/scanout.in" ]] || mkfifo "$OUT/scanout.in"
    WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 600 "$SCANOUT_WINDOW" "$CARD" \
        <"$OUT/scanout.in" >"$OUT/scanout.log" 2>&1 &
    SCANOUT_PID=$!
    exec 9>"$OUT/scanout.in"
    # direct <what> <jq expression on scanout.json>: tell the window, let it settle, and look at what
    # a second of its frames became, again until it is as expected. How many frames are drawn in a
    # second is up to the load on this machine (software rendering), so one look is not enough.
    direct() {
        [[ -z "$1" ]] || echo "$1" >&9
        sleep 2
        for _ in $(seq 1 10); do
            look
            jq -e "$2" "$OUT/scanout.json" >/dev/null && break
        done
        cp "$OUT/dump.json" "$OUT/dump-scanout-${1:-start}.json"
        say "     ${1:-start}: $(jq -c . "$OUT/scanout.json")"
    }
    look() {
        dump >"$OUT/dump-before.json"
        sleep 1.5
        dump >"$OUT/dump.json"
        jq -s "map($outputs | {
                direct: (map(.stats.direct_scanout_frames) | add),
                alpha: (map(.stats.scanout_refused.alpha // 0) | add),
                kms_test: (map(.stats.scanout_refused.kms_test // 0) | add),
                coding: (map(.stats.scanout_refused.video_coding // 0) | add),
                read_as: (map(select(.last_direct_scanout) | .video_coding[0]) | first),
                format: (map(select(.last_direct_scanout) | .primary_format) | first)
            }) | {direct: (.[1].direct - .[0].direct), alpha: (.[1].alpha - .[0].alpha),
                  kms_test: (.[1].kms_test - .[0].kms_test), coding: (.[1].coding - .[0].coding),
                  read_as: .[1].read_as, format: .[1].format}" \
            "$OUT/dump-before.json" "$OUT/dump.json" >"$OUT/scanout.json"
    }
    went() { # went <description> <jq expression on scanout.json>
        jq -e "$2" "$OUT/scanout.json" >/dev/null && say "ok   $1" ||
            { say "FAIL $1"; FAILS=$((FAILS + 1)); }
    }
    direct "" '.direct > 10 and .alpha == 0 and .format == "XR24"'
    went "a window that is opaque by its region goes straight to the screen" ".direct > 10 and .alpha == 0"
    went "it is shown in the format without alpha" '.format == "XR24"'
    # seen <window|grey|other>: what a screenshot has in the middle of the window's screen.
    seen() {
        jq -r "$outputs | map(select(.last_direct_scanout))[0].name // empty" "$OUT/dump.json" >"$OUT/scanout-output"
        WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 20 "$GRIM" -t ppm -o "$(cat "$OUT/scanout-output")" - 2>>"$OUT/grim.log" |
            tail -n +4 | od -An -v -tu1 -w3 | awk '$2 > 150 && $1 < 100 && $3 < 100 {n++}
                END {print (NR == 0 ? "no picture" : n > NR / 2 ? "window" : "no window")}'
    }
    if [[ -x "$GRIM" ]]; then
        direct solid ".direct > 10"
        expect "a screenshot meanwhile has the window" window "$(seen)"
        ipc '[app_id="scanout"] poise_private always'
        direct "" ".direct > 10"
        went "a private window goes straight to the screen too" ".direct > 10"
        expect "and a screenshot does not have it" "no window" "$(seen)"
        ipc '[app_id="scanout"] poise_private off'
    fi
    direct note ".direct == 0"
    went "under a notification it is drawn" ".direct == 0"
    direct no-note ".direct > 10"
    went "and straight to the screen once that is gone" ".direct > 10"
    # The pointer over it, moving all the time: the cursor has a plane of its own.
    (for i in $(seq 1 600); do ipc seat - cursor move $((i % 2 ? 9 : -9)) $((i % 4 < 2 ? 3 : -3)); sleep 0.05; done) &
    MOVER=$!
    direct opaque ".direct > 10"
    kill "$MOVER" 2>/dev/null || true
    wait "$MOVER" 2>/dev/null || true
    went "under a moving cursor it still does" ".direct > 10"
    if [[ -x "$SWAYLOCK" ]]; then
        env -u LD_LIBRARY_PATH WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 60 "$SWAYLOCK" -C /dev/null -c 202020 \
            >>"$OUT/swaylock.log" 2>&1 &
        LOCKER=$!
        direct opaque ".direct == 0"
        went "under a lock it does not" ".direct == 0"
        check "the session is locked meanwhile" ".session_locked == true"
        kill -USR1 "$(pgrep -P "$LOCKER" | head -n1)" 2>/dev/null || true
        wait "$LOCKER" 2>/dev/null || true
        direct opaque ".direct > 10"
        went "after the unlock it does" ".direct > 10"
    fi
    direct hole ".direct == 0 and .alpha > 0"
    went "with a hole in its region it is drawn" ".direct == 0 and .alpha > 0"
    direct half ".direct + .kms_test > 0"
    went "enlarged, it goes to the screen or is drawn after the card refused it" ".direct + .kms_test > 0"
    direct opaque ".direct > 10"
    went "and straight to the screen again" ".direct > 10"
    # Its new buffers change nothing that is seen, and still it must get the old ones back: an app that
    # waits for them, as Chrome does, would stand still from here on.
    direct unseen ".direct > 0"
    went "buffers that change nothing in sight do not keep the old ones on the screen" ".direct > 0"
    direct opaque ".direct > 10"
    went "and the window draws on after them" ".direct > 10"
    # A video: the plane must read it as Poise would draw it. The card may have no such plane.
    refused_video() { jq -e '.direct == 0 and .coding > 0' "$OUT/scanout.json" >/dev/null; }
    direct video '(.direct > 10 and .format == "NV12") or (.direct == 0 and .coding > 0)'
    if refused_video; then
        say "     the card does not say how it reads a video: it is drawn"
    else
        went "a video goes straight to the screen" '.direct > 10 and .format == "NV12"'
        went "read in BT.709 narrow range" '.read_as == ["ITU-R BT.709 YCbCr", "YCbCr limited range"]'
        direct video-601-full '.direct > 10 and .format == "NV12"'
        went "and so does one with another matrix and range" '.direct > 10 and .format == "NV12"'
        went "read as its app says" '.read_as == ["ITU-R BT.601 YCbCr", "YCbCr full range"]'
    fi
    direct opaque ".direct > 10 and .format == \"XR24\""
    went "and RGB again after it" ".direct > 10 and .format == \"XR24\""
    direct window ".direct == 0"
    went "not as a tile" ".direct == 0"
    # A video in a tile may have a layer of its own, where the setting allows it: only with nothing
    # drawn over it, so without the look's round corners and lines.
    bare() { ipc 'corner_radius 0; poise_edge lines off'; }
    layers() { # layers <description> <jq condition on the number of layers in use>
        for _ in $(seq 1 25); do
            dump >"$OUT/dump.json"
            jq -e "$outputs | map(.last_overlay_count) | add | $2" "$OUT/dump.json" >/dev/null && break
            sleep 0.2
        done
        check "$1" "$outputs | map(.last_overlay_count) | add | $2"
    }
    if jq -e "$outputs | all(.overlay_planes | length > 0)" "$OUT/dump.json" >/dev/null; then
        echo video >&9
        bare
        layers "a video in a bare tile has a layer of its own" ". > 0"
        ipc output '*' overlays off
        layers "and none with overlays off" ". == 0"
        ipc output '*' overlays on
        layers "and one again with overlays on" ". > 0"
        echo '[[outputs]]' >>"$CONFIG"
        printf 'name = "*"\noverlays = false\n' >>"$CONFIG"
        ipc reload
        bare
        sleep 2 # until the look alone would allow a layer again
        layers "a reload takes the setting of the file" ". == 0"
        sed -i 's/^overlays = false$/overlays = true/' "$CONFIG"
        ipc reload
        bare
        layers "also the other way" ". > 0"
        echo opaque >&9
        ipc reload
    else
        say "skip overlays: the card has none (dev/vkms-setup.sh --teardown, then set it up again)"
    fi
    direct fullscreen ".direct > 10"
    went "in fullscreen again it does" ".direct > 10"
    check "no window drawn before its texture was uploaded (direct scanout)" \
        "$outputs | all(.stats.missing_textures == 0)"
    check_errors "no flip timeouts or present errors around direct scanout"
    exec 9>&-
    wait "$SCANOUT_PID" 2>/dev/null || true
else
    say "skip direct scanout: no scanout-window next to $BIN"
fi

# 6. Session lock, last because it stays locked. One output is off; then a second locker takes over
# from a killed one with every output off, and a third while the outputs go off and on. `locked` must
# come after a lock frame on each lit output, not from the timeout that covers broken outputs.
if [[ -n "$WAYLAND_NAME" && -x "$SWAYLOCK" ]]; then
    confirmed_locks() { grep -c 'confirmed locked' "$LOG" || true; }
    lock_check() { # lock_check <number of locks confirmed since $LOCKS> <description>
        env -u LD_LIBRARY_PATH WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 30 "$SWAYLOCK" -C /dev/null -c 202020 \
            >>"$OUT/swaylock.log" 2>&1 &
        LOCKER=$!
        for _ in $(seq 1 50); do
            (($(confirmed_locks) >= LOCKS + $1)) && break
            sleep 0.1
        done
        if (($(confirmed_locks) == LOCKS + $1)) && ! grep -q 'confirming the lock anyway' "$LOG"; then
            say "ok   $2"
        else
            say "FAIL $2"
            FAILS=$((FAILS + 1))
        fi
        kill -KILL "$LOCKER" 2>/dev/null || true
        wait "$LOCKER" 2>/dev/null || true
    }
    # First a lock under `lock_fade`, left with SIGUSR1 (swaylock unlocks). Its frames are opaque, so
    # the fade is over at once; while it could still fade out, nothing is drawn.
    confirmed="$(confirmed_locks)"
    ipc lock_fade on 1000
    env -u LD_LIBRARY_PATH WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 30 "$SWAYLOCK" -C /dev/null -c 202020 \
        >>"$OUT/swaylock.log" 2>&1 &
    LOCKER=$!
    for _ in $(seq 1 100); do
        (($(confirmed_locks) > confirmed)) && break
        sleep 0.1
    done
    sleep 1
    dump >"$OUT/dump.json"
    check "a lock under lock_fade is confirmed and held" '.session_locked == true and .lock_fade == "held"'
    held_frames="$(jq "[$outputs[].stats.frames_presented] | add" "$OUT/dump.json")"
    sleep 3
    dump >"$OUT/dump.json"
    check "a held lock_fade draws nothing ($held_frames frames before 3 s)" \
        "[$outputs[].stats.frames_presented] | add <= $held_frames + 2"
    pkill -USR1 -P "$LOCKER" 2>/dev/null || true
    wait "$LOCKER" 2>/dev/null || true
    sleep 0.5
    dump >"$OUT/dump.json"
    check "unlocking ends lock_fade" '.session_locked == false and .lock_fade == "off"'

    # The session is paused (a suspend, a VT switch) in the middle of a fade: it comes back locked.
    if [[ -x "$FADER" ]]; then
        confirmed="$(confirmed_locks)"
        [[ -p "$OUT/fader.in" ]] || mkfifo "$OUT/fader.in"
        WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 60 "$FADER" <"$OUT/fader.in" >"$OUT/fader.log" 2>&1 &
        LOCKER=$!
        ipc lock_fade on 60000
        exec 9>"$OUT/fader.in"
        for _ in $(seq 1 50); do
            grep -q fading "$OUT/fader.log" && break
            sleep 0.1
        done
        dump >"$OUT/dump.json"
        check "the lock fades over the desktop" '.session_locked == true and .lock_fade == "in"'
        expect "a fading lock is not confirmed" "$confirmed" "$(confirmed_locks)"
        ipc poise_test_session pause
        sleep 0.5
        dump >"$OUT/dump.json"
        check "a pause in the fade cuts to the lock" '.session_locked == true and .lock_fade == "cut"'
        expect "the cut lock is confirmed" "$((confirmed + 1))" "$(confirmed_locks)"
        ipc poise_test_session resume
        sleep $((RESTORE_DELAY_MS / 1000 + 2))
        dump >"$OUT/dump.json"
        check "still cut to the lock after the return" \
            '.session_locked == true and .lock_fade == "cut" and .backend.state.session_active == true'
        # The same while the lock holds, and what follows a sleep. It is not asked for again.
        for away in "pause resume" sleep; do
            for step in $away; do
                ipc poise_test_session "$step"
                sleep 0.5
            done
            sleep $((RESTORE_DELAY_MS / 1000 + 2))
            dump >"$OUT/dump.json"
            check "still locked after $away" \
                '.session_locked == true and .backend.state.session_active == true'
        done
        expect "the lock was confirmed once" "$((confirmed + 1))" "$(confirmed_locks)"
        exec 9>&-
        wait "$LOCKER" 2>/dev/null || true
        sleep 0.5
        dump >"$OUT/dump.json"
        check "unlocked after the cut fade" '.session_locked == false and .lock_fade == "off"'
    else
        say "skip the pause in a fade: no lock-fader next to $BIN"
    fi
    # A window that draws all the time behind the lock: no screen draws for it, a new frame of the
    # lock is drawn on its own screen only, and the unlock shows the window's newest content.
    if [[ -x "$FADER" && -x "$BUSY_WINDOW" ]]; then
        frames() { dump | jq -c "[$outputs[].stats.frames_presented]"; }
        [[ -p "$OUT/busy.in" ]] || mkfifo "$OUT/busy.in"
        WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 90 "$BUSY_WINDOW" <"$OUT/busy.in" >"$OUT/busy.log" 2>&1 &
        BUSY_PID=$!
        exec 8>"$OUT/busy.in"
        sleep 1
        [[ -p "$OUT/fader.in" ]] || mkfifo "$OUT/fader.in"
        confirmed="$(confirmed_locks)"
        WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 60 "$FADER" <"$OUT/fader.in" >"$OUT/fader.log" 2>&1 8>&- &
        LOCKER=$!
        exec 9>"$OUT/fader.in"
        for _ in $(seq 1 50); do
            (($(confirmed_locks) > confirmed)) && break
            sleep 0.1
        done
        sleep 1.5
        before="$(frames)"
        sleep 3
        after="$(frames)"
        expect "a busy window behind the lock draws no frame in 3 s" "$before" "$after"
        echo draw >&9
        sleep 1
        expect "a new lock frame is drawn once, on its own screen only" 1 \
            "$(jq -n --argjson a "$after" --argjson b "$(frames)" '[$a, $b] | transpose | map(.[1] - .[0]) | add')"
        echo stop >&8
        sleep 0.5
        read -r _ committed _ released <"$OUT/busy.log" || true
        ((committed > 60 && released >= committed - 2)) &&
            say "ok   the hidden window got its buffers back ($released of $committed)" ||
            { say "FAIL the hidden window got $released of $committed buffers back"; FAILS=$((FAILS + 1)); }
        exec 9>&-
        wait "$LOCKER" 2>/dev/null || true
        sleep 1.5
        if [[ -x "${GRIM:-}" ]]; then
            # In two steps, so that a slow look at the pixels does not use up the time for the capture.
            WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 20 "$GRIM" -t ppm "$OUT/unlocked.ppm" 2>>"$OUT/grim.log"
            seen="$(tail -n +4 "$OUT/unlocked.ppm" |
                od -An -v -tu1 -w3 | awk '$2 > 150 && $1 < 100 && $3 < 100 {g=1} $1 > 150 && $2 < 100 && $3 < 100 {r=1}
                    END {print (g ? "newest" : "no newest") (r ? ", old" : "")}')"
            expect "the unlock shows the newest content of the window" newest "$seen"
        fi
        kill "$BUSY_PID" 2>/dev/null || true
        exec 8>&-
        wait "$BUSY_PID" 2>/dev/null || true
        sleep 0.5
        dump >"$OUT/dump.json"
        check "unlocked after the busy window" '.session_locked == false'
    else
        say "skip the busy window behind the lock: no lock-fader and busy-window next to $BIN"
    fi
    LOCKS="$(confirmed_locks)"

    ipc output "$(jq -r "$outputs[0].name" "$OUT/dump.json")" power off
    sleep 0.3
    lock_check 1 "lock is confirmed with one output off"
    is_off "$(jq -r "$outputs[0].name" "$OUT/dump.json")" "the output that is off stays dark while locking"
    ipc output '*' power off
    sleep 0.3
    lock_check 2 "lock is confirmed with every output off"
    for n in "${NAMES[@]}"; do is_off "$n" "$n stays off while the session locks"; done
    (for _ in $(seq 1 12); do ipc output '*' power toggle; sleep 0.02; done) &
    TOGGLER=$!
    lock_check 3 "lock is confirmed while outputs go off and on"
    wait "$TOGGLER"
    ipc output '*' power off
    sleep 0.5
    ipc output '*' power on
    sleep 1
    for n in "${NAMES[@]}"; do is_on "$n" "$n lights up while locked"; done
    dump >"$OUT/dump.json"
    check "still locked after the locker was killed" ".session_locked == true"
    for away in "pause resume" sleep; do
        for step in $away; do ipc poise_test_session "$step"; sleep 0.5; done
        sleep $((RESTORE_DELAY_MS / 1000 + 2))
        dump >"$OUT/dump.json"
        check "still locked after $away without a locker" ".session_locked == true"
    done
    # Locked and idle: nothing changes, so nothing is drawn (it redrew every output on every turn).
    locked_frames="$(jq "[$outputs[].stats.frames_presented] | add" "$OUT/dump.json")"
    sleep 3
    dump >"$OUT/dump.json"
    check "locked and idle draws nothing ($locked_frames frames before 3 s)" \
        "[$outputs[].stats.frames_presented] | add <= $locked_frames + 2"
    check_errors "no flip timeouts or present errors while locked"
    if ((RESTORE_DELAY_MS > 0)); then
        restore_round "locked return"
        check "locked return: still locked" ".session_locked == true"
    fi
else
    say "skip session lock: swaylock not available"
fi

if [[ -n "${POISE_TEST_GIVE_WAY:-}" ]]; then
    dump >"$OUT/dump.json"
    check "frames waited for the other screen ($(jq -c "$outputs | map(.gave_way)" "$OUT/dump.json"))" \
        "$outputs | map(.gave_way) | add > 0"
fi

kill -0 "$POISE_PID" 2>/dev/null || { FAILS=$((FAILS + 1)); say "FAIL poise died during the checks"; }
# Its end counts too.
kill -TERM "$POISE_PID" 2>/dev/null || true
for _ in $(seq 1 100); do kill -0 "$POISE_PID" 2>/dev/null || break; sleep 0.1; done
grep -aqE 'panicked|fatal signal' "$LOG" && { FAILS=$((FAILS + 1)); say "FAIL panic/crash in $LOG"; }

say "artifacts in $OUT"
if ((FAILS)); then
    tail -n 30 "$LOG" >&2
    die "$FAILS check(s) failed"
fi
say "PASS"
