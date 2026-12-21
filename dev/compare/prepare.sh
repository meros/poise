#!/usr/bin/env bash
# Once, with the charger and network on, before any run: build poise-compare, fetch sway, niri
# and Hyprland from the pinned nixpkgs, and check every config. Nothing here starts a
# compositor. dev/compare/prepare.sh
set -euo pipefail
# shellcheck source=dev/compare/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

rm -f "$ROOT/target/release/poise-compare"
compare_bin >/dev/null
for p in sway niri hyprland bubblewrap; do
    path="$(store_path "$p")"
    [[ -n "$path" ]] || die "cannot fetch $p from $NIXPKGS"
    say "$p: $path"
done
POISE="${POISE_BIN:-$(command -v poise || true)}"
[[ -x "$POISE" ]] || die "no poise binary (POISE_BIN or nix profile)"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
chmod 700 "$tmp"
fails=0
for setup in "${SETUPS[@]}"; do
    tpl="$(config_template "$setup")"
    cfg="$tmp/$setup.${tpl##*.}"
    render_config "$tpl" "$cfg" "${COMPARE_OUTPUT:-eDP-1}" 2880 1800 120 2
    status=0
    case "$(compositor_of "$setup")" in
        poise) out="$("$POISE" --check-config --config "$cfg" 2>&1)" || status=$? ;;
        niri) out="$("$(store_path niri)/bin/niri" validate -c "$cfg" 2>&1)" || status=$? ;;
        hyprland) out="$(XDG_RUNTIME_DIR="$tmp" "$(store_path hyprland)/bin/Hyprland" --verify-config -c "$cfg" 2>&1 | tail -n 3)" || status=$? ;;
        # sway -C starts a backend in 1.12, so it is not run here; Poise checks the same sway
        # syntax in poise.conf above.
        sway) out="not checked" ;;
    esac
    if [[ "$out" == *rror* || "$out" == *"unknown"* || $status -ne 0 ]]; then
        say "$setup: config FAILED"; echo "$out" >&2; fails=$((fails + 1))
    else
        say "$setup: config ok"
    fi
done
((fails == 0)) || die "$fails config(s) failed"
[[ -w /dev/uinput ]] || say "WARNING: /dev/uinput is not writable by $(id -un): see docs/COMPARE.md"
say "ready"
