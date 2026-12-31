#!/usr/bin/env bash
# Runs the cases of fussy (docs/internals/FUSSY.md) on a Poise and on a sway that nobody sees, and says what differs.
#
#   dev/run-fussy.sh [CASE or GROUP...]        default: all
#
# Both run without a screen, on sockets and a bus of their own, so nothing reaches your session.
# FUSSY_OUT keeps the JSON there. POISE_BIN and POISE_SWAY_BIN are the programs, by default
# target/debug/poise and the sway of the flake's nixpkgs.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${IN_NIX_SHELL:-} ]]; then exec nix develop -c "$0" "$@"; fi
[[ $# -gt 0 ]] || set -- all

target=${CARGO_TARGET_DIR:-target}
cargo build --quiet --bin fussy
fussy=$PWD/$target/debug/fussy
poise=${POISE_BIN:-}
if [[ -z $poise ]]; then
  cargo build --quiet --bin poise
  poise=$PWD/$target/debug/poise
fi
sway=${POISE_SWAY_BIN:-$(nix build --inputs-from . nixpkgs#sway-unwrapped --no-link --print-out-paths)/bin/sway}

out=${FUSSY_OUT:-$(mktemp -d)}
mkdir -p "$out"
run=$(mktemp -d /tmp/fussy-XXXXXX)
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true; wait 2>/dev/null || true; rm -rf "$run"' EXIT

# on NAME COMMAND...: a compositor with a folder of its own, and the cases on it.
on() {
  local name=$1 dir="$run/$1" code=0
  shift
  mkdir -m 700 "$dir"
  env -u WAYLAND_DISPLAY -u DISPLAY -u SWAYSOCK -u DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR="$dir" \
    "$@" >"$out/$name.log" 2>&1 &
  pids+=($!)
  local socket=
  for _ in $(seq 200); do
    socket=$(find "$dir" -name 'wayland-*' -type s | head -1)
    [[ -z $socket ]] || break
    sleep 0.05
  done
  [[ -n $socket ]] || { echo "$name did not start: $out/$name.log" >&2; exit 1; }
  env DBUS_SESSION_BUS_ADDRESS="unix:path=$dir/no-bus" WAYLAND_DISPLAY="$socket" \
    "$fussy" run "${cases[@]}" --test-session --json >"$out/$name.json" || code=$?
  [[ $code -ne 2 ]] || exit 2
}

cases=("$@")
export LIBGL_ALWAYS_SOFTWARE=1
# A shortcut, for the case that takes it away. Sway only marks a window as urgent by default.
printf 'default_border none\nfocus_on_window_activation smart\nbindsym Mod4+1 workspace 1\nbindsym Mod4+2 workspace 2\n' >"$run/config"
# It draws, for the cases that look at the screen.
on poise "$poise" --offscreen --config "$run/config" --socket wayland-fussy --ipc-socket "$run/poise-ipc"
on sway env WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman \
  "$sway" --config "$run/config"

jq -r '"\(.compositor): " + ([.cases[].verdict] | group_by(.) | map("\(length) \(.[0])") | join(", "))' \
  "$out/poise.json" "$out/sway.json"
jq -r '.compositor as $c | .cases[] | select(.verdict == "failed") | "\($c) failed \(.name): \(.why)"' \
  "$out/poise.json" "$out/sway.json"
"$fussy" compare "$out/poise.json" "$out/sway.json" || true
echo "All of it: $out"
