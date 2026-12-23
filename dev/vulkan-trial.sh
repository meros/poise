#!/usr/bin/env bash
# Vulkan on the real screens for a minute, in the running login session, with a sure way back to GLES.
#
#   dev/vulkan-trial.sh                 start; needs a login under poise-host, and an unlocked screen
#   dev/vulkan-trial.sh --stop          back to GLES now
#
# The host restarts the installed Poise with `--renderer vulkan`; every app stays open. A bar at the top
# has a button that keeps Vulkan until the next login. Without a press on it GLES comes back after
# TRIAL_SECONDS (60), and at once when Vulkan fails, a frame cannot be shown or Poise stops answering.
# The host itself goes back when the new Poise crashes, hangs or does not start.
#
# The way back does not depend on this terminal, on Fyr or on the picture: a systemd user unit of its own
# (poise-vulkan-trial) holds the timer. While the screen is locked the host refuses a switch; the unit
# then tries again until it is unlocked. By hand, from any VT: `systemctl --user stop poise-vulkan-trial`.
#
# What happened is in the journal (`journalctl --user -u poise-vulkan-trial`) and in $TRIAL_DIR, with the
# debug dump from before, during and after.
set -euo pipefail

UNIT="${TRIAL_UNIT:-poise-vulkan-trial}"
SECONDS_ON="${TRIAL_SECONDS:-60}"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"
PATH="$PATH:$HOME/.nix-profile/bin:/etc/profiles/per-user/$(id -un)/bin:/run/current-system/sw/bin"
export PATH
DIR="${TRIAL_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/poise/vulkan-trial}"
KEEP="$DIR/keep"

say() { echo "vulkan-trial: $*"; }
die() { say "$*. Nothing was changed."; exit 1; }
# ADMIN and SOCK are the host's admin socket and the sway IPC socket, WD the Wayland socket.
ctl() { timeout "${T:-10}" poise-host --admin-socket "$ADMIN" ctl "$@"; }
status() { ctl status 2>/dev/null || echo '{}'; }
dump() { timeout 5 poisectl -s "$SOCK" debug dump; }
on_vulkan() { status | jq -e '(.command // []) | index("vulkan") != null' >/dev/null; }

