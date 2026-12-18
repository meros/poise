#!/usr/bin/env bash
set -euo pipefail

# Instant interactive nested Poise development session (Tier 4).
# Builds `poise` and `poisectl` incrementally with mold and launches a nested Wayland window.

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

export RUST_LOG="${RUST_LOG:-poise=debug,poise_backend=info,poise_wm=info}"

echo "[poise] Building poise & poisectl..."
cargo build --bin poise --bin poisectl

RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}"
IPC_SOCK="$RUNTIME_DIR/poise-nested-$$.sock"

echo "[poise] Starting nested compositor (SWAYSOCK=$IPC_SOCK)..."
echo "[poise] Keybinds: Super+Return (terminal), Super+b/v (split h/v), Super+h/j/k/l (focus),"
echo "[poise]           Super+1..9 (workspaces), Super+Tab (overview), Super+o (clone PiP), Super+Shift+e (quit)"

exec "$ROOT/target/debug/poise" --nested --ipc-socket "$IPC_SOCK" "$@"
