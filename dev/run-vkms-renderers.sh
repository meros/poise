#!/usr/bin/env bash
# What draws on the virtual KMS card when the card's Vulkan is not there, does not start, loses its
# device, crashes or hangs: every time Vulkan on the processor, and a picture on every screen. vkms has
# no GPU, so software plays the card's Vulkan here too (POISE_TEST_AUTO_SOFTWARE), and
# POISE_VULKAN_FAIL breaks that one alone.
#
#   dev/run-vkms-renderers.sh        every case (exit 0 = pass)
#
# Safety and environment: dev/run-vkms.sh, which starts Poise here (--keep). POISE_BIN skips the
# build.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILE="${POISE_PROFILE:-debug}"
OUT="${VKMS_OUT:-$(mktemp -d -t poise-vkms-renderers.XXXXXX)}"
mkdir -p "$OUT"
FAILS=0
RUN_PID=""

say() { echo "run-vkms-renderers: $*"; }
fail() { say "FAIL $CASE: $*"; FAILS=$((FAILS + 1)); }
stop() {
    [[ -n "$RUN_PID" ]] || return 0
    kill -TERM "$RUN_PID" 2>/dev/null || true
    wait "$RUN_PID" 2>/dev/null || true
    RUN_PID=""
}
trap stop EXIT
trap 'exit 130' INT TERM

if [[ -z "${POISE_BIN:-}" ]]; then
    flags=(); [[ "$PROFILE" == release ]] && flags=(--release)
    (cd "$ROOT" && cargo build "${flags[@]}" --bin poise --bin poisectl)
    export POISE_BIN="$ROOT/target/$PROFILE/poise"
fi
CTL="${POISECTL_BIN:-$(dirname "$POISE_BIN")/poisectl}"