find_session() {
    if [[ -z "${ADMIN:-}" ]]; then
        WD="${WAYLAND_DISPLAY:-$(systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')}"
        [[ -n "$WD" ]] || die "No Wayland session found"
        [[ "$WD" == /* ]] || WD="$XDG_RUNTIME_DIR/$WD"
        ADMIN="$WD.host"
    fi
    [[ -S "$ADMIN" ]] || die "Poise does not run under poise-host here ($ADMIN)"
    SOCK="${SOCK:-$XDG_RUNTIME_DIR/sway-ipc.$(id -u).$(status | jq -r .host_pid).sock}"
    [[ -S "$SOCK" ]] || die "No IPC socket $SOCK"
}

# ---- In the unit ---------------------------------------------------------------------------------

go_back() { # go_back <why>
    trap '' TERM INT HUP
    trap - EXIT
    set +e
    say "back to GLES: $1"
    local gone=0 last="" answer
    # The host may have gone back by itself after a crash or a hang.
    while on_vulkan || ! status | jq -e '.ready == true' >/dev/null; do
        # A log-out ends the host and takes its socket away.
        if ctl status >/dev/null 2>&1; then gone=0; else gone=$((gone + 1)); fi
        if [[ ! -S "$ADMIN" ]] || ((gone >= 30)); then
            say "the session is over"
            return
        fi
        if on_vulkan; then
            answer="$(T=40 ctl switch -- "${GIVEN[@]}" 2>&1 | jq -r '.error // empty' 2>/dev/null || true)"
            if [[ -n "$answer" && "$answer" != "$last" ]]; then
                say "not yet: $answer"
                last="$answer"
            fi
        fi
        sleep 1
    done
    sleep 1
    dump >"$DIR/after.json" || true
    say "GLES draws again: $(jq -c .backend.renderer "$DIR/after.json" 2>/dev/null || true)"
}

guard() {
    mapfile -t GIVEN < <(jq -r '.given[]' "$DIR/before-status.json")
    ((${#GIVEN[@]} > 0)) || die "The host does not say how it started Poise"
    trap 'go_back "stopped by hand"; exit 0' TERM INT HUP
    # Whatever else ends this script, GLES comes back.
    trap 'go_back "the trial script failed"' EXIT
    local answer
    say "switching to: ${GIVEN[*]} --renderer vulkan"
    answer="$(T=60 ctl switch -- "${GIVEN[@]}" --renderer vulkan 2>&1 || true)"
    if ! jq -e '.ok == true' <<<"$answer" >/dev/null 2>&1; then
        say "the switch failed: $answer"
        go_back "the switch failed"
        exit 1
    fi
    say "the screens stood still for $(jq -r .freeze_ms <<<"$answer") ms"
    sleep 1
    dump >"$DIR/during.json" || true
    if ! jq -e '.backend.renderer.active == "vulkan"' "$DIR/during.json" >/dev/null; then
        go_back "Vulkan does not draw: $(jq -r '.backend.renderer.why_not // "no reason given"' "$DIR/during.json" 2>/dev/null)"
        exit 1
    fi
    local pid now
    pid="$(status | jq -r .poise_pid)"
    say "Vulkan draws on $(jq -r .backend.renderer.device "$DIR/during.json")"
    # The bar is a layer over everything on the focused screen. Its button only leaves a file.
    if command -v swaynag >/dev/null; then
        WAYLAND_DISPLAY="$WD" SWAYSOCK="$SOCK" timeout "$SECONDS_ON" swaynag -y overlay -t warning \
            -m "Vulkan draws this screen. GLES comes back in $SECONDS_ON s." \
            -Z "Keep Vulkan until the next login" "touch '$KEEP'" >/dev/null 2>&1 &
    fi
    local end=$((SECONDS + SECONDS_ON)) silent=0 bad
    while ((SECONDS < end)); do
        sleep 1
        if ! on_vulkan; then
            go_back "the host replaced the Poise that drew with Vulkan"
            exit 1
        fi
        now="$(status | jq -r '.poise_pid // empty')"
        if [[ -n "$now" && "$now" != "$pid" ]]; then
            go_back "Poise crashed and was started again"
            exit 1
        fi
        if dump >"$DIR/now.json" 2>/dev/null; then
            silent=0
            mv "$DIR/now.json" "$DIR/during.json"
            bad="$(jq -r '[(if .backend.renderer.active != "vulkan" or .backend.state.vulkan_failures > 0
                    then "Vulkan failed: \(.backend.renderer.why_not // "it was started again")" else empty end),
                ((.backend.gpus // [])[].outputs[] | select(.stats.present_errors > 2 or .stats.flip_timeouts > 0)
                    | "\(.name) could not show a frame")] | join("; ")' "$DIR/during.json")"
            if [[ -n "$bad" ]]; then
                go_back "$bad"
                exit 1
            fi
        else
            silent=$((silent + 1))
            if ((silent >= 3)); then
                go_back "Poise does not answer"
                exit 1
            fi
        fi
        if [[ -e "$KEEP" ]]; then
            trap - EXIT
            say "kept until the next login; back by hand: poise-host ctl back"
            exit 0
        fi
    done
    go_back "nobody pressed Keep in $SECONDS_ON s"
}

# ---- From the owner ------------------------------------------------------------------------------

case "${1:-}" in
    --guard)
        find_session
        guard
        exit 0
        ;;
    --stop)
        systemctl --user stop "$UNIT" 2>/dev/null || true
        find_session
        if on_vulkan; then
            mapfile -t GIVEN < <(jq -r '.given[]' "$DIR/before-status.json")
            go_back "asked for"
        fi
        exit 0
        ;;
    "") ;;
    *) echo "usage: ${0##*/} [--stop]" >&2; exit 2 ;;
esac

for tool in jq poisectl poise-host systemd-run; do
    command -v "$tool" >/dev/null || die "$tool is missing"
done
find_session
on_vulkan && die "Vulkan already draws"
systemctl --user is-active --quiet "$UNIT" && die "A trial is already running"
mkdir -p "$DIR"
rm -f "$DIR"/*.json "$KEEP"
status >"$DIR/before-status.json"
jq -e '.ready == true and .switching == false' "$DIR/before-status.json" >/dev/null || die "Poise is not ready"
jq -e '.locked == false' "$DIR/before-status.json" >/dev/null || die "The screen is locked: unlock it first"
jq -e '.given | index("--renderer") == null' "$DIR/before-status.json" >/dev/null || die "Poise already runs with --renderer"
dump >"$DIR/before.json" || die "Poise does not answer"
jq -e '.backend.renderer != null' "$DIR/before.json" >/dev/null || die "The Poise that runs has no Vulkan yet: upgrade it first"
SCRIPT="$(readlink -f "${BASH_SOURCE[0]}")"
SELF="$DIR/vulkan-trial.sh" # The checkout may change or go away meanwhile.
install -m 755 "$SCRIPT" "$SELF"

SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
# shellcheck disable=SC2153 # SOCK and the others come from find_session
systemd-run --user --quiet --collect --unit "$UNIT" --property=TimeoutStopSec=infinity --property=KillMode=mixed \
    --setenv=PATH="$PATH" --setenv=WAYLAND_DISPLAY="$WD" --setenv=ADMIN="$ADMIN" --setenv=WD="$WD" --setenv=SOCK="$SOCK" \
    --setenv=TRIAL_UNIT="$UNIT" --setenv=TRIAL_DIR="$DIR" --setenv=TRIAL_SECONDS="$SECONDS_ON" bash "$SELF" --guard
say "started; GLES comes back by itself in about $SECONDS_ON s"
# "deactivating" is the way back after a stop.
while [[ "$(systemctl --user is-active "$UNIT")" =~ ^(activating|active|deactivating)$ ]]; do sleep 1; done
journalctl --user -u "$UNIT" -o cat --no-pager --since "$SINCE" 2>/dev/null | grep '^vulkan-trial' || true
