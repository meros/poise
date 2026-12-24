#!/usr/bin/env bash
# Read-only, run as root, stops by itself within about 10 minutes.
# Logs why Poise's render thread sleeps in the kernel (stack, ioctl) and who wakes it,
# with memory PSI every 10 s next to it. Creates no load.
# Part C of the sitting (dev/perf-session/README.md). Needs bpftrace.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
BT=$(tool bpftrace)
find_poise
PID=$POISE_PID
OUT=$(outdir xetrace)
echo "poise pid $PID ($(readlink /proc/$PID/exe)), start $(date +%T)" | tee "$OUT/run.txt"
( for _ in $(seq 62); do echo "$(date +%T) $(head -1 /proc/pressure/memory) | $(sed -n 2p /proc/pressure/memory)"; sleep 10; done ) > "$OUT/psi.txt" &
PSI=$!
trap 'pkill -P $PSI 2>/dev/null || true; kill $PSI 2>/dev/null || true; chown -R "$U" "$OUT" 2>/dev/null || true' EXIT INT TERM HUP
timeout -s INT 630 "$BT" "$HERE/xe-lock.bt" "$PID" > "$OUT/trace.txt" 2> "$OUT/bpftrace.err" || true
echo "end $(date +%T)" >> "$OUT/run.txt"
grep -c '^off ' "$OUT/trace.txt" | sed 's/^/long sleeps logged: /' || true
grep -c drm_exec_lock_contended "$OUT/trace.txt" | sed 's/^/stack lines with drm_exec_lock_contended: /' || true
