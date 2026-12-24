# shellcheck shell=bash disable=SC2034
# Shared by the scripts here; source it. They run as root from a Fyr Run card (pkexec), so
# every tool is found by path, not by root's PATH, and the session is the owner's (uid 1000).
U=${POISE_USER:-$(id -un 1000)}
UID_=$(id -u "$U")
RT=/run/user/$UID_
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
OUT_ROOT=${POISE_PERF_OUT:-/tmp/poise-perf}

tool() {  # $1 = name: the owner's profile, then the system, then PATH
    local p
    for p in "/home/$U/.nix-profile/bin/$1" "/etc/profiles/per-user/$U/bin/$1" \
        "/run/current-system/sw/bin/$1"; do
        [ -x "$p" ] && { echo "$p"; return; }
    done
    command -v "$1" || { echo "missing tool: $1" >&2; return 1; }
}
PY=$(tool python3)
CTL=$(tool poisectl)
RUNUSER=$(tool runuser)

as_user() {
    if [ "$(id -u)" = "$UID_" ]; then
        env XDG_RUNTIME_DIR="$RT" WAYLAND_DISPLAY=wayland-1 "$@"
    else
        "$RUNUSER" -u "$U" -- env XDG_RUNTIME_DIR="$RT" WAYLAND_DISPLAY=wayland-1 "$@"
    fi
}

# The session's Poise: the uid's `/bin/poise --drm` whose IPC socket exists (its own, or its
# poise-host parent's), and exactly one. Sets POISE_PID and SOCK.
find_poise() {
    local p pp cands=() socks=()
    for p in $(pgrep -u "$UID_" -f '/bin/poise --drm' || true); do
        # poise-host's own arguments name the poise it starts: only the poise binary itself.
        [[ "$(readlink "/proc/$p/exe" 2>/dev/null)" =~ /bin/\.?poise(-wrapped)?$ ]] || continue
        pp=$(ps -o ppid= -p "$p" | tr -d ' ')
        for s in "$RT/sway-ipc.$UID_.$p.sock" "$RT/sway-ipc.$UID_.$pp.sock"; do
            if [ -S "$s" ]; then cands+=("$p"); socks+=("$s"); break; fi
        done
    done
    if [ "${#cands[@]}" -ne 1 ]; then
        echo "need exactly one session poise, found ${#cands[@]}: ${cands[*]:-none}" >&2
        return 1
    fi
    POISE_PID=${cands[0]}
    SOCK=${socks[0]}
}
ctl() { as_user "$CTL" -s "$SOCK" "$@"; }
# What `output $1 adaptive_sync` is set to: off, fullscreen or on. Sway's `adaptive_sync_status`
# only says whether the rate varies now, which `fullscreen` (the default) mostly answers with no.
vrr_setting() {
    ctl debug dump | "$PY" -c '
import json, sys
outs = [o for g in json.load(sys.stdin)["backend"]["gpus"] for o in g["outputs"]]
setting = next(o["adaptive_sync"] for o in outs if o["name"] == sys.argv[1])
if setting not in ("off", "fullscreen", "on"):
    sys.exit(f"unknown adaptive_sync setting: {setting}")
print(setting)' "$1"
}
# Set `output $1 adaptive_sync` back to $2 and read it again, since a command that Poise refuses
# does not fail here.
restore_vrr() {
    local now i
    for i in 1 2 3 4 5; do
        ctl "output $1 adaptive_sync $2" > /dev/null || true
        now=$(vrr_setting "$1" 2>/dev/null) || now=unknown
        if [ "$now" = "$2" ]; then echo "$1 adaptive_sync back to $2"; return; fi
        sleep 0.2
    done
    echo "WARNING: $1 adaptive_sync is $now, it was $2. Put it back with:" >&2
    echo "  poisectl 'output $1 adaptive_sync $2'" >&2
    return 1
}
# Run $1 once when the script ends, also after Ctrl-C, a kill or an error. Another Ctrl-C does
# not cut it short, and what fails in it does not skip the rest.
restore_at_exit() {
    # shellcheck disable=SC2064 # the name, now
    trap "trap '' INT TERM HUP; set +e; $1" EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
}
locked() { [[ "$(ctl debug dump)" == *'"session_locked": true'* ]]; }

# present-watch from this checkout's release build (cargo build --release -p poise-harness
# --bin present-watch), or POISE_PRESENT_WATCH.
present_watch() {
    local pw=${POISE_PRESENT_WATCH:-$HERE/../../target/release/present-watch}
    [ -x "$pw" ] || { echo "build present-watch first: cargo build --release -p poise-harness --bin present-watch" >&2; return 1; }
    echo "$pw"
}

outdir() {  # $1 = name: a fresh folder the owner can read
    local d
    d=$OUT_ROOT/$1-$(date +%m%d-%H%M)
    mkdir -p "$d"
    chown "$U" "$OUT_ROOT" "$d" 2>/dev/null || true
    echo "$d"
}
