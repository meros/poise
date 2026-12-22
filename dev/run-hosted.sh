#!/usr/bin/env bash
# Live switch, phase 1 (docs/LIVE_SWITCH.md): Poise nested in the current Wayland session, under
# poise-host, so apps stay open when Poise is killed or replaced. It runs in a desktop of its own
# (dev/isolated-session.sh), so its swaypplet does not meet the real one.
#
#   dev/run-hosted.sh [poise args...]          e.g. dev/run-hosted.sh --exec alacritty
#
# Inside, `poise-host ctl status|switch|back` talks to the host. Uses target/release (build it
# with `cargo build --release -p poise-compositor -p poise-host`), or POISE_BIN_DIR.
set -euo pipefail

ROOT="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/.." && pwd)"
BIN="${POISE_BIN_DIR:-$ROOT/target/release}"
for program in poise poise-host; do
    if [[ ! -x "$BIN/$program" ]]; then
        echo "run-hosted: no $BIN/$program; cargo build --release -p poise-compositor -p poise-host" >&2
        exit 1
    fi
done
if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
    echo "run-hosted: run this inside a Wayland session" >&2
    exit 1
fi
# The isolated session has its own runtime directory, so the parent's socket goes by its path.
parent="$WAYLAND_DISPLAY"
[[ "$parent" == /* ]] || parent="${XDG_RUNTIME_DIR:?}/$parent"

export PATH="$BIN:$PATH"
exec "$ROOT/dev/isolated-session.sh" env WAYLAND_DISPLAY="$parent" \
    "$BIN/poise-host" -- "$BIN/poise" --nested "$@"
