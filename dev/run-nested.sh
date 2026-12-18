#!/usr/bin/env bash
set -euo pipefail

# Interactive nested Poise dogfooding session (Tier 4).
# Auto-loads ~/.config/poise/config.toml or ~/.config/sway/config and exposes SWAYSOCK.

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

export RUST_LOG="${RUST_LOG:-poise=info,poise_backend=info,poise_wm=info}"

echo "[poise] Building poise & poisectl..."
cargo build --bin poise --bin poisectl

RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}"
IPC_SOCK="$RUNTIME_DIR/sway-ipc.$(id -u).$$.sock"

echo "[poise] Starting nested compositor (SWAYSOCK=$IPC_SOCK)..."
echo "[poise] Pass --run-startup to also launch your sway config's exec commands (e.g. swaypplet)."

exec "$ROOT/target/debug/poise" --nested --ipc-socket "$IPC_SOCK" "$@"
