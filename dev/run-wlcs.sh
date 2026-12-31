#!/usr/bin/env bash
# Runs WLCS, the Wayland conformance suite (https://github.com/canonical/wlcs), on a headless Poise.
#
#   dev/run-wlcs.sh [FILTER]        default: every test. A filter is GoogleTest's: 'SelfTest*:Xdg*-*V6*'
#
# It fails when a test does anything else than crates/poise-wlcs/expected.toml says, better or worse.
#
# Each test has a process, a Poise and sockets of its own, so nothing reaches your session, and a crash
# ends one test. WLCS_JOBS is how many run at the same time, by default one for each processor. WLCS_OUT
# keeps what each test printed there. WLCS_BIN is the program, by default the one of the flake's nixpkgs.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${IN_NIX_SHELL:-} ]]; then exec nix develop -c "$0" "$@"; fi

cargo build --quiet --package poise-wlcs
target=${CARGO_TARGET_DIR:-target}
wlcs=${WLCS_BIN:-$(nix build --inputs-from . nixpkgs#wlcs --no-link --print-out-paths)/libexec/wlcs/wlcs}
exec python3 dev/wlcs.py "$wlcs" "$(realpath "$target/debug/libpoise_wlcs.so")" "${1:-*}"
