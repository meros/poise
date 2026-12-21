# shellcheck shell=bash
# Shared by the dev/compare scripts (docs/COMPARE.md). Sourced, not run.

COMPARE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$COMPARE_DIR/../.." && pwd)"

# One nixpkgs revision for sway, niri and Hyprland (sway 1.12, niri 26.04, Hyprland 0.57.1).
# Change it only together with every set-up, and say so in the results.
NIXPKGS_REV=6dadaf4375be35033e1c84395adbd53ff5fded96
NIXPKGS="github:NixOS/nixpkgs/$NIXPKGS_REV"

# shellcheck disable=SC2034 # used by the scripts that source this
SETUPS=(poise poise-fx sway niri hyprland hyprland-fx)

say() { echo "compare: $*" >&2; }
die() { echo "compare: FAIL: $*" >&2; exit 1; }

# store_path <attr>: the pinned package's store path (downloads it on first use).
# Prints nothing when it cannot (the caller says so).
store_path() {
    local out
    out="$(nix build --no-link --print-out-paths "$NIXPKGS#$1" 2>/dev/null)" || return 0
    grep -v -- '-man$' <<<"$out" | head -n1 || true
}

# compositor_of <setup>: poise, sway, niri or hyprland.
compositor_of() {
    case "$1" in
        poise | poise-fx) echo poise ;;
        sway) echo sway ;;
        niri) echo niri ;;
        hyprland | hyprland-fx) echo hyprland ;;
        *) return 1 ;;
    esac
}

# config_template <setup>
config_template() {
    case "$1" in
        poise) echo "$COMPARE_DIR/configs/poise.conf" ;;
        poise-fx) echo "$COMPARE_DIR/configs/poise-fx.conf" ;;
        sway) echo "$COMPARE_DIR/configs/sway.conf" ;;
        niri) echo "$COMPARE_DIR/configs/niri.kdl" ;;
        hyprland) echo "$COMPARE_DIR/configs/hyprland.lua" ;;
        hyprland-fx) echo "$COMPARE_DIR/configs/hyprland-fx.lua" ;;
    esac
}

# render_config <template> <out> <output> <width> <height> <hz> <scale>
render_config() {
    sed -e "s|@OUTPUT@|$3|g" -e "s|@W@|$4|g" -e "s|@H@|$5|g" -e "s|@HZ@|$6|g" -e "s|@SCALE@|$7|g" \
        "$1" >"$2"
}

# The poise-compare binary, built in release once (a small crate).
compare_bin() {
    local bin="${COMPARE_BIN:-$ROOT/target/release/poise-compare}"
    if [[ ! -x "$bin" ]]; then
        say "building poise-compare (release)..."
        if command -v cargo >/dev/null; then
            (cd "$ROOT" && cargo build --release -p poise-compare >&2) || die "cannot build poise-compare"
        else
            (cd "$ROOT" && nix develop -c cargo build --release -p poise-compare >&2) \
                || die "cannot build poise-compare"
        fi
    fi
    echo "$bin"
}

# descendants <pid>: the pid and every process below it.
descendants() {
    local p kids
    echo "$1"
    kids="$(cat /proc/"$1"/task/*/children 2>/dev/null || true)"
    for p in $kids; do descendants "$p"; done
}

# compositor_pid <launcher pid> <comm regex>: the compositor process under the launcher
# (start-hyprland, bwrap and the Nix wrapper of poise sit in between).
compositor_pid() {
    local p
    for p in $(descendants "$1"); do
        if [[ "$(cat /proc/"$p"/comm 2>/dev/null)" =~ $2 ]]; then
            echo "$p"
            return 0
        fi
    done
    return 1
}

# wayland_sockets: the names of the Wayland sockets in $XDG_RUNTIME_DIR.
wayland_sockets() {
    local f
    for f in "$XDG_RUNTIME_DIR"/wayland-*; do
        [[ -S "$f" && "$f" =~ /wayland-[0-9]+$ ]] && basename "$f"
    done
    return 0
}

# first_match <glob...>: the first existing path the glob expands to.
first_match() {
    local f
    for f in "$@"; do
        [[ -e "$f" ]] && { echo "$f"; return 0; }
    done
    return 0
}
