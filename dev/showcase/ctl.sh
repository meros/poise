#!/bin/bash
# Runs inside the sandbox as a client of Poise: takes the commands of `rig.sh in`.
touch /ctl/ready
while true; do
    for f in /ctl/*.cmd; do
        [[ -e "$f" ]] || continue
        b=${f%.cmd}; mv "$f" "$b.run"
        (timeout 110 bash "$b.run" > "$b.out" 2>&1 < /dev/null; echo $? > "$b.done") &
    done
    sleep .03
done
