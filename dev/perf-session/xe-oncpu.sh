#!/usr/bin/env bash
# Read-only, run as root, stops by itself within about 16 minutes.
# Samples where Poise's render thread spends long ioctls on the CPU,
# with memory PSI every 10 s next to it. Creates no load.
# Part C of the sitting (dev/perf-session/README.md). Needs bpftrace.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
BT=$(tool bpftrace)
find_poise
PID=$POISE_PID
OUT=$(outdir xeoncpu)
echo "poise pid $PID ($(readlink /proc/$PID/exe)), start $(date +%T)" | tee "$OUT/run.txt"
( for _ in $(seq 92); do echo "$(date +%T) $(head -1 /proc/pressure/memory) | $(sed -n 2p /proc/pressure/memory)"; sleep 10; done ) > "$OUT/psi.txt" &
PSI=$!
trap 'pkill -P $PSI 2>/dev/null || true; kill $PSI 2>/dev/null || true; chown -R "$U" "$OUT" 2>/dev/null || true' EXIT INT TERM HUP
timeout -s INT 930 "$BT" "$HERE/xe-oncpu.bt" "$PID" > "$OUT/trace.txt" 2> "$OUT/bpftrace.err" || true
echo "end $(date +%T)" >> "$OUT/run.txt"
grep -c "^..:..:.. ioctl" "$OUT/trace.txt" | sed "s/^/long ioctls logged: /" || true
grep -c zswap "$OUT/trace.txt" | sed "s/^/stack lines with zswap: /" || true
