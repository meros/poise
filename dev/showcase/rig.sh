#!/usr/bin/env bash
# A desktop of its own for pictures of Poise with other shells: a sandbox with no network, a user
# named demo, the programs of env.nix, and an offscreen Poise.
#
#   rig.sh start <name> [poise options]   start it with the home folder <work>/s-<name>/home
#   rig.sh in <name> '<commands>'         run commands inside, and print what they say
#   rig.sh stop <name>
#
# SHOW_WORK is the work folder: env (built from env.nix) and assets (wallpapers, books, music).
# POISE_BIN is the bin folder of the Poise in the pictures, or that of the installed one.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
: "${SHOW_WORK:?set SHOW_WORK to the work folder}"
poise_bin="${POISE_BIN:-$(dirname "$(readlink -f "$(command -v poise)")")}"
cmd=$1 name=$2; shift 2
dir="$SHOW_WORK/s-$name"
env="$(readlink -f "$SHOW_WORK/env")"

case $cmd in
start)
    mkdir -p "$dir"/{home/.config,run,ctl}; chmod 700 "$dir/run"
    rm -rf "$dir"/ctl/*
    printf 'root:x:0:0:root:/root:/bin/sh\ndemo:x:%s:%s:Demo:/home/demo:%s\n' \
        "$(id -u)" "$(id -g)" "$env/bin/bash" > "$dir/passwd"
    printf 'demo:x:%s:\n' "$(id -g)" > "$dir/group"
    gl=(); [[ -e /run/opengl-driver ]] && gl=(--ro-bind /run/opengl-driver /run/opengl-driver)
    # The system's own programs, fonts, icons and settings stay out: only env.nix is inside.
    setsid nohup timeout 30m env -i "$env/bin/bwrap" --die-with-parent --unshare-pid --unshare-ipc \
        --unshare-uts --unshare-net --hostname demo \
        --ro-bind /nix /nix --ro-bind /sys /sys --tmpfs /sys/class/power_supply --proc /proc --dev /dev --dev-bind /dev/dri /dev/dri \
        --tmpfs /tmp --tmpfs /run "${gl[@]}" --tmpfs /etc --symlink "$env/bin" /bin --dir /usr/bin \
        --symlink "$env/bin/env" /usr/bin/env --symlink "$env/share" /usr/share \
        --ro-bind "$dir/passwd" /etc/passwd --ro-bind "$dir/group" /etc/group \
        --symlink /usr/share/zoneinfo/UTC /etc/localtime \
        --ro-bind "$here" /show --ro-bind "$here/../../docs" /doc --ro-bind "$SHOW_WORK/assets" /assets --ro-bind "$poise_bin" "$poise_bin" \
        --bind "$dir/home" /home/demo --bind "$dir/run" /run/user/demo --bind "$dir/ctl" /ctl \
        --setenv HOME /home/demo --setenv USER demo --setenv LOGNAME demo --setenv SHELL /bin/bash \
        --setenv LANG C.UTF-8 --setenv XDG_RUNTIME_DIR /run/user/demo \
        --setenv XDG_CONFIG_HOME /home/demo/.config --setenv XDG_STATE_HOME /home/demo/.local/state \
        --setenv XDG_CACHE_HOME /home/demo/.cache --setenv XDG_DATA_HOME /home/demo/.local/share \
        --setenv XDG_DATA_DIRS "/show/data:$env/share" --setenv FONTCONFIG_FILE /show/fonts.conf \
        --setenv XDG_CURRENT_DESKTOP sway --setenv XDG_SESSION_TYPE wayland \
        --setenv WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS 1 --setenv GSETTINGS_BACKEND keyfile \
        --setenv XCURSOR_PATH "$env/share/icons" --setenv XCURSOR_THEME Adwaita --setenv XCURSOR_SIZE 24 \
        --setenv DBUS_SYSTEM_BUS_ADDRESS unix:path=/nonexistent --setenv POISE_LOG_JOURNAL 0 \
        --setenv TZ "${SHOW_TZ:-UTC}" --setenv PATH "$poise_bin:$env/bin" --chdir /home/demo \
        dbus-run-session --config-file="$env/share/dbus-1/session.conf" -- /show/inner.sh "$@" \
        > "$dir/log" 2>&1 &
    echo $! > "$dir/pid"
    for _ in $(seq 600); do [[ -e "$dir/ctl/ready" ]] && break; sleep .1; done
    [[ -e "$dir/ctl/ready" ]] || { echo "rig: $name did not start"; tail -20 "$dir/log"; exit 1; } ;;
in)
    id=$$.$RANDOM
    printf '%s\n' "$*" > "$dir/ctl/$id.tmp"; mv "$dir/ctl/$id.tmp" "$dir/ctl/$id.cmd"
    for _ in $(seq 2400); do [[ -e "$dir/ctl/$id.done" ]] && break; sleep .05; done
    cat "$dir/ctl/$id.out" 2>/dev/null || true
    [[ -e "$dir/ctl/$id.done" ]] || { echo "rig: no answer in two minutes"; exit 124; } ;;
stop)
    kill "$(cat "$dir/pid")" 2>/dev/null || true; rm -f "$dir"/ctl/* ;;
*) echo "rig: start, in or stop"; exit 2 ;;
esac
