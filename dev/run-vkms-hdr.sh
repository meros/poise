#!/usr/bin/env bash
# HDR10 on the virtual KMS card. vkms has no HDR properties, so POISE_TEST_HDR makes Poise act as
# if it had, and refuses HDR at one step: what follows is the same code as after a real refusal.
#
#   dev/run-vkms-hdr.sh        every case (exit 0 = pass)
#
# Safety and environment: dev/run-vkms.sh, which starts Poise here (--keep). POISE_BIN skips the
# build.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILE="${POISE_PROFILE:-debug}"
OUT="${VKMS_OUT:-$(mktemp -d -t poise-vkms-hdr.XXXXXX)}"
mkdir -p "$OUT"
FAILS=0
RUN_PID=""

say() { echo "run-vkms-hdr: $*"; }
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

start() { # start <case> <POISE_TEST_HDR value, or empty>
    CASE="$1"
    mkdir -p "$OUT/$CASE"
    POISE_TEST_HDR="$2" VKMS_OUT="$OUT/$CASE" VKMS_RESTORE_DELAY_MS=0 VKMS_TIMEOUT=180 \
        "$ROOT/dev/run-vkms.sh" --keep >"$OUT/$CASE/run.log" 2>&1 &
    RUN_PID=$!
    for ((i = 0; i < 120; i++)); do
        # It gives up by itself when another run keeps the card for too long.
        [[ "$(tail -n1 "$OUT/$CASE/run.log")" == *"waiting for another run"* ]] && i=0
        SOCK="$(grep -o 'SWAYSOCK=[^ ]*' "$OUT/$CASE/run.log" 2>/dev/null | cut -d= -f2 || true)"
        [[ -n "$SOCK" ]] && break
        kill -0 "$RUN_PID" 2>/dev/null || { cat "$OUT/$CASE/run.log" >&2; exit 1; }
        sleep 0.5
    done
    [[ -n "$SOCK" ]] || { cat "$OUT/$CASE/run.log" >&2; say "FAIL $CASE: Poise did not start"; exit 1; }
    wait_for "the first frame" 'all(.[]; .stats.frames_presented > 0)'
}
ipc() { timeout 5 "$CTL" -s "$SOCK" "$@" >/dev/null; }
outputs() { timeout 5 "$CTL" -s "$SOCK" debug dump | jq -c '[.backend.gpus[].outputs[]]'; }
wait_for() { # wait_for <description> <jq expression on the outputs>
    local dump=""
    for _ in $(seq 1 40); do
        dump="$(outputs || true)"
        if [[ -n "$dump" ]] && jq -e "$2" <<<"$dump" >/dev/null 2>&1; then
            say "ok   $CASE: $1"
            return
        fi
        sleep 0.25
    done
    say "FAIL $CASE: $1: $(jq -c '[.[] | {name, hdr, stats}]' <<<"$dump" 2>/dev/null || true)"
    FAILS=$((FAILS + 1))
}
draws() { # draws <description>: pointer motion gives new frames, so the screen is not stuck or dark
    local before
    before="$(outputs | jq '[.[].stats.frames_presented] | min')"
    for _ in $(seq 1 60); do ipc 'seat - cursor move 40 3'; done
    ipc 'seat - cursor set 100 100'
    wait_for "$1" "[.[].stats.frames_presented] | max > $before"
}
healthy() { wait_for "no flip timeouts" 'all(.[]; .stats.flip_timeouts == 0)'; }

on='all(.[]; .hdr.on)'
sdr='all(.[]; .hdr.on | not)'
refused='all(.[]; .hdr.refused != null and (.hdr.on | not))'

start plain ""
wait_for "a screen without HDR stays SDR" "$sdr and all(.[]; .hdr.supported | not)"
ipc 'output * hdr on'
draws "'hdr on' there changes nothing"
wait_for "still SDR, nothing refused" "$sdr and all(.[]; .hdr.refused == null)"
# Only the level column counts, and not a log path that has "hdr" in it.
if sed -e 's/\x1b\[[0-9;]*m//g' -e "s|$OUT||g" "$OUT/plain/poise.log" | grep -iE '^[^ ]+ +(WARN|ERROR) .*hdr'; then
    say "FAIL plain: a warning about HDR"; FAILS=$((FAILS + 1))
else
    say "ok   plain: no warning about HDR"
fi
stop

