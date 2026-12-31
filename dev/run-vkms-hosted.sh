#!/usr/bin/env bash
# Live switch on the virtual KMS card: poise-host owns the seat and the vkms card, Poise
# runs `--drm` under it and is killed (kill -9) and replaced while real clients run. The screen must
# keep its last frame (never dark), the apps must stay, a takeover must not modeset. Prints the
# freeze per kill. See docs/LIVE_SWITCH.md.
# The last part does it with a window that goes straight to the screen, and shares the screen over it.
#
#   dev/run-vkms-hosted.sh [--kills N] [--from DIR] [-- POISE ARGS]
#
# --kills N (default 10). --from DIR starts the host and Poise of another build (DIR/bin/poise-host
# and DIR/bin/poise, such as the installed store path) and first switches to this one, as after
# `nix profile upgrade`: the same path, another build behind it. The old host stays, as it does
# until the next login.
#
# Same safety as dev/run-vkms.sh: only the vkms card on udev seat $VKMS_SEAT (never card0), given
# to the host as its only --allow-device and to Poise as its only --drm-device, the host limited to
# --udev-seat $VKMS_SEAT; LIBSEAT_BACKEND=noop (no VT, no logind session, no master taken from
# anyone); --no-libinput; a private XDG_RUNTIME_DIR and config; no systemd session.
#
# Environment: POISE_BIN (use this build and the programs beside it), POISE_PROFILE (debug|release,
# default release), VKMS_SEAT, VKMS_OUT, VKMS_TIMEOUT. VKMS_KEYBOARD=1 makes a keyboard with uinput and
# takes it away as logind does; only in a virtual machine (nix/vkms-test.nix), where a udev rule puts
# it on $VKMS_SEAT. Without that rule your own session would get it.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SEAT="${VKMS_SEAT:-seat-vkms}"
PROFILE="${POISE_PROFILE:-release}"
LIMIT="${VKMS_TIMEOUT:-900}"
KILLS=10
FROM=""
EXTRA=()
while (($#)); do
    case "$1" in
        --kills) KILLS="$2"; shift ;;
        --from) FROM="$2"; shift ;;
        --) shift; EXTRA=("$@"); break ;;
        *) echo "run-vkms-hosted: unknown argument $1" >&2; exit 2 ;;
    esac
    shift
done

say() { echo "run-vkms-hosted: $*"; }
die() { echo "run-vkms-hosted: FAIL: $*" >&2; exit 1; }

# 1. The card: a faux/vkms node on our seat. Never anything on seat0.
CARD=""
for c in /sys/class/drm/card*; do
    [[ "$(basename "$c")" =~ ^card[0-9]+$ ]] || continue
    realpath "$c/device" | grep -qE '/faux/|vkms' || continue
    node="/dev/dri/$(basename "$c")"
    seat="$(udevadm info --query=property --property=ID_SEAT --value "$node" 2>/dev/null || true)"
    [[ "$seat" == "$SEAT" ]] && { CARD="$node"; break; }
done
[[ -n "$CARD" ]] || { echo "run-vkms-hosted: no vkms card on $SEAT; run dev/vkms-setup.sh as root" >&2; exit 3; }
[[ -r "$CARD" && -w "$CARD" ]] || die "$CARD is not read/writable by $(id -un)"
say "card $CARD"
# One run at a time, with the lock of dev/run-vkms.sh: the card has one master.
exec 8>/tmp/poise-vkms.lock
if ! flock -n 8; then
    say "waiting for another run on $CARD"
    flock -w 900 8 || die "another run still has $CARD"
fi

# 2. Binaries.
if [[ -n "${POISE_BIN:-}" ]]; then
    T="$(dirname "$POISE_BIN")"
else
    say "building poise, poisectl, poise-host and the test programs ($PROFILE)..."
    flags=(); [[ "$PROFILE" == release ]] && flags=(--release)
    (cd "$ROOT" && cargo build "${flags[@]}" --bin poise --bin poisectl --bin poise-host --bin kms-watch \
        --bin scanout-window --bin picture-taker)
    T="$ROOT/target/$PROFILE"
fi
BIN="$T/poise" CTL="$T/poisectl" HOST="$T/poise-host" WATCH="$T/kms-watch"

# 3. A private world.
OUT="${VKMS_OUT:-$(mktemp -d -t poise-vkms-hosted.XXXXXX)}"
mkdir -p "$OUT"
RUNTIME="$(mktemp -d -t poise-vkms-run.XXXXXX)"
chmod 700 "$RUNTIME"
CONFIG="$OUT/config.toml"
# The host runs Poise by this path, which stands for ~/.nix-profile/bin/poise.
RUNS_AS="$RUNTIME/poise"
ln -s "$BIN" "$RUNS_AS"
if [[ -n "$FROM" ]]; then
    [[ -x "$FROM/bin/poise" && -x "$FROM/bin/poise-host" ]] || die "no poise and poise-host in $FROM/bin"
    ln -sfn "$FROM/bin/poise" "$RUNS_AS"
    HOST="$FROM/bin/poise-host"
