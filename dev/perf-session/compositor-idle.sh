#!/usr/bin/env bash
# Part D of the sitting (dev/perf-session/README.md): the same numbers for whichever compositor
# runs the session, Poise or sway, so the two can be put side by side. About 4 min, the laptop
# untouched: 2 min idle, then a present-watch window for 15 s on each output.
#   CPU time (user + system) and wakeups (context switches) per idle second, PSS, and GPU
#   memory (fdinfo, each DRM client once, purgeable left out), of the compositor process.
# Usage: compositor-idle.sh [poise|sway]  (default: whichever runs). As the owner or as root.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
which=${1:-}
if [ -z "$which" ]; then
    if pgrep -u "$UID_" -x sway > /dev/null; then which=sway; else which=poise; fi
fi
case $which in
    poise) find_poise; PID=$POISE_PID ;;
    sway) PID=$(pgrep -u "$UID_" -x sway | head -n1) ;;
    *) echo "usage: $0 [poise|sway]" >&2; exit 2 ;;
esac
OUT=$(outdir "idle-$which")
sample() {  # one line of JSON for $PID
    "$PY" - "$PID" <<'PY'
import json, os, sys
pid = sys.argv[1]
stat = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
tick = os.sysconf("SC_CLK_TCK")
status = dict(l.split(":", 1) for l in open(f"/proc/{pid}/status"))
pss = next(int(l.split()[1]) for l in open(f"/proc/{pid}/smaps_rollup") if l.startswith("Pss:"))
gpu, seen = 0, set()
for fd in os.listdir(f"/proc/{pid}/fdinfo"):
    try:
        lines = open(f"/proc/{pid}/fdinfo/{fd}").read().splitlines()
    except OSError:
        continue
    f = dict(l.split(":", 1) for l in lines if ":" in l)
    cid = (f.get("drm-pdev", "").strip(), f.get("drm-client-id", "").strip())
    if not cid[1] or cid in seen:
        continue
    seen.add(cid)
    def kib(prefix):
        return sum(int(v.split()[0]) for k, v in f.items() if k.startswith(prefix) and v.strip().endswith("KiB"))
    gpu += kib("drm-total-") - kib("drm-purgeable-")
print(json.dumps({
    "cpu_s": (int(stat[11]) + int(stat[12])) / tick,
    "wakeups": int(status["voluntary_ctxt_switches"]) + int(status["nonvoluntary_ctxt_switches"]),
    "pss_kib": pss, "gpu_kib": gpu,
}))
PY
}
echo "$which pid $PID ($(readlink /proc/$PID/exe)), idle 120 s from $(date +%T); please do not touch the laptop" \
    | tee "$OUT/run.txt"
a=$(sample); sleep 120; b=$(sample)
"$PY" -c '
import json, sys
a, b = json.loads(sys.argv[1]), json.loads(sys.argv[2])
print(json.dumps({"compositor": sys.argv[3],
    "cpu_ms_per_s": round((b["cpu_s"] - a["cpu_s"]) * 1000 / 120, 2),
    "wakeups_per_s": round((b["wakeups"] - a["wakeups"]) / 120, 1),
    "pss_mib": round(b["pss_kib"] / 1024, 1), "gpu_mib": round(b["gpu_kib"] / 1024, 1)}))' \
    "$a" "$b" "$which" | tee "$OUT/idle.json"
pw=$(present_watch 2>/dev/null) && as_user timeout 40 "$pw" --skip-s 2 --for-s 15 \
    --log "$OUT/present.csv" > "$OUT/present.json" && cat "$OUT/present.json" || true
chown -R "$U" "$OUT" 2>/dev/null || true
echo "saved in $OUT"
