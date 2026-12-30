#!/usr/bin/env bash
# shoot.sh <scene>...: take the pictures of scenes/<scene>.sh, one after the other. Each has a new
# home folder. The pictures are in <work>/s-<scene>/home/shots, and small ones in <work>/look.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; : "${SHOW_WORK:?}"
mkdir -p "$SHOW_WORK/look"
for scene in "$@"; do
    dir="$SHOW_WORK/s-$scene"
    [[ -d "$dir" ]] && { mkdir -p "$SHOW_WORK/old"; mv "$dir" "$SHOW_WORK/old/$scene-$(date +%s)"; }
    mkdir -p "$dir/home/.config/poise"
    cp "$here/scenes/$scene.conf" "$dir/home/.config/poise/config"
    "$here/rig.sh" start "$scene"
    "$here/rig.sh" in "$scene" "bash /show/scenes/$scene.sh" || true
    "$here/rig.sh" stop "$scene"
    for f in "$dir"/home/shots/*.png; do
        [[ -e "$f" ]] || continue
        "$SHOW_WORK/env/bin/magick" "$f" -resize 1440x -quality 92 "$SHOW_WORK/look/$(basename "$f" .png).jpg"
    done
done
