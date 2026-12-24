#!/usr/bin/env bash
# Measure the running compositor: record the machine and its settings, warm up, run the scenes
# in a fixed random order, write raw JSON and a summary, beep. Hands off from start to beep.
# session.sh starts it; docs/COMPARE.md explains the numbers.
#
#   runner.sh --setup S --compositor C --pid PID --out DIR [--vkms] [--quick] [--seed N]
#             [--config FILE] [--version V] [--output O] [--mode WxH@HZ] [--scale N]
#             [--warning TEXT]... [--scenes LIST]
#
# Needs WAYLAND_DISPLAY (and SWAYSOCK / NIRI_SOCKET / HYPRLAND_INSTANCE_SIGNATURE) of the
# compositor in the environment.
set -euo pipefail
# shellcheck source=dev/compare/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

SETUP="" COMP="" PID="" OUT="" CONFIG="" VERSION="" OUTPUT="" MODE="" SCALE=""
VKMS=0 QUICK=0 SEED=1 SCENES=""
WARNINGS=()
while (($#)); do
    case "$1" in
        --setup) SETUP="$2"; shift ;;
        --compositor) COMP="$2"; shift ;;
        --pid) PID="$2"; shift ;;
        --out) OUT="$2"; shift ;;
        --config) CONFIG="$2"; shift ;;
        --version) VERSION="$2"; shift ;;
        --output) OUTPUT="$2"; shift ;;
        --mode) MODE="$2"; shift ;;
        --scale) SCALE="$2"; shift ;;
        --seed) SEED="$2"; shift ;;
        --scenes) SCENES="$2"; shift ;;
        --warning) WARNINGS+=("$2"); shift ;;
        --vkms) VKMS=1 ;;
        --quick) QUICK=1 ;;
        *) die "runner: unknown argument $1" ;;
    esac
    shift
done
[[ -n "$SETUP" && -n "$COMP" && -n "$PID" && -n "$OUT" ]] || die "runner: --setup, --compositor, --pid and --out are required"
[[ -n "${WAYLAND_DISPLAY:-}" ]] || die "runner: WAYLAND_DISPLAY is not set"
BIN="$(compare_bin)"
mkdir -p "$OUT/results"

# Scenes and how long each runs. Frame cost and latency: 5 runs of 60 s. Idle power: one run of
# 300 s per login (docs/history/sota-gaps.md, "How to compare fairly").
FRAME_SCENES=(latency latency-video scroll video float-move)
IDLE_SCENES=(callbacks blink static screen-off)
if ((QUICK)); then
    WARMUP=5 FRAME_S=5 IDLE_S=8 FRAME_RUNS=2 IDLE_RUNS=1 SETTLE=1
else
    WARMUP=120 FRAME_S=60 IDLE_S=300 FRAME_RUNS=5 IDLE_RUNS=1 SETTLE=3
fi
if [[ -z "$SCENES" ]]; then
    SCENES="$(printf '%s,' "${FRAME_SCENES[@]/%/:$FRAME_RUNS}" "${IDLE_SCENES[@]/%/:$IDLE_RUNS}")"
    SCENES="${SCENES%,}"
fi
duration_of() { [[ " ${IDLE_SCENES[*]} " == *" $1 "* ]] && echo "$IDLE_S" || echo "$FRAME_S"; }

# --- Per-compositor commands: screen off/on and output facts ---
SWAYMSG=""
if [[ "$COMP" == poise || "$COMP" == sway ]]; then
    SWAYMSG="$(store_path sway)/bin/swaymsg"
