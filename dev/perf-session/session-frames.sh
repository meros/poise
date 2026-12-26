#!/usr/bin/env bash
# Part A of the sitting (dev/perf-session/README.md), about 20 min with the owner at the laptop.
# Each stage is announced by a notification; the owner does what it says until the next one:
#   idle 3 min, typing 3 min, a video 3 min, dragging windows on both screens 3 min, then lock
#   and unlock three times (4 min). Before and after each stage it saves every output's frame
#   counters from `poisectl debug dump`; at the end it collects the journal's slow-frame and
#   unlock lines of the whole sitting and a present-watch run of 15 s per output.
# Runs as the owner or as root. Changes no setting; at the end the focus is on the last screen.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
find_poise
OUT=$(outdir frames)
NOTIFY=$(tool notify-send || true)
say() {
    echo "$(date +%T) $*" | tee -a "$OUT/stages.txt"
    [ -n "$NOTIFY" ] && as_user "$NOTIFY" -t 15000 "Poise measuring" "$*" || true
}
snap() {  # $1 = label
    ctl debug dump | "$PY" -c '
import json, sys
d = json.load(sys.stdin)
rows = {o["name"]: o["stats"] for g in d["backend"]["gpus"] for o in g["outputs"]}
print(json.dumps({"label": sys.argv[1], "version": d.get("version"), "outputs": rows}))' "$1" \
        >> "$OUT/counters.jsonl"
}
start=$(date '+%Y-%m-%d %H:%M:%S')
if locked; then echo "The session is locked: start this unlocked, at the laptop." >&2; exit 1; fi
say "Starting in 30 s. Stage 1 of 5: leave the laptop idle for 3 minutes (no mouse, no keys)."
sleep 30
for stage in "idle:180:Stage 2 of 5: type in a terminal or an editor for 3 minutes." \
    "typing:180:Stage 3 of 5: play a video (full screen or not) for 3 minutes." \
    "video:180:Stage 4 of 5: drag windows around on both screens for 3 minutes." \
    "drag:180:Stage 5 of 5: lock the screen, wait 10 s, unlock; three times, then wait."; do
    IFS=: read -r name secs next <<< "$stage"
    snap "$name-start"
    sleep "$secs"
    snap "$name-end"
    say "$next"
done
snap "lock-start"
sleep 240
snap "lock-end"
say "Thank you: the rest needs nothing from you (about 1 min)."
for o in $(ctl -t get_outputs | "$PY" -c 'import json,sys; print(" ".join(o["name"] for o in json.load(sys.stdin) if o.get("active")))'); do
    ctl focus output "$o" > /dev/null
    pw=$(present_watch) && as_user timeout 40 "$pw" --skip-s 2 --for-s 15 --log "$OUT/present-$o.csv" \
        > "$OUT/present-$o.json" || true
done
journalctl --since "$start" -o short-precise _PID="$POISE_PID" 2>/dev/null \
    | grep -E 'slow frame|freed the hidden desktop|first frame after|missed' > "$OUT/journal.txt" || true
"$PY" - "$OUT/counters.jsonl" <<'PY' | tee "$OUT/summary.txt"
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
by = {r["label"]: r["outputs"] for r in rows}
keys = ["frames_presented", "vblanks", "missed_vblanks", "gpu_late_flips", "late_flip_events", "flip_timeouts",
        "cursor_only_flips", "direct_scanout_frames"]
for stage in ["idle", "typing", "video", "drag", "lock"]:
    a, b = by.get(stage + "-start"), by.get(stage + "-end")
    if not a or not b:
        continue
    for out in sorted(b):
        d = {k: b[out].get(k, 0) - a.get(out, {}).get(k, 0) for k in keys}
        print(f"{stage:7} {out:8} " + " ".join(f"{k}={v}" for k, v in d.items())
              + f" max_frame_ms={b[out].get('max_frame_ms')}")
PY
chown -R "$U" "$OUT" 2>/dev/null || true
echo "saved in $OUT"
