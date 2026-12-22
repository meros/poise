#!/usr/bin/env bash
# Run Poise on bare metal from a spare Linux VT, with a log file, an IPC watchdog and a clean
# fall back to the TTY whatever happens.
#
#   Ctrl+Alt+F3, log in, then:   ~/git/personal/poise/dev/run-tty.sh [poise args...]
#
# Environment:
#   POISE_BIN=<path>       use this binary instead of building (default: cargo build --release)
#   POISE_PROFILE=debug    build/run the debug profile instead of release
#   POISE_LOG=<filter>     log filter (default: info,poise_backend=debug,smithay=warn)
#   WATCHDOG_INTERVAL=5    seconds between IPC pings
#   WATCHDOG_FAILURES=3    consecutive failed pings before Poise is killed
#   RUN_TTY_FORCE=1        skip the "am I on a VT?" check
#   RUN_TTY_SESSION=1      run as the real session: config exec lines + systemd session target
#                          (default: --no-startup and POISE_SYSTEMD_SESSION=0, safe beside sway)
#   POISE_LIBGLVND=<path>  libglvnd store path (default: from the flake's nixpkgs)
#   POISE_HOST=1           run Poise under poise-host, which owns the seat and the screens
#                          (live switch phase 2): a killed Poise keeps its last frame and the
#                          apps; the host's Wayland socket is wayland-poise-host, and
#                          `poise-host --admin-socket $XDG_RUNTIME_DIR/wayland-poise-host.host ctl
#                          status|switch|back|vt N` drives it. No watchdog: the host restarts a
#                          Poise that hangs.
#
# Escape hatches while Poise runs:
#   Ctrl+Alt+Shift+Escape  emergency exit (hard-wired, not while the session is locked)
#   Ctrl+Alt+F<n>          switch VT; log in elsewhere and `pkill -TERM poise`
#   the watchdog           kills Poise when it stops answering IPC for ~15 s
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/poise"
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
INTERVAL="${WATCHDOG_INTERVAL:-5}"
MAX_FAILURES="${WATCHDOG_FAILURES:-3}"
PROFILE="${POISE_PROFILE:-release}"

TTY_NAME="$(tty 2>/dev/null || true)"
if [[ ! "$TTY_NAME" =~ ^/dev/tty[0-9]+$ ]] && [[ "${RUN_TTY_FORCE:-0}" != 1 ]]; then
    echo "run-tty: not on a Linux VT (tty is '${TTY_NAME:-none}')." >&2
    echo "run-tty: switch to a spare VT (Ctrl+Alt+F3), log in, and run this again." >&2
    exit 2
fi

mkdir -p "$STATE_DIR"
STAMP="$(date +%Y%m%d-%H%M%S)"
LOG="$STATE_DIR/run-tty-$STAMP.log"
ln -sfn "$LOG" "$STATE_DIR/run-tty-latest.log"
IPC_SOCK="$RUNTIME_DIR/poise-tty.$$.sock"

HOSTED="${POISE_HOST:-0}"
if [[ -n "${POISE_BIN:-}" ]]; then
    BIN="$POISE_BIN"
    CTL="${POISECTL_BIN:-$(dirname "$BIN")/poisectl}"
    HOST_BIN="${POISE_HOST_BIN:-$(dirname "$BIN")/poise-host}"
else
    echo "run-tty: building poise + poisectl + poise-host ($PROFILE)..."
    if [[ "$PROFILE" == release ]]; then
        (cd "$ROOT" && cargo build --release --bin poise --bin poisectl --bin poise-host)
    else
        (cd "$ROOT" && cargo build --bin poise --bin poisectl --bin poise-host)
    fi
    BIN="$ROOT/target/$PROFILE/poise"
    CTL="$ROOT/target/$PROFILE/poisectl"
    HOST_BIN="$ROOT/target/$PROFILE/poise-host"
fi
if [[ "$HOSTED" == 1 && ! -x "$HOST_BIN" ]]; then
    echo "run-tty: POISE_HOST=1 needs $HOST_BIN (cargo build --release --bin poise-host)" >&2
    exit 1
fi

echo "run-tty: checking config..."
"$BIN" --check-config || { echo "run-tty: fix the config first." >&2; exit 1; }

restore_console() {
    # Belt and braces: Poise restores the VT itself, logind does on session release; this covers
    # a SIGKILLed compositor on a seatd setup too.
    kbd_mode -u 2>/dev/null || true
    stty sane 2>/dev/null || true
    printf '\033c' 2>/dev/null || true
    setterm --cursor on 2>/dev/null || true
}

WATCHDOG_PID=""
POISE_PID=""
cleanup() {
    [[ -n "$WATCHDOG_PID" ]] && kill "$WATCHDOG_PID" 2>/dev/null || true
    if [[ -n "$POISE_PID" ]] && kill -0 "$POISE_PID" 2>/dev/null; then
        kill -TERM "$POISE_PID" 2>/dev/null || true
        sleep 2
        kill -KILL "$POISE_PID" 2>/dev/null || true
    fi
    rm -f "$IPC_SOCK"
    restore_console
}
trap cleanup EXIT

export XDG_SESSION_TYPE=wayland
# Children see XDG_CURRENT_DESKTOP=poise:sway:wlroots (session_env.rs) so xdg-desktop-portal reads
# poise-portals.conf (ScreenCast/Screenshot -> wlr) and sway-aware tools still match; keep the
# session env consistent with that.
export XDG_CURRENT_DESKTOP=poise:sway:wlroots
export POISE_LOG="${POISE_LOG:-info,poise_backend=debug,smithay=warn}"