fi
NIRI_BIN=""
[[ "$COMP" == niri ]] && NIRI_BIN="$(store_path niri)/bin/niri"
HYPRCTL=""
[[ "$COMP" == hyprland ]] && HYPRCTL="$(store_path hyprland)/bin/hyprctl"
case "$COMP" in
    poise | sway)
        SCREEN_OFF="$SWAYMSG output '*' power off"
        SCREEN_ON="$SWAYMSG output '*' power on"
        SCREEN_IS_OFF="$SWAYMSG -r -t get_outputs | jq -e 'all(.[]; .power == false)' >/dev/null"
        outputs() { "$SWAYMSG" -r -t get_outputs; }
        ;;
    niri)
        SCREEN_OFF="$NIRI_BIN msg action power-off-monitors"
        SCREEN_ON="$NIRI_BIN msg action power-on-monitors"
        SCREEN_IS_OFF="true" # niri msg outputs does not show the power state
        outputs() { "$NIRI_BIN" msg -j outputs; }
        ;;
    hyprland)
        SCREEN_OFF="$HYPRCTL dispatch 'hl.dsp.dpms({ action = \"disable\" })'"
        SCREEN_ON="$HYPRCTL dispatch 'hl.dsp.dpms({ action = \"enable\" })'"
        # hyprctl answers "ok" to any argument: check the state.
        SCREEN_IS_OFF="$HYPRCTL monitors -j | jq -e 'all(.[]; .dpmsStatus == false)' >/dev/null"
        outputs() { "$HYPRCTL" monitors -j; }
        ;;
esac

# Input: uinput at the real screen. Never on vkms: the devices would reach the owner's session.
UINPUT=()
MOVER=(--mover none)
if ((VKMS)); then
    [[ "$COMP" == poise || "$COMP" == sway ]] && MOVER=(--mover "sway-ipc:$SWAYSOCK")
else
    [[ -w /dev/uinput ]] || die "/dev/uinput is not writable: the latency and drag scenes need it (docs/COMPARE.md)"
    UINPUT=(--uinput)
    MOVER=(--mover uinput)
fi
TRANSLUCENT=()
[[ "$SETUP" == *-fx ]] && TRANSLUCENT=(--translucent)

