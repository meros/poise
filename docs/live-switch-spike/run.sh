#!/usr/bin/env bash
# usage: run.sh <name> <app cmd...>   (run through isolated-session.sh)
set -u; S=$(dirname "$(readlink -f "$0")"); name=$1; shift; O=$S/out-$name; rm -rf "$O"; mkdir -p "$O"
export POISE_LOG_JOURNAL=0 POISE_LOG_FILE=0 POISE_SYSTEMD_SESSION=0 XDG_STATE_HOME=$O/state
: >"$O/empty.toml"
A=$XDG_RUNTIME_DIR/ai.sock
start(){ setsid "$S/poise" --offscreen --no-startup --config "$O/empty.toml" --socket back --ipc-socket "$XDG_RUNTIME_DIR/ipc.sock" --ai-socket "$A" >"$O/poise$1.log" 2>&1 & P=$!; }
shot(){ WAYLAND_DISPLAY=back /nix/store/aya99332jpdk7hkd751v579aax1p0laz-grim-1.5.0/bin/grim "$O/$1.png" || true; }
ctl(){ "$S/poisectl" --ai-socket "$A" ai "$@"; }
win(){ "$S/poisectl" -s "$XDG_RUNTIME_DIR/ipc.sock" -t get_tree | python3 -c 'import json,sys
def w(n):
    if n.get("pid"):print(n["id"],n.get("app_id"),n.get("name"),n["rect"])
    for c in n.get("nodes",[])+n.get("floating_nodes",[]):w(c)
w(json.load(sys.stdin))'; }
start 1; sleep 2
python3 "$S/front.py" "$XDG_RUNTIME_DIR/front" "$XDG_RUNTIME_DIR/back" >"$O/front.log" 2>&1 & F=$!; sleep 1
env WAYLAND_DISPLAY=front "$@" >"$O/app.log" 2>&1 & APP=$!
sleep ${WAIT:-5}
echo "before:"; win; ctl snapshot >"$O/snap1.json"; W=$(python3 -c "import json,re;print(re.search(r'\"window_id\":\s*(\d+)|\"window\":\s*(\d+)',open('$O/snap1.json').read()) )" ); echo "$W"
shot before
for n in ${ROUNDS:-1 2 3}; do
 echo "== kill -9 poise ($P), app pid $APP"; kill -9 $P; wait $P 2>/dev/null; rm -f "$XDG_RUNTIME_DIR"/back*; start $((n+1)); sleep 4
 if kill -0 $APP 2>/dev/null; then echo "APP ALIVE"; else echo "APP DEAD"; fi
 echo "after:"; win
 ctl type 1 "${TYPE:-echo survived \$\$}" >/dev/null 2>&1; ctl key 1 Return >/dev/null 2>&1; sleep 1.5
 shot after-$n
done
cat "$O/front.log"
kill $APP $F $P 2>/dev/null; wait 2>/dev/null