# GL stack on NixOS. A cargo-built binary dlopens libEGL.so.1, which a TTY login (no dev shell)
# cannot find, and the dev shell's Mesa must not mix with the system's dri_gbm backend (that
# segfaults in GBM/EGL init). Use the system driver like sway does: libglvnd for libEGL.so.1, the
# Mesa EGL vendor, GBM backend and DRI drivers under /run/opengl-driver.
if [[ -d /run/opengl-driver/lib ]]; then
    # Apps Poise launches get the values from before this block.
    source "$ROOT/dev/mark-gl-env.sh"
    GLVND="${POISE_LIBGLVND:-$(cd "$ROOT" && timeout 60 nix eval --raw --inputs-from . nixpkgs#libglvnd.out 2>/dev/null || true)}"
    if [[ -n "$GLVND" && -e "$GLVND/lib/libEGL.so.1" ]]; then
        export LD_LIBRARY_PATH="$GLVND/lib:/run/opengl-driver/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    else
        echo "run-tty: warning: libglvnd not found (set POISE_LIBGLVND); libEGL may fail to load" >&2
        export LD_LIBRARY_PATH="/run/opengl-driver/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    fi
    vendor=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json
    [[ -e "$vendor" ]] && export __EGL_VENDOR_LIBRARY_FILENAMES="$vendor"
    [[ -d /run/opengl-driver/lib/gbm ]] && export GBM_BACKENDS_PATH=/run/opengl-driver/lib/gbm
    [[ -d /run/opengl-driver/lib/dri ]] && export LIBGL_DRIVERS_PATH=/run/opengl-driver/lib/dri
    unset GLVND vendor
fi
unset WAYLAND_DISPLAY DISPLAY

{
    echo "=== run-tty $STAMP on $TTY_NAME, binary $BIN ==="
    "$BIN" --version
    uname -a
} >>"$LOG" 2>&1

# A test run sits beside the real session (sway on VT1): leave the systemd user environment and
# session targets alone, and skip the config's exec lines (a sway config's startup line imports
# WAYLAND_DISPLAY/SWAYSOCK into systemd and starts sway-session.target, which re-points the idle
# daemon and locker at Poise and stops them again on exit). RUN_TTY_SESSION=1 runs it as the
# session instead.
STARTUP_ARGS=(--no-startup)
if [[ "${RUN_TTY_SESSION:-0}" == 1 ]]; then
    STARTUP_ARGS=()
else
    export POISE_SYSTEMD_SESSION=0
fi

echo "run-tty: starting Poise on $TTY_NAME (log: $LOG)"
echo "run-tty: emergency exit = Ctrl+Alt+Shift+Escape"
if [[ "$HOSTED" == 1 ]]; then
    echo "run-tty: under poise-host; ctl: $HOST_BIN --admin-socket $RUNTIME_DIR/wayland-poise-host.host ctl status"
    "$HOST_BIN" --seat --socket wayland-poise-host \
        -- "$BIN" --drm "${STARTUP_ARGS[@]}" --ipc-socket "$IPC_SOCK" "$@" >>"$LOG" 2>&1 &
else
    "$BIN" --drm "${STARTUP_ARGS[@]}" --ipc-socket "$IPC_SOCK" "$@" >>"$LOG" 2>&1 &
fi
POISE_PID=$!

watchdog() {
    local failures=0 waited=0
    # Give startup (GPU init, first modeset) up to 30 s to bind the IPC socket.
    while [[ ! -S "$IPC_SOCK" ]] && (( waited < 30 )); do
        kill -0 "$POISE_PID" 2>/dev/null || return 0
        sleep 1
        waited=$((waited + 1))
    done
    while kill -0 "$POISE_PID" 2>/dev/null; do
        if timeout 3 "$CTL" -s "$IPC_SOCK" ping >/dev/null 2>&1; then
            failures=0
        else
            failures=$((failures + 1))
            echo "[watchdog $(date +%T)] IPC ping failed ($failures/$MAX_FAILURES)" >>"$LOG"
            if (( failures >= MAX_FAILURES )); then
                echo "[watchdog $(date +%T)] Poise is unresponsive; dumping stack and killing it" >>"$LOG"
                # A stack of the wedged main thread, if gdb/eu-stack is around.
                if command -v eu-stack >/dev/null; then
                    eu-stack -p "$POISE_PID" >>"$LOG" 2>&1 || true
                fi
                kill -TERM "$POISE_PID" 2>/dev/null || true
                sleep 5
                kill -KILL "$POISE_PID" 2>/dev/null || true
                return 0
            fi
        fi
        sleep "$INTERVAL"
    done
}
if [[ "$HOSTED" != 1 ]]; then
    watchdog &
    WATCHDOG_PID=$!
fi

set +e
wait "$POISE_PID"
STATUS=$?
set -e
POISE_PID=""

restore_console
echo "=== poise exited with status $STATUS ===" | tee -a "$LOG"
echo "--- last 25 log lines ($LOG) ---"
tail -n 25 "$LOG"
CRASH="$(ls -1t "$STATE_DIR"/crash-*.log 2>/dev/null | head -n1 || true)"
if [[ -n "$CRASH" && "$CRASH" -nt "$STATE_DIR/run-tty-latest.log" ]] || [[ -n "$CRASH" && "$CRASH" -nt "$LOG" ]]; then
    echo "--- crash report: $CRASH ---"
fi
echo "run-tty: collect everything with $ROOT/dev/collect-logs.sh"
exit "$STATUS"