start accept accept
wait_for "a screen with HDR starts in SDR without a setting" "$sdr and all(.[]; .hdr.supported)"
ipc 'output * hdr on'
wait_for "'hdr on' at runtime" "$on"
draws "it draws"
ipc 'output * hdr off'
wait_for "'hdr off' at runtime" "$sdr"
draws "it draws after 'hdr off'"
ipc reload
sleep 0.5
wait_for "a reload keeps the runtime setting" "$sdr"
ipc 'output * hdr on'
wait_for "'hdr on' again" "$on"
ipc 'output * power off'
sleep 0.5
ipc 'output * power on'
wait_for "HDR after power off and on" "$on"
draws "it draws after power off and on"
ipc poise_test_session pause
sleep 0.5
ipc poise_test_session resume
wait_for "HDR after a VT switch" "$on"
draws "it draws after a VT switch"
# After a sleep: an SDR picture first, then HDR, one switch for each.
switches() { grep -c 'connector switched' "$OUT/$CASE/poise.log" || true; }
switched() { # switched <description> <count since $BEFORE>
    local n=$(($(switches) - BEFORE))
    if ((n == $2)); then say "ok   $CASE: $1"; else say "FAIL $CASE: $1: $n switches, not $2"; FAILS=$((FAILS + 1)); fi
}
back="$on and all(.[]; .hdr.sdr_first | not)"
first="$sdr and all(.[]; .hdr.sdr_first and .lit)"
SCREENS="$(outputs | jq length)"
for lit in dark lit; do
    BEFORE="$(switches)"
    [[ "$lit" == lit ]] || { ipc 'output * power off'; wait_for "dark" 'all(.[]; .lit | not)'; }
    ipc poise_test_session sleep
    [[ "$lit" == lit ]] || ipc 'output * power on'
    wait_for "an SDR picture first after a sleep ($lit)" "$first"
    wait_for "then HDR ($lit)" "$back"
    switched "SDR and HDR once each ($lit)" $((2 * SCREENS))
    draws "it draws after a sleep ($lit)"
done
ipc poise_test_session sleep
wait_for "SDR after a sleep" "$first"
ipc poise_test_session sleep
wait_for "HDR after a second sleep meanwhile" "$back"
ipc poise_test_session sleep
wait_for "SDR after a sleep" "$first"
ipc 'output * power off'
sleep 1.5
ipc 'output * power on'
wait_for "HDR after power off and on meanwhile" "$back"
ipc poise_test_session sleep
wait_for "SDR after a sleep" "$first"
ipc poise_test_session pause
sleep 0.5
ipc poise_test_session resume
wait_for "HDR after a VT switch meanwhile" "$back"
ipc poise_test_session sleep
wait_for "SDR after a sleep" "$first"
ipc 'output * hdr off'
sleep 1.5
wait_for "'hdr off' meanwhile holds" "$sdr"
BEFORE="$(switches)"
ipc poise_test_session sleep
draws "it draws in SDR after a sleep"
switched "a lit SDR screen does not blink" 0
ipc 'output * hdr on'
wait_for "'hdr on' after that" "$back"
BEFORE="$(switches)"
ipc 'output * power off'
sleep 0.5
ipc 'output * power on'
wait_for "power off and on without a sleep" "$back and all(.[]; .lit)"
switched "nothing is switched without a sleep" 0
# The other way: a screen that is still in HDR stays there, and nothing is switched.
ipc 'poise_hdr_switch direct'
for lit in dark lit; do
    BEFORE="$(switches)"
    [[ "$lit" == lit ]] || { ipc 'output * power off'; wait_for "dark" 'all(.[]; .lit | not)'; }
    ipc poise_test_session sleep
    [[ "$lit" == lit ]] || ipc 'output * power on'
    wait_for "HDR at once after a sleep (direct, $lit)" "$back and all(.[]; .lit)"
    draws "it draws after a sleep (direct, $lit)"
    switched "nothing is switched (direct, $lit)" 0
done
ipc 'output * hdr off'
wait_for "'hdr off' (direct)" "$sdr"
draws "it draws after 'hdr off' (direct)"
ipc 'output * hdr on'
wait_for "'hdr on' (direct)" "$back"
ipc 'poise_hdr_switch dark'
for v in 40 300; do
    ipc "output * sdr_brightness $v"
    wait_for "SDR white at $v cd/m²" "$on and all(.[]; .hdr.sdr_white_nits == $v)"
done
healthy
wait_for "no present errors" 'all(.[]; .stats.present_errors == 0)'
stop

for how in refuse-test refuse-frame; do
    start "$how" "$how"
    ipc 'output * hdr on'
    wait_for "HDR is refused, the screen is SDR" "$refused"
    draws "it draws in SDR"
    ipc 'output * hdr off'
    wait_for "'hdr off' clears it" "$sdr and all(.[]; .hdr.refused == null)"
    ipc 'output * hdr on'
    wait_for "'hdr on' tries again and falls back again" "$refused"
    draws "it draws in SDR again"
    ipc 'output * power off'
    sleep 0.5
    ipc 'output * power on'
    draws "it draws after power off and on"
    healthy
    stop
done

if ((FAILS > 0)); then
    say "FAIL: $FAILS checks (logs in $OUT)"
    exit 1
fi
say "PASS (logs in $OUT)"
