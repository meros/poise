#!/usr/bin/env bash
# The desktop inside a trial Poise: elephant (the launcher's search) and swaypplet (bar, launcher,
# notifications, OSD), then the command given. Poise runs this once it is ready:
#
#   dev/isolated-session.sh poise ... --exec "dev/trial-desktop.sh alacritty"
#
# Only for dev/isolated-session.sh. It does not start the idle manager, the locker or the polkit
# agent: those act on the whole login, which belongs to the other desktop.
set -uo pipefail

if [[ "${XDG_RUNTIME_DIR:-}" != */poise-session.* ]]; then
    echo "trial-desktop: run this through dev/isolated-session.sh, or it takes over the real session's swaypplet" >&2
    exit 2
fi

log() { echo "trial-desktop: $*"; }

# D-Bus services (portals, the keyring prompt) open their windows in this Poise.
vars=(WAYLAND_DISPLAY SWAYSOCK XDG_CURRENT_DESKTOP XDG_SESSION_TYPE)
[[ -n "${DISPLAY:-}" ]] && vars+=(DISPLAY)
dbus-update-activation-environment "${vars[@]}" || log "could not give the bus this display"

# The Poise that ran this script; its `sh -c` may still be in between.
poise_pid=$PPID
if [[ "$(cat "/proc/$poise_pid/comm" 2>/dev/null)" == *sh ]]; then
    poise_pid="$(ps -o ppid= -p "$poise_pid" | tr -d ' ')"
fi
# Under poise-host (live switch) a Poise may die and be replaced while the apps stay: follow the
# host, which lives as long as the session.
host_pid="$(ps -o ppid= -p "$poise_pid" 2>/dev/null | tr -d ' ')"
if [[ -n "$host_pid" && "$(cat "/proc/$host_pid/comm" 2>/dev/null)" == poise-host ]]; then
    poise_pid=$host_pid
fi
alive() { kill -0 "$poise_pid" 2>/dev/null; }

# Restart a crashed program, as systemd does in the real session, and stop it with Poise
# (elephant has no window, so it would not notice).
keep() {
    local name="$1" fails=0 started status pid
    shift
    while (( fails < 5 )); do
        started=$SECONDS
        "$@" &
        pid=$!
        while alive && kill -0 "$pid" 2>/dev/null; do sleep 1; done
        if ! alive; then
            kill "$pid" 2>/dev/null
            return 0
        fi
        wait "$pid"
        status=$?
        (( SECONDS - started > 30 )) && fails=0
        fails=$((fails + 1))
        log "$name exited with status $status, starting it again"
        sleep 1
    done
    log "$name keeps exiting, giving up"
}

# elephant starts the apps picked in the launcher, so the one from the other desktop would open
# them over there. Its clipboard provider is off: two of them overwrite one history file.
if command -v elephant >/dev/null; then
    conf="$XDG_RUNTIME_DIR/elephant-config"
    mkdir -p "$conf"
    {
        echo 'ignored_providers = ["clipboard"]'
        grep -v '^ignored_providers' "${XDG_CONFIG_HOME:-$HOME/.config}/elephant/elephant.toml" 2>/dev/null
    } >"$conf/elephant.toml"
    providers="${XDG_CONFIG_HOME:-$HOME/.config}/elephant/providers"
    [[ -d "$providers" ]] && ln -sfn "$providers" "$conf/providers"
    keep elephant elephant --config "$conf" &
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The panel's own PATH gets trial-panel-bin (read-only systemctl, dry-run systemd-run) and
# trial-bin (loginctl lock-session -> swaypplet lock on this Poise), instead of
# SWAYPPLET_DRY_SESSION=1. That way Log out (`swaymsg exit`) and Lock work on the trial Poise,
# while Suspend/Restart/Shut down and user-unit controls (No Sleep, video wallpaper, updates)
# still do not touch the host or the real desktop's systemd user manager.
if command -v swaypplet >/dev/null; then
    # The tools the panel calls (brightnessctl, playerctl, ...), as its user unit has them.
    unit_path="$(systemctl --user show swaypplet.service -p Environment --value 2>/dev/null |
        tr ' ' '\n' | sed -n 's/^PATH=//p' | head -n1)"
    PATH="$here/trial-panel-bin:$here/trial-bin:$PATH${unit_path:+:$unit_path}" \
        RUST_LOG="${SWAYPPLET_LOG:-warn}" keep swaypplet swaypplet &
else
    log "swaypplet is not installed, so there is no bar or launcher"
fi

if (( $# > 0 )); then
    "$@" &
fi
wait
