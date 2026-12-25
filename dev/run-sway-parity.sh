#!/usr/bin/env bash
# Compare Poise's tree commands with a real headless sway (docs/SWAY_PARITY.md).
#
#   dev/run-sway-parity.sh [random sequences] [first seed]
#
# Uses POISE_SWAY_BIN, or the sway of the flake's nixpkgs. Never touches a running session.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ -z ${POISE_SWAY_BIN:-} ]]; then
  sway=$(nix build --inputs-from . nixpkgs#sway-unwrapped --no-link --print-out-paths)
  POISE_SWAY_BIN=$sway/bin/sway
fi
export POISE_SWAY_BIN
export POISE_PARITY_RUNS=${1:-40}
export POISE_PARITY_SEED=${2:-1}
exec nix develop -c cargo test -p poise-harness --test harness sway_parity:: -- --nocapture
