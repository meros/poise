#!/usr/bin/env bash
# Poise in a window of the current session, drawn with Vulkan, with a terminal in it. The session
# around it does not change. Close the window to end it.
#
#   dev/try-vulkan.sh [poise args...]     e.g. dev/try-vulkan.sh --renderer gles to compare
#
# Uses target/release if it is there, else target/debug, or POISE_BIN. Run it in `nix develop`.
set -euo pipefail

ROOT="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/.." && pwd)"
BIN="${POISE_BIN:-$ROOT/target/release/poise}"
[[ -x "$BIN" ]] || BIN="$ROOT/target/debug/poise"
[[ -x "$BIN" ]] || { echo "try-vulkan: build it first: cargo build --release --bin poise" >&2; exit 1; }
[[ -n "${WAYLAND_DISPLAY:-}" ]] || { echo "try-vulkan: run this inside a Wayland session" >&2; exit 1; }
# The isolated session has its own runtime directory, so the parent's socket goes by its path.
parent="$WAYLAND_DISPLAY"
[[ "$parent" == /* ]] || parent="${XDG_RUNTIME_DIR:?}/$parent"
export POISE_SYSTEMD_SESSION=0 POISE_LOG_JOURNAL=0
exec "$ROOT/dev/isolated-session.sh" env WAYLAND_DISPLAY="$parent" \
    "$BIN" --nested --no-startup --renderer vulkan --exec alacritty "$@"