# A case keeps its folder, with what Poise noted on the disk, from one start to the next.
start() { # start <case> [NAME=VALUE...] [-- ARGS of poise]; returns 1 when Poise ends at once
    CASE="$1"
    shift
    local env=()
    while (($#)) && [[ "$1" != -- ]]; do env+=("$1"); shift; done
    mkdir -p "$OUT/$CASE"
    : >"$OUT/$CASE/run.log"
    env "${env[@]}" VKMS_OUT="$OUT/$CASE" VKMS_RESTORE_DELAY_MS=0 VKMS_TIMEOUT=120 \
        "$ROOT/dev/run-vkms.sh" --keep "$@" >"$OUT/$CASE/run.log" 2>&1 &
    RUN_PID=$!
    SOCK=""
    for ((i = 0; i < 240; i++)); do
        [[ "$(tail -n1 "$OUT/$CASE/run.log")" == *"waiting for another run"* ]] && i=0
        SOCK="$(grep -o 'SWAYSOCK=[^ ]*' "$OUT/$CASE/run.log" | cut -d= -f2 || true)"
        [[ -n "$SOCK" ]] && return 0
        kill -0 "$RUN_PID" 2>/dev/null || { RUN_PID=""; return 1; }
        sleep 0.25
    done
    cat "$OUT/$CASE/run.log" >&2
    say "FAIL $CASE: Poise did not start"
    exit 1
}
dump() { timeout 5 "$CTL" -s "$SOCK" debug dump; }
wait_for() { # wait_for <description> <jq expression on the dump>
    for _ in $(seq 1 80); do
        dump >"$OUT/$CASE/dump.json" 2>/dev/null || true
        if jq -e "$2" "$OUT/$CASE/dump.json" >/dev/null 2>&1; then
            say "ok   $CASE: $1"
            return
        fi
        # So that frames come.
        timeout 5 "$CTL" -s "$SOCK" 'seat - cursor move 9 3' >/dev/null 2>&1 || true
        sleep 0.1
    done
    fail "$1: $(jq -c .backend.renderer "$OUT/$CASE/dump.json" 2>/dev/null || true)"
}
pictures='[.backend.gpus[].outputs[].stats.frames_presented]'
draws() { # draws <why_not as a jq test> <failures>: and the picture goes on
    wait_for "Vulkan draws" ".backend.renderer | .active == \"vulkan\" and .software and (.why_not | $1)"
    wait_for "it failed $2 times while it drew" ".backend.state.vulkan_failures == $2"
    local before
    before="$(jq "$pictures | min" "$OUT/$CASE/dump.json")"
    wait_for "every screen has a picture and gets new ones" \
        "($pictures | length > 0 and min > 0 and max > $before) and .backend.state.drm_errors == 0
         and ([.backend.gpus[].outputs[]] | all(.lit and .stats.present_errors == 0 and .stats.flip_timeouts == 0))"
}
must_start() { start "$@" || { fail "Poise ended: $(tail -n 3 "$OUT/$CASE/poise.log")"; return 1; }; }
card=POISE_TEST_AUTO_SOFTWARE=1

if must_start no-gpu; then
    draws 'contains("no GPU")' 0
    poise="$(pgrep -P "$(pgrep -P "$RUN_PID" -x timeout)" -x poise)"
    if others="$(grep -o 'libvulkan_[a-z_]*\.so' "/proc/$poise/maps" | sort -u | grep -vx 'libvulkan_lvp.so')"; then
        fail "drivers of cards are loaded: $others"
    else
        say "ok   $CASE: no driver of a card is loaded"
    fi
fi
stop
if must_start asked-for -- --renderer software; then draws '. == null' 0; fi
stop
if must_start card "$card"; then draws '. == null' 0; fi
stop
for how in start frame; do
    if must_start "no-$how" "$card" "POISE_VULKAN_FAIL=$how"; then draws "contains(\"=$how\")" 0; fi
    stop
done
# A lost device is made again once; after the second loss within a minute software draws.
# The pointer is drawn with the picture here, so that its motion gives frames.
mkdir -p "$OUT/lost"
printf '[[outputs]]\nname = "*"\nhardware_cursor = false\n' >"$OUT/lost/config.toml"
if must_start lost "$card" POISE_VULKAN_FAIL=lost; then
    wait_for "the device is lost twice" '.backend.state.vulkan_failures == 2'
    draws 'contains("=lost")' 2
fi
stop

# The next start must know what the driver did to the last one.
if start crash "$card" POISE_VULKAN_FAIL=crash; then fail "Poise lives on after a crash"; fi
stop
if must_start crash "$card" POISE_VULKAN_FAIL=crash; then draws 'contains("drew no picture")' 0; fi
stop
for _ in 1 2; do
    if start crash-late "$card" POISE_VULKAN_FAIL=crash-late; then
        for _ in $(seq 1 100); do kill -0 "$RUN_PID" 2>/dev/null || break; sleep 0.1; done
        kill -0 "$RUN_PID" 2>/dev/null && fail "Poise lives on after a late crash"
    fi
    stop
done
if must_start crash-late "$card" POISE_VULKAN_FAIL=crash-late; then draws 'contains("twice")' 0; fi
stop

mkdir -p "$OUT/forbidden/config-home/poise"
touch "$OUT/forbidden/config-home/poise/no-vulkan"
if must_start forbidden "$card"; then draws 'contains("no-vulkan")' 0; fi
stop

# Without any Vulkan driver there is nothing to draw with: no black screen, but an end with a reason.
if start no-driver VK_DRIVER_FILES=/nonexistent/icd.json; then
    fail "Poise runs without a renderer"
elif grep -q '^poise: nothing can draw the screens: ' "$OUT/$CASE/poise.log"; then
    say "ok   $CASE: $(grep '^poise: ' "$OUT/$CASE/poise.log")"
else
    fail "Poise ended without its reason: $(tail -n 3 "$OUT/$CASE/poise.log")"
fi
stop

if ((FAILS)); then
    say "$FAILS checks failed; see $OUT"
    exit 1
fi
say "all passed ($OUT)"