# Fixed brightness and power profile, through logind and power-profiles-daemon (no root).
BRIGHTNESS_PCT="${COMPARE_BRIGHTNESS:-50}"
PROFILE="${COMPARE_POWER_PROFILE:-balanced}"
if ! ((VKMS)); then
    for bl in /sys/class/backlight/*; do
        [[ -e "$bl/max_brightness" ]] || continue
        target=$(($(cat "$bl/max_brightness") * BRIGHTNESS_PCT / 100))
        busctl call org.freedesktop.login1 /org/freedesktop/login1/session/auto \
            org.freedesktop.login1.Session SetBrightness ssu backlight "$(basename "$bl")" "$target" \
            2>/dev/null || WARNINGS+=("could not set brightness of $(basename "$bl")")
    done
    if command -v powerprofilesctl >/dev/null; then
        powerprofilesctl set "$PROFILE" 2>/dev/null || WARNINGS+=("could not set power profile $PROFILE")
    fi
fi

# --- What was measured, on what ---
read_or() { cat "$1" 2>/dev/null || echo "${2:-}"; }
backlight_json() {
    local first=1 bl
    printf '['
    for bl in /sys/class/backlight/*; do
        [[ -e "$bl/brightness" ]] || continue
        ((first)) || printf ','
        first=0
        printf '{"name":"%s","brightness":%s,"max":%s}' "$(basename "$bl")" \
            "$(read_or "$bl/brightness" 0)" "$(read_or "$bl/max_brightness" 0)"
    done
    printf ']'
}
power_profile="$(powerprofilesctl get 2>/dev/null || read_or /sys/firmware/acpi/platform_profile unknown)"
outputs >"$OUT/outputs.json" 2>"$OUT/outputs.err" || WARNINGS+=("output query failed: $(head -c 200 "$OUT/outputs.err")")
order="$("$BIN" plan --seed "$SEED" --scenes "$SCENES")"
jq -n \
    --arg setup "$SETUP" --arg compositor "$COMP" --arg version "$VERSION" \
    --arg nixpkgs "$NIXPKGS_REV" --arg poise_commit "$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)" \
    --arg poise_dirty "$(git -C "$ROOT" status --porcelain 2>/dev/null | head -c 1000)" \
    --arg kernel "$(uname -a)" --arg cpu "$(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | xargs)" \
    --arg governor "$(read_or /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor unknown)" \
    --arg epp "$(read_or /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference unknown)" \
    --arg power_profile "$power_profile" --argjson backlight "$(backlight_json)" \
    --arg bat_status "$(read_or /sys/class/power_supply/BAT0/status unknown)" \
    --arg bat_capacity "$(read_or /sys/class/power_supply/BAT0/capacity unknown)" \
    --arg ac_online "$(read_or /sys/class/power_supply/AC/online unknown)" \
    --arg loadavg "$(cat /proc/loadavg)" --arg date "$(date -Iseconds)" \
    --arg output "$OUTPUT" --arg mode "$MODE" --arg scale "$SCALE" \
    --arg config "$(basename "$CONFIG")" --arg pid "$PID" --arg seed "$SEED" \
    --arg order "$order" --argjson vkms "$VKMS" --argjson quick "$QUICK" \
    --argjson uinput "$((${#UINPUT[@]} > 0))" \
    --arg durations "warmup ${WARMUP}s, frame scenes ${FRAME_S}s x $FRAME_RUNS, idle scenes ${IDLE_S}s x $IDLE_RUNS" \
    --args '{setup: $setup, compositor: $compositor, version: $version, nixpkgs_rev: $nixpkgs,
        poise_commit: $poise_commit, poise_dirty: $poise_dirty, kernel: $kernel, cpu: $cpu,
        governor: $governor, energy_performance_preference: $epp, power_profile: $power_profile,
        backlight: $backlight, battery: {status: $bat_status, capacity: $bat_capacity},
        ac_online: $ac_online, loadavg_start: $loadavg, date: $date,
        output: {name: $output, mode: $mode, scale: $scale}, config: $config,
        compositor_pid: ($pid | tonumber), seed: ($seed | tonumber),
        order: ($order | split("\n")), vkms: ($vkms == 1), quick: ($quick == 1),
        uinput: ($uinput == 1), durations: $durations, warnings: $ARGS.positional}' \
    "${WARNINGS[@]}" >"$OUT/meta.json"
say "$SETUP: $(jq -r .durations "$OUT/meta.json"); $(wc -l <<<"$order") scene runs"

# --- Warm-up, then the scenes ---
say "warm-up ${WARMUP}s"
timeout --kill-after=5 $((WARMUP + 60)) "$BIN" scene video --duration "$WARMUP" --settle 1 "${TRANSLUCENT[@]}" >/dev/null 2>"$OUT/warmup.err" \
    || say "warm-up scene failed: $(tail -n1 "$OUT/warmup.err")"

FAILS=0
n=0
while read -r scene rep; do
    [[ -n "$scene" ]] || continue
    n=$((n + 1))
    file="$(printf '%s/results/%02d-%s-%s.json' "$OUT" "$n" "$scene" "$rep")"
    hooks=()
    if [[ "$scene" == screen-off ]]; then
        # A failed check lands in the result's errors, and the report lists it.
        hooks=(--at-start "$SCREEN_OFF; sleep 2; $SCREEN_IS_OFF" --at-end "$SCREEN_ON")
    fi
    dur="$(duration_of "$scene")"
    say "[$n] $scene run $rep (${dur}s)"
    # A scene that hangs must not hold the run: it gets its length plus a minute.
    if ! timeout --kill-after=5 $((dur + 60)) "$BIN" scene "$scene" --rep "$rep" --duration "$dur" --settle "$SETTLE" \
        --pid "$PID" --out "$file" --seed "$SEED" "${UINPUT[@]}" "${MOVER[@]}" "${TRANSLUCENT[@]}" \
        "${hooks[@]}" 2>>"$OUT/scenes.err"; then
        FAILS=$((FAILS + 1))
        say "[$n] $scene failed: $(tail -n1 "$OUT/scenes.err")"
        # The screen must not stay off after a failure.
        [[ "$scene" == screen-off ]] && sh -c "$SCREEN_ON" || true
    fi
    kill -0 "$PID" 2>/dev/null || die "the compositor (pid $PID) is gone"
done <<<"$order"

"$BIN" report "$OUT" >"$OUT/summary.md" || FAILS=$((FAILS + 1))
say "summary: $OUT/summary.md"

# Beep: the terminal bell and, when a sound server answers, three tones.
{ printf '\a' >/dev/tty; } 2>/dev/null || true
if ! ((VKMS)); then
    wav="$OUT/beep.wav"
    "$BIN" beep-wav "$wav"
    for player in pw-play paplay aplay; do
        command -v "$player" >/dev/null && { timeout 5 "$player" "$wav" 2>/dev/null && break; }
    done
    rm -f "$wav"
fi
((FAILS == 0)) || die "$FAILS scene run(s) failed (see $OUT/scenes.err)"
say "done"