fi
[[ -e "$CONFIG" ]] || : >"$CONFIG"
IPC_SOCK="$RUNTIME/sway-ipc.sock"
AI_SOCK="$RUNTIME/poise-ai.sock"
SOCKET="$RUNTIME/wayland-vkms"
ADMIN="$RUNTIME/wayland-vkms.host"
export XDG_RUNTIME_DIR="$RUNTIME" XDG_STATE_HOME="$OUT/state" XDG_SESSION_TYPE=wayland
export LIBSEAT_BACKEND=noop POISE_SYSTEMD_SESSION=0 POISE_LOG_JOURNAL=0
export POISE_LOG="${POISE_LOG:-info,poise_backend=debug,smithay=warn}"
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK I3SOCK POISE_AI_SOCK
if [[ -d /run/opengl-driver/lib ]]; then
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

PIDS=()
cleanup() {
    for p in "${PIDS[@]}"; do kill -TERM "$p" 2>/dev/null || true; done
    sleep 1
    for p in "${PIDS[@]}"; do kill -KILL "$p" 2>/dev/null || true; done
    rm -rf "$RUNTIME"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# A keyboard, until its input ends.
INPUT=(--no-libinput)
if [[ "${VKMS_KEYBOARD:-}" == 1 ]]; then
    INPUT=()
    python3 - <<'EOF3' &
import fcntl, os, struct, time
fd = os.open("/dev/uinput", os.O_WRONLY)
fcntl.ioctl(fd, 0x40045564, 1)  # UI_SET_EVBIT EV_KEY
for key in range(1, 128):
    fcntl.ioctl(fd, 0x40045565, key)  # UI_SET_KEYBIT
fcntl.ioctl(fd, 0x405C5503, struct.pack("4H80sI", 3, 1, 1, 1, b"poise test keyboard", 0))  # UI_DEV_SETUP
fcntl.ioctl(fd, 0x5501)  # UI_DEV_CREATE
time.sleep(3600)
EOF3
    PIDS+=($!)
fi

# 4. Watch the card from outside, then start the host with Poise under it.
"$WATCH" "$CARD" >"$OUT/kms.jsonl" 2>"$OUT/kms-watch.log" &
PIDS+=($!)
say "starting poise-host and poise on $CARD (logs: $OUT/host.log)"
setsid timeout --kill-after=10 "$LIMIT" "$HOST" --seat --allow-device "$CARD" --udev-seat "$SEAT" \
    --probation 0 --socket "$SOCKET" -- "$RUNS_AS" --drm --seat "$SEAT" --drm-device "$CARD" "${INPUT[@]}" --no-startup \
    --config "$CONFIG" --ipc-socket "$IPC_SOCK" --ai-socket "$AI_SOCK" "${EXTRA[@]}" \
    >"$OUT/host.log" 2>&1 </dev/null &
HOST_PID=$!
PIDS+=("$HOST_PID")

status() { timeout 5 "$HOST" --admin-socket "$ADMIN" ctl status 2>/dev/null || echo '{}'; }
dump() { timeout 5 "$CTL" -s "$IPC_SOCK" debug dump; }
ipc() { timeout 5 "$CTL" -s "$IPC_SOCK" "$@" >/dev/null; }
now_ms() { date +%s%3N; }
wait_ready() { # wait_ready <old poise pid>: until a new Poise is ready with all apps; echoes its pid
    local s pid
    for _ in $(seq 1 600); do
        kill -0 "$HOST_PID" 2>/dev/null || { tail -n 40 "$OUT/host.log" >&2; die "poise-host ended"; }
        s="$(status)"
        pid="$(jq -r '.poise_pid // empty' <<<"$s")"
        if [[ -n "$pid" && "$pid" != "$1" && "$(jq -r .ready <<<"$s")" == true ]]; then
            echo "$pid"
            return
        fi
        sleep 0.05
    done
    die "no new Poise became ready"
}
FAILS=0
ok() { say "ok   $1"; }
fail() { say "FAIL $1"; FAILS=$((FAILS + 1)); }
check() { if eval "$2"; then ok "$1"; else fail "$1"; fi; }

POISE="$(wait_ready none)"
WAYLAND_NAME="$SOCKET"
outputs='[.backend.gpus[].outputs[]]'
for _ in $(seq 1 100); do
    dump >"$OUT/dump.json" 2>/dev/null && jq -e "$outputs | length > 0 and all(.stats.frames_presented > 0)" \
        "$OUT/dump.json" >/dev/null 2>&1 && break
    sleep 0.2
done
check "hosted Poise presents on every output" "jq -e '$outputs | length > 0 and all(.stats.frames_presented > 0)' $OUT/dump.json >/dev/null"
# Times the screen may go dark on purpose, "from to" in ms: the first Poise's own modeset, the VT
# switch (coming back sets the mode again, as the other session may have changed it), power off.
echo "0 $(now_ms)" >"$OUT/expected-dark.txt"
check "the host holds the card, Poise renders on its own file" \
    "status | jq -e '.seat.cards == 1' >/dev/null && grep -q 'rendering on' $OUT/host.log"
mapfile -t NAMES < <(jq -r "${outputs}[].name" "$OUT/dump.json")

# 5. Real clients.
APPS=()
TERM_BIN="$(command -v foot || command -v alacritty || true)"
if [[ -n "$TERM_BIN" ]]; then
    for _ in 1 2; do
        env -u LD_LIBRARY_PATH LIBGL_ALWAYS_SOFTWARE=1 WAYLAND_DISPLAY="$WAYLAND_NAME" "$TERM_BIN" \
            -e sh -c 'while sleep 0.1; do date +%T.%N; done' >>"$OUT/clients.log" 2>&1 &
        APPS+=($!)
        PIDS+=($!)
    done
fi
GTK_BIN="$(command -v gnome-calculator || command -v gnome-text-editor || true)"
if [[ -n "$GTK_BIN" ]]; then
    env -u LD_LIBRARY_PATH GSK_RENDERER=cairo WAYLAND_DISPLAY="$WAYLAND_NAME" GDK_BACKEND=wayland \
        "$GTK_BIN" >>"$OUT/clients.log" 2>&1 &
    APPS+=($!)
    PIDS+=($!)
fi
windows() { timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_tree | jq '[.. | objects | select(.pid? and .pid > 0)] | length'; }
# Every app maps its window before the first kill (a GTK app on a loaded machine takes seconds).
for _ in $(seq 1 60); do (($(windows) >= ${#APPS[@]})) && break; sleep 0.5; done
WINDOWS="$(windows)"
say "${#APPS[@]} apps, $WINDOWS windows (terminal: ${TERM_BIN:-none}, GTK: ${GTK_BIN:-none})"

# 6. Kills and switches. Each: the screen keeps a frame, apps and windows stay, no modeset.
echo "what t_kill_ms t_ready_ms" >"$OUT/events.txt"
after_takeover() { # after_takeover <label>
    sleep 1
    dump >"$OUT/dump-$1.json"
    check "$1: no modeset in the takeover" "jq -e '$outputs | all(.modesets == 0)' $OUT/dump-$1.json >/dev/null"
    check "$1: every output presents" "jq -e '$outputs | length == ${#NAMES[@]} and all(.stats.frames_presented > 0)' $OUT/dump-$1.json >/dev/null"
    local alive=0
    for a in "${APPS[@]}"; do kill -0 "$a" 2>/dev/null && alive=$((alive + 1)); done
    check "$1: all ${#APPS[@]} apps alive" "((alive == ${#APPS[@]}))"
    check "$1: all $WINDOWS windows back" "(($(windows) == WINDOWS))"
}
if [[ -n "$FROM" ]]; then
    old="$POISE"
    check "upgrade: the old build runs" "[[ $(readlink -f /proc/$old/exe) == $FROM/* ]]"
    ln -sfn "$BIN" "$RUNS_AS"
    t="$(now_ms)"
    timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch >"$OUT/upgrade.json" || fail "the upgrade switch answered"
    POISE="$(wait_ready "$old")"
    echo "upgrade $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover upgrade
    check "upgrade: the new build runs, no fallback" "[[ $(readlink -f "/proc/$POISE/exe") == $BIN ]]"
fi
for i in $(seq 1 "$KILLS"); do
    t="$(now_ms)"
    kill -9 "$POISE"
    POISE="$(wait_ready "$POISE")"
    echo "kill-$i $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover "kill-$i"
done
for i in 1 2; do
    old="$POISE"
    t="$(now_ms)"
    timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch >"$OUT/switch-$i.json" || fail "switch $i answered"
    POISE="$(wait_ready "$old")"
    echo "switch-$i $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover "switch-$i"
done

# The retro look for a while (docs/LIVE_SWITCH.md, "Another look"): the command that runs, with
# `--look retro` added, then back.
mapfile -t RUNS < <(status | jq -r '.command[]')
GRIM="$(command -v grim || true)"
[[ -z "$GRIM" ]] && GRIM="$(cd "$ROOT" && timeout 120 nix build --no-link --print-out-paths --inputs-from . nixpkgs#grim 2>/dev/null || true)/bin/grim"
[[ -x "$GRIM" ]] || { GRIM=""; say "skip pictures: no grim"; }
for look in retro edge; do
    old="$POISE"
    t="$(now_ms)"
    if [[ "$look" == retro ]]; then
        timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch -- "${RUNS[@]}" --look retro >"$OUT/look-$look.json" || fail "switch to $look answered"
    else
        timeout 60 "$HOST" --admin-socket "$ADMIN" ctl back >"$OUT/look-$look.json" || fail "back to $look answered"
    fi
    POISE="$(wait_ready "$old")"
    echo "look-$look $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover "look-$look"
    check "look-$look: Poise runs with it" "grep -o 'look: [a-z0-9]*' $OUT/host.log | tail -n 1 | grep -qx 'look: $look'"
    # A picture to look at, through screencopy (`poise_capture_png` is for the offscreen renderer only).
    if [[ -n "$GRIM" ]]; then
        check "look-$look: a picture ($OUT/look-$look.png)" \
            "env -u LD_LIBRARY_PATH WAYLAND_DISPLAY=$WAYLAND_NAME timeout 20 $GRIM $OUT/look-$look.png && test -s $OUT/look-$look.png"
    fi
done

# 7. A VT switch, played by the noop seat: Poise lets go and comes back.
away_from="$(now_ms)"
timeout 5 "$HOST" --admin-socket "$ADMIN" ctl session away >/dev/null
sleep 1
check "session away: Poise paused" "dump | jq -e '.backend.state.session_active == false' >/dev/null"
timeout 5 "$HOST" --admin-socket "$ADMIN" ctl session back >/dev/null
sleep 2
check "session back: Poise active and presenting" \
    "dump | jq -e '.backend.state.session_active == true and ([.backend.gpus[].outputs[].stats.frames_presented] | add > 0)' >/dev/null"
# The same while Poise stands still: the session goes without it, is back before it says a word, and
# the same Poise goes on.
kill -STOP "$POISE"
timeout 5 "$HOST" --admin-socket "$ADMIN" ctl session away >/dev/null
sleep 2
check "session away with a stopped Poise: the host let the session go" \
    "grep -q 'did not stop using the devices in time' $OUT/host.log && status | jq -e '.seat.active == false' >/dev/null"
timeout 5 "$HOST" --admin-socket "$ADMIN" ctl session back >/dev/null
sleep 1
kill -CONT "$POISE"
sleep 2
presented() { dump | jq '[.backend.gpus[].outputs[].stats.frames_presented] | add'; }
frames="$(presented)"
ipc output '*' bg '#402060' solid_color
sleep 1
check "session back with a stopped Poise: the same Poise is active and presents" \
    "[[ '$(status | jq -r .poise_pid)' == '$POISE' ]] && (($(presented) > frames)) && dump | jq -e '.backend.state.session_active == true' >/dev/null"
# A switch that nobody hears of: logind revokes the devices, and is silent when our console is in
# front again before it looks (crates/poise-backend/src/drm/untold.rs).
if [[ "${VKMS_KEYBOARD:-}" == 1 ]]; then
    untold() { timeout 5 "$HOST" --admin-socket "$ADMIN" ctl session "$1" --untold >/dev/null || fail "session $1 --untold"; }
    told() { timeout 5 "$HOST" --admin-socket "$ADMIN" ctl session "$1" >/dev/null; }
    keyboards() { timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_inputs | jq '[.[] | select(.name == "poise test keyboard")] | length'; }
    pauses() { dump | jq .backend.state.session_pauses; }
    comes_back() { # comes_back <label> <pauses before>: the keyboard and the picture, after one pause
        for _ in $(seq 1 50); do (($(keyboards) == 1 && $(pauses) > $2)) && break; sleep 0.1; done
        check "$1: the keyboard is back" "(($(keyboards) == 1)) && status | jq -e '.seat.inputs == 1' >/dev/null"
        check "$1: Poise went away and came back once" "(($(pauses) == $2 + 1))"
        local frames
        frames="$(presented)"
        ipc output '*' bg "#$(printf '%06x' $((RANDOM * 256)))" solid_color
        sleep 1
        check "$1: Poise presents" "(($(presented) > frames))"
    }
    for _ in $(seq 1 50); do (($(keyboards) == 1)) && break; sleep 0.1; done
    check "Poise has the keyboard" "(($(keyboards) == 1))"
    had="$(pauses)"
    untold away
    sleep 1
    check "untold: away, the keyboard is gone and Poise waits for the card" "(($(keyboards) == 0 && $(pauses) == had))"
    untold back
    comes_back "untold" "$had"
    # There and back while Poise stands still.
    had="$(pauses)"
    kill -STOP "$POISE"
    untold away
    untold back
    sleep 2
    kill -CONT "$POISE"
    comes_back "untold, Poise held" "$had"
    # The ordinary order: logind takes the devices, and the word follows.
    had="$(pauses)"
    untold away
    told away
    sleep 1
    untold back
    told back
    comes_back "revoked, then told" "$had"
    # The same while Poise is held through all of it.
    had="$(pauses)"
    kill -STOP "$POISE"
    untold away
    told away
    sleep 1.5
    untold back
    told back
    kill -CONT "$POISE"
    comes_back "revoked, then told, Poise held" "$had"
    # With dark screens, as while the lid is closed.
    had="$(pauses)"
    ipc output '*' power off
    sleep 1
    untold away
    untold back
    sleep 1
    ipc output '*' power on
    comes_back "untold, dark" "$had"
fi
echo "$away_from $(now_ms)" >>"$OUT/expected-dark.txt"

# 7b. What commands set outlives a kill and a switch, on the screen too: another mode and scale
# without a modeset in the takeover (docs/LIVE_SWITCH.md, "What survives").
last="${NAMES[-1]}"
output_json() { timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_outputs | jq -c --arg n "$last" '.[] | select(.name == $n) | {current_mode, scale, rect, transform}'; }
was="$(output_json)"
other="$(timeout 5 "$CTL" -s "$IPC_SOCK" -r -t get_outputs | jq -r --arg n "$last" '.[] | select(.name == $n) | .current_mode as $c
    | [.modes[] | select(.width < $c.width and .width >= 800)][0] | "\(.width)x\(.height)@\(.refresh / 1000)Hz"')"
settings_from="$(now_ms)"
ipc output "$last" mode "$other" scale 1.25
ipc output '*' bg '#204060' solid_color
ipc gaps inner all set 7
sleep 2
echo "$settings_from $(now_ms)" >>"$OUT/expected-dark.txt"
want="$(output_json)"
say "$last set to $want"
check "settings: the mode and scale changed" "[[ '$want' != '$was' ]] && jq -e '.scale == 1.25' <<<'$want' >/dev/null"
for how in kill switch; do
    old="$POISE"
    t="$(now_ms)"
    if [[ "$how" == kill ]]; then
        kill -9 "$POISE"
    else
        timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch >"$OUT/settings-switch.json" || fail "the switch answered"
    fi
    POISE="$(wait_ready "$old")"
    echo "settings-$how $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover "settings-$how"
    check "settings-$how: mode, scale and place are kept" "[[ '$(output_json)' == '$want' ]]"
    check "settings-$how: wallpaper and gaps are kept" \
        "jq -e '.set_at_runtime | .wallpaper == [\"#204060\", \"solid_color\"] and .inner_gap == 7' $OUT/dump-settings-$how.json >/dev/null"
done

# 8. An output powered off stays off through a kill.
if ((${#NAMES[@]} > 1)); then
    last="${NAMES[-1]}"
    power_from="$(now_ms)"
    ipc output "$last" power off
    sleep 1
    t="$(now_ms)"
    kill -9 "$POISE"
    POISE="$(wait_ready "$POISE")"
    echo "kill-power-off $t $(now_ms)" >>"$OUT/events.txt"
    sleep 1.5
    check "a powered-off output stays off after a kill" \
        "timeout 5 $CTL -s $IPC_SOCK -r -t get_outputs | jq -e --arg n $last '.[] | select(.name == \$n) | .power == false' >/dev/null &&
         dump | jq -e --arg n $last '.backend.gpus[0] as \$g | \$g.outputs[] | select(.name == \$n) | .lit == false' >/dev/null"
    ipc output "$last" power on
    sleep 1
    echo "$power_from $(now_ms)" >>"$OUT/expected-dark.txt"
fi

# 8b. A switch while every output is dark and its buffers are freed (10 s): the next Poise keeps them
# dark, and lights them when asked.
dark_from="$(now_ms)"
ipc output '*' power off
sleep 12
timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch >"$OUT/dark-switch.json" || fail "the switch in the dark answered"
POISE="$(wait_ready "$POISE")"
echo "switch-dark $dark_from $(now_ms)" >>"$OUT/events.txt"
sleep 1
check "a switch in the dark keeps the outputs dark" "dump | jq -e '$outputs | all(.lit == false)' >/dev/null"
ipc output '*' power on
sleep 1.5
echo "$dark_from $(now_ms)" >>"$OUT/expected-dark.txt"
check "they light after a switch in the dark" "dump | jq -e '$outputs | all(.lit)' >/dev/null"

# 9. Lock. A pending lock (asked for while Poise is stopped) and a kill: the host takes the planes
# off, the next Poise starts locked and draws. Then a confirmed lock with a kill and with a switch.
SWAYLOCK="$(command -v swaylock || true)"
[[ -z "$SWAYLOCK" ]] && SWAYLOCK="$(cd "$ROOT" && timeout 120 nix build --no-link --print-out-paths --inputs-from . nixpkgs#swaylock 2>/dev/null || true)/bin/swaylock"
if [[ -x "$SWAYLOCK" ]]; then
    # The lock client talks to a running Poise (one that is stopped cannot hand out the globals),
    # and Poise is killed the moment the host sees the request. Poise may still show the lock
    # before the kill lands (some 50 ms), so the host's own record decides which case it was: the
    # lock it gave the next Poise. A lock that was shown first is right too; then try again, until
    # a kill comes while the lock is pending.
    lock=none
    for try in $(seq 1 10); do
        before="$(wc -l <"$OUT/host.log")"
        env -u LD_LIBRARY_PATH WAYLAND_DISPLAY="$WAYLAND_NAME" "$SWAYLOCK" -c 336699 >>"$OUT/swaylock.log" 2>&1 &
        LOCKER=$!
        PIDS+=("$LOCKER")
        seen=no
        for _ in $(seq 1 1000); do
            # No other program between the answer and the kill: each takes some of those 50 ms.
            [[ "$(status)" =~ \"lock\":\ *\"(pending|locked)\" ]] && { seen="${BASH_REMATCH[1]}"; break; }
            sleep 0.005
        done
        t="${EPOCHREALTIME/[.,]/}"
        kill -9 "$POISE"
        t="${t:0:13}"
        POISE="$(wait_ready "$POISE")"
        ready="$(now_ms)"
        tail -n "+$((before + 1))" "$OUT/host.log" | sed 's/\x1b\[[0-9;]*m//g' >"$OUT/lock-try.log"
        lock="$(sed -n 's/.*joined poise-host.* lock=\([A-Za-z]*\).*/\1/p' "$OUT/lock-try.log" | tail -n 1)"
        lock="${lock,,}"
        say "try $try: killed Poise with the lock $seen; the host had it ${lock:-unknown}"
        echo "kill-lock-${lock:-unknown} $t $ready" >>"$OUT/events.txt"
        [[ "$lock" == locked ]] || break
        grep -q 'confirmed locked' "$OUT/lock-try.log" || { fail "the host has a lock only once Poise showed it"; break; }
        ((try < 10)) || break
        # Unlock (swaylock does so on SIGUSR1) and try again.
        sleep 1
        kill -USR1 "$LOCKER"
        for _ in $(seq 1 100); do
            [[ "$(status | jq -r .lock)" == unlocked ]] && break
            sleep 0.05
        done
        sleep 1
    done
    check "a kill came while the lock was pending" "[[ $lock == pending ]]"
    check "the host took the planes off for the pending lock" "grep -q 'lock pending at the end of Poise: [1-9]' $OUT/lock-try.log"
    sleep 2
    check "the next Poise starts locked and presents" \
        "status | jq -e '.locked == true' >/dev/null && dump | jq -e '$outputs | all(.stats.frames_presented > 0)' >/dev/null"
    t="$(now_ms)"
    kill -9 "$POISE"
    POISE="$(wait_ready "$POISE")"
    echo "kill-locked $t $(now_ms)" >>"$OUT/events.txt"
    sleep 1
    check "after a kill while locked it is still locked" "status | jq -e '.locked == true' >/dev/null"
    check "the lock client is still alive" "kill -0 $LOCKER"
    if [[ -n "$FROM" ]]; then
        say "skip the switch while locked: the older host may refuse it"
    else
        old="$POISE"
        t="$(now_ms)"
        timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch >"$OUT/locked-switch.json" || fail "the switch while locked answered"
        POISE="$(wait_ready "$old")"
        echo "switch-locked $t $(now_ms)" >>"$OUT/events.txt"
        sleep 1
        check "after a switch while locked it is still locked" "status | jq -e '.lock == \"locked\"' >/dev/null"
        check "the lock client is alive after the switch" "kill -0 $LOCKER"
    fi
else
    say "skip lock: no swaylock"
fi

# 9b. A window that goes straight to the screen: the card shows the app's own buffer when Poise is
# killed, switched, or falls back. A host of its own, with a probation, so that a new build that
# crashes gives way to the old one, as in a login session.
end_from="$(now_ms)"
kill -TERM "$HOST_PID" 2>/dev/null || true
for _ in $(seq 1 100); do kill -0 "$HOST_PID" 2>/dev/null || break; sleep 0.1; done
[[ -n "${LOCKER:-}" ]] && { kill -KILL "$LOCKER" 2>/dev/null || true; }
rm -f "$SOCKET" "$ADMIN" "$IPC_SOCK" "$AI_SOCK"
HOST="$T/poise-host"
PROBATION=6
setsid timeout --kill-after=10 "$LIMIT" "$HOST" --seat --allow-device "$CARD" --udev-seat "$SEAT" \
    --probation "$PROBATION" --socket "$SOCKET" -- "$BIN" --drm --seat "$SEAT" --drm-device "$CARD" --no-libinput --no-startup \
    --config "$CONFIG" --ipc-socket "$IPC_SOCK" --ai-socket "$AI_SOCK" "${EXTRA[@]}" \
    >"$OUT/host-direct.log" 2>&1 </dev/null &
HOST_PID=$!
PIDS+=("$HOST_PID")
POISE="$(wait_ready none)"
mkfifo "$RUNTIME/scanout.in"
WAYLAND_DISPLAY="$WAYLAND_NAME" timeout 300 "$T/scanout-window" "$CARD" <"$RUNTIME/scanout.in" >"$OUT/scanout.log" 2>&1 &
APPS=($!)
PIDS+=($!)
exec 9>"$RUNTIME/scanout.in"
echo solid >&9
for _ in $(seq 1 60); do (($(windows) >= 1)) && break; sleep 0.5; done
WINDOWS=1
direct_frames() { dump | jq "[$outputs[].stats.direct_scanout_frames] | add"; }
goes_direct() { # goes_direct <label>: at least 10 more frames of the window in a second, within 10 s
    local was now
    for _ in $(seq 1 10); do
        was="$(direct_frames || echo 0)"
        sleep 1
        now="$(direct_frames || echo 0)"
        ((now - was >= 10)) && { ok "$1: the window goes straight to the screen"; return; }
    done
    dump >"$OUT/dump-not-direct.json" || true
    fail "$1: the window goes straight to the screen"
}
goes_direct "direct"
echo "$end_from $(now_ms)" >>"$OUT/expected-dark.txt"
for i in 1 2 3; do
    sleep "$PROBATION" # a kill sooner counts as a failed start
    t="$(now_ms)"
    kill -9 "$POISE"
    POISE="$(wait_ready "$POISE")"
    echo "direct-kill-$i $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover "direct-kill-$i"
    goes_direct "direct-kill-$i"
done
sleep "$PROBATION"
for how in switch crash; do
    old="$POISE"
    t="$(now_ms)"
    timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch >"$OUT/direct-$how.json" 2>"$OUT/direct-$how.log" &
    CTL_PID=$!
    POISE="$(wait_ready "$old")"
    echo "direct-$how $t $(now_ms)" >>"$OUT/events.txt"
    if [[ "$how" == switch ]]; then
        after_takeover "direct-$how"
        goes_direct "direct-$how"
        wait "$CTL_PID" || true
        check "direct-switch: the new build stays" "jq -e '.ok == true' $OUT/direct-$how.json >/dev/null"
        continue
    fi
    # The new build crashes as soon as the window is on the screen again.
    for _ in $(seq 1 100); do (($(direct_frames || echo 0) > 0)) && break; sleep 0.05; done
    check "direct-crash: the window was on the screen before the crash" "(($(direct_frames || echo 0) > 0))"
    t="$(now_ms)"
    kill -SEGV "$POISE"
    POISE="$(wait_ready "$POISE")"
    echo "direct-fallback $t $(now_ms)" >>"$OUT/events.txt"
    after_takeover "direct-fallback"
    goes_direct "direct-fallback"
    wait "$CTL_PID" || true
    check "direct-crash: the old build came back" "jq -e '.ok == false and .fell_back == true' $OUT/direct-$how.json >/dev/null"
done
sleep "$PROBATION"
# A build that takes the config, so the host lets the old one go, and then ends before it draws.
printf '#!/bin/sh\ncase "$*" in *--check-config*) exec "%s" "$@" ;; esac\nexit 1\n' "$BIN" >"$RUNTIME/no-start"
chmod +x "$RUNTIME/no-start"
old="$POISE"
t="$(now_ms)"
timeout 60 "$HOST" --admin-socket "$ADMIN" ctl switch -- "$RUNTIME/no-start" --config "$CONFIG" >"$OUT/direct-no-start.json" 2>"$OUT/direct-no-start.log" || true
POISE="$(wait_ready "$old")"
echo "direct-no-start $t $(now_ms)" >>"$OUT/events.txt"
after_takeover "direct-no-start"
goes_direct "direct-no-start"
check "direct-no-start: the old build came back" "jq -e '.fell_back == true' $OUT/direct-no-start.json >/dev/null"

# A live share of the screen begins and ends over it: the share has the window, or not when it is
# private, the screen goes on meanwhile, and the window is direct again afterwards.
SHARED="$(dump | jq -r "$outputs | map(select(.last_direct_scanout))[0].name // empty")"
frames_of() { dump | jq --arg n "$SHARED" "$outputs[] | select(.name == \$n) | .stats.frames_presented"; }
middle() { # middle <picture>: whether its middle pixel is the window's green
    python3 - "$1" <<'EOF2'
import struct, sys
try:
    d = open(sys.argv[1], "rb").read()
    w, h = struct.unpack("=II", d[:8])
    r, g, b, _ = d[8 + 4 * (h // 2 * w + w // 2):][:4]
    print("window" if g > 150 and r < 100 and b < 100 else "covered")
except (OSError, struct.error, ValueError) as e:
    print("no picture:", e)
EOF2
}
share() { # share <label> <what the last picture must show>
    local before after
    rm -f "$OUT/share.rgba"
    before="$(frames_of)"
    for _ in $(seq 1 20); do echo "session $OUT/share.rgba"; sleep 0.1; done |
        timeout 60 "$T/picture-taker" "$WAYLAND_NAME" >"$OUT/$1.log" 2>&1 || true
    after="$(frames_of)"
    say "     $1: $(grep -c '^ok' "$OUT/$1.log" || true) of 20 pictures, $((after - before)) frames on the screen"
    check "$1: every picture came" "(($(grep -c '^ok' "$OUT/$1.log" || true) == 20))"
    check "$1: the screen went on meanwhile" "((after - before >= 20))"
    check "$1: the share shows '$2'" "[[ '$(middle "$OUT/share.rgba")' == '$2' ]]"
    goes_direct "after $1"
}
share share-1 window
ipc '[app_id="scanout"] poise_private on'
share share-private covered
ipc '[app_id="scanout"] poise_private off'
dump >"$OUT/dump-direct.json"
check "no missing texture, flip timeout or present error with the direct window" \
    "jq -e '$outputs | all(.stats.missing_textures == 0 and .stats.flip_timeouts == 0 and .stats.present_errors == 0)' $OUT/dump-direct.json >/dev/null"
exec 9>&-

# 10. What the card showed: dark moments and the freeze per event, from kms.jsonl.
sleep 0.5
python3 - "$OUT/kms.jsonl" "$OUT/events.txt" "$OUT/expected-dark.txt" "$OUT/inactive.txt" >"$OUT/freeze.txt" <<'EOF'
import json, sys
samples = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
events = [l.split() for l in open(sys.argv[2]).read().splitlines()[1:]]
expected = [tuple(map(int, l.split())) for l in open(sys.argv[3]) if l.strip()]
def meant(t):
    return any(a <= t <= b for a, b in expected)
# CRTCs that went inactive when nothing asked for it.
with open(sys.argv[4], "w") as out:
    for s in samples:
        if "active" in s and not s["active"] and not meant(s["t_ms"]):
            print(json.dumps(s), file=out)
primary = {}  # plane -> (crtc, fb)
active = {}
dark = []  # (t, what)
changes = []  # (t, plane, fb)
for s in samples:
    if "plane" in s:
        if s["type"] != "primary":
            continue
        primary[s["plane"]] = (s["crtc"], s["fb"])
        changes.append((s["t_ms"], s["plane"], s["fb"]))
        if s["fb"] is None and s["crtc"] is None and any(active.values()):
            dark.append((s["t_ms"], f"primary plane {s['plane']} off"))
    else:
        if active.get(s["crtc"]) and not s["active"]:
            dark.append((s["t_ms"], f"CRTC {s['crtc']} inactive"))
        active[s["crtc"]] = s["active"]
print("event               freeze_ms  ready_ms  dark")
for n, (what, t_kill, t_ready) in enumerate(events):
    t_kill, t_ready = int(t_kill), int(t_ready)
    later = [c for c in changes if c[0] > t_kill and c[2] is not None]
    freeze = later[0][0] - t_kill if later else -1
    # Up to 3 s after it is ready, but not into the next event.
    end = t_ready + 3000
    if n + 1 < len(events):
        end = min(end, int(events[n + 1][1]))
    window = [d for d in dark if t_kill <= d[0] < end and not meant(d[0])]
    print(f"{what:18} {freeze:9} {t_ready - t_kill:9}  {len(window)}")
EOF
cat "$OUT/freeze.txt"
# shellcheck disable=SC2034 # read by check through eval
dark_unexpected="$(awk 'NR > 1 && $1 != "kill-lock-pending" && $4 > 0' "$OUT/freeze.txt" | wc -l)"
check "the screen never went dark at a kill or switch (except a pending lock)" "((dark_unexpected == 0))"
if grep -q '^kill-lock-pending' "$OUT/freeze.txt"; then
    check "the screen went dark for the pending lock" "awk '\$1 == \"kill-lock-pending\" && \$4 > 0' $OUT/freeze.txt | grep -q ."
fi
check "the CRTCs never went inactive unasked (no modeset)" "[[ ! -s $OUT/inactive.txt ]]"

# 11. The end of Poise itself, also at the switches above. The first Poise may be an older build.
kill -TERM "$HOST_PID" 2>/dev/null || true
for _ in $(seq 1 100); do kill -0 "$HOST_PID" 2>/dev/null || break; sleep 0.1; done
check "Poise never crashed by itself, also not while it ended" \
    "! awk '/^poise-host: started/ { n++ } n > 1' $OUT/host.log | grep -aE 'fatal signal|panicked' &&
     ! grep -a panicked $OUT/host-direct.log"

say "output in $OUT"
((FAILS == 0)) && say "PASS" || die "$FAILS checks failed"
