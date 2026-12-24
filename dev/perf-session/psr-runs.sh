#!/usr/bin/env bash
# Part B of the sitting (dev/perf-session/README.md): is PSR1 on eDP-1 the stutter? About 4 min.
# 10 runs of 15 s at eDP-1's 120 Hz: PSR default and off in the order D O O D D O O D with no
# sampler (the comparison), then 2 default runs with the kernel's PSR state sampled every 2 ms
# (DS), only to line skipped refreshes up with PSR entry and exit. A present-watch window on
# eDP-1, the other outputs idle. Root (debugfs); the machine untouched meanwhile. PSR and VRR
# are restored at the end, also when stopped.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
find_poise
OUT=$(outdir psr)
PW=$(present_watch)
frames() {
    ctl debug dump | "$PY" -c '
import json,sys; d=json.load(sys.stdin)
outs=[o for g in d["backend"]["gpus"] for o in g["outputs"]]
e=sum(o["stats"]["frames_presented"] for o in outs if o["name"]=="eDP-1")
x=sum(o["stats"]["frames_presented"] for o in outs if o["name"]!="eDP-1")
print(e, x)'
}
if locked; then echo "The session is locked: press this at the laptop, unlocked." >&2; exit 1; fi
MODE=$(ctl debug dump | "$PY" -c '
import json,sys; d=json.load(sys.stdin)
o=next(o for g in d["backend"]["gpus"] for o in g["outputs"] if o["name"]=="eDP-1")
print(o["mode"], d.get("version","?"))')
echo "eDP-1 mode and Poise build: $MODE"
if [[ "$MODE" != *"@120"* ]]; then
    echo "eDP-1 is not at 120 Hz yet: log in to the new Poise session first, then press this again." >&2
    exit 1
fi
echo "expected refreshes per 15 s run: 1800"
for i in $(seq 1 60); do
    L=$(cut -d' ' -f1 /proc/loadavg)
    if ! pgrep -f 'deps/baseline-' > /dev/null && "$PY" -c "import sys; sys.exit(0 if float('$L') < 5 else 1)"; then
        echo "quiet enough: load $L, no baseline bench; starting"
        break
    fi
    if [[ $i == 60 ]]; then
        echo "Still not quiet after 30 min (load $L, or a baseline bench runs): not measuring noise. Press again later." >&2
        exit 1
    fi
    echo "waiting: load $L (need under 5), baseline bench running: $(pgrep -f 'deps/baseline-' > /dev/null && echo yes || echo no)"
    sleep 30
done
D=$(dirname "$(ls -d /sys/kernel/debug/dri/*/i915_edp_psr_debug | head -n1)")
VRR_BEFORE=$(ctl -t get_outputs | "$PY" -c 'import json,sys; o=next(o for o in json.load(sys.stdin) if o["name"]=="eDP-1"); print("on" if o.get("adaptive_sync_status")=="enabled" else "off")')
SAMPLERS=()
stop_samplers() {  # end every sampler this script started, and check that none is left
    local p
    for p in "${SAMPLERS[@]}"; do kill "$p" 2>/dev/null || true; done
    for p in "${SAMPLERS[@]}"; do wait "$p" 2>/dev/null || true; done
    for p in "${SAMPLERS[@]}"; do
        if kill -0 "$p" 2>/dev/null; then kill -9 "$p" 2>/dev/null || true; fi
    done
    if pgrep -f "psr-sampler $D/i915_edp_psr_status" > /dev/null; then
        echo "WARNING: a PSR sampler is still running: $(pgrep -af "psr-sampler $D/i915_edp_psr_status")" >&2
    fi
    SAMPLERS=()
}
restore() {
    stop_samplers
    echo 0 > "$D/i915_edp_psr_debug"; echo "psr_debug restored to 0 (default)"
    ctl "output eDP-1 adaptive_sync $VRR_BEFORE" > /dev/null || true; echo "eDP-1 adaptive_sync back to $VRR_BEFORE"
}
trap restore EXIT
trap 'exit 1' INT TERM HUP
head -n 20 "$D/i915_edp_psr_status" > "$OUT/psr_status_before.txt" || true
ctl "output eDP-1 adaptive_sync off" > /dev/null || true
echo "eDP-1 adaptive_sync off for the runs (was $VRR_BEFORE): VRR and PSR exclude each other"
FOCUSED=$(ctl -t get_workspaces | "$PY" -c 'import json,sys; print(next(w["output"] for w in json.load(sys.stdin) if w["focused"]))')

sample_psr() {  # $1 = output file; runs until killed, 30 s at most
    # exec: the background job's pid is the sampler itself (through timeout, which passes a
    # kill on), so it can be ended. The marker argument lets the trap find any that is left.
    exec timeout 30 "$PY" -c '
import sys, time
path, out = sys.argv[2], open(sys.argv[3], "w")
last = None
end = time.monotonic() + 30
while time.monotonic() < end:
    try:
        s = open(path).read()
    except OSError:
        break
    line = " | ".join(l.strip() for l in s.splitlines() if l.startswith("Source PSR") and "status" in l)
    if line != last:
        out.write(f"{time.monotonic_ns()} {line.strip()}\n"); out.flush(); last = line
    time.sleep(0.002)
' psr-sampler "$D/i915_edp_psr_status" "$1"
}

n=0
# The comparison is D against O with no sampler in either (a status read holds the PSR lock
# and could delay a PSR exit itself). The two DS runs at the end carry the sampler only to line
# skips up with PSR states; they are never counted in the comparison.
for mode in D O O D D O O D DS DS; do
    n=$((n + 1))
    if locked; then echo "The session locked: stopping after $((n - 1)) runs." >&2; exit 1; fi
    case $mode in
        D) echo 0 > "$D/i915_edp_psr_debug"; label="default" ;;
        DS) echo 0 > "$D/i915_edp_psr_debug"; label="default+sampler (not in the comparison)" ;;
        O) echo 1 > "$D/i915_edp_psr_debug"; label="off" ;;
    esac
    sleep 1
    ctl focus output eDP-1 > /dev/null
    sp=""
    if [[ $mode == DS ]]; then sample_psr "$OUT/run$n-psr.txt" & sp=$!; SAMPLERS+=("$sp"); fi
    read -r e0 x0 < <(frames)
    as_user timeout 40 "$PW" --skip-s 2 --for-s 15 --log "$OUT/run$n.csv" > "$OUT/run$n.json" &
    pid=$!
    sleep 1
    ctl '[app_id="present-watch"] move container to output eDP-1' > /dev/null || true
    wait "$pid" || true
    [[ -n $sp ]] && stop_samplers
    read -r e1 x1 < <(frames)
    echo "run $n psr=$label: $(cat "$OUT/run$n.json") eDP-1_frames=$((e1 - e0)) other_outputs_frames=$((x1 - x0))"
done
ctl focus output "$FOCUSED" > /dev/null || true
chown -R "$U" "$OUT"
