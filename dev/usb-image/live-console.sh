#!/usr/bin/env bash
# What somebody sees on a text console of the image. The first console starts Poise and comes back
# here when it ends. Digits, since they are in one place on every keyboard.
set -uo pipefail

here="$(tty)"
case "$here" in
    /dev/tty[0-9]* | /dev/ttyS*) ;;
    *) exit 0 ;; # A terminal in the session.
esac
next="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/live-next"

run_poise() {
    local bin="$LIVE_SHARE/$1/bin"
    echo "Starting Poise. If the screen stays black for two minutes, press Ctrl+Alt+F2."
    LIVE_BUILD="$1" PATH="$bin:$PATH" POISE_BIN="$bin/poise" POISE_HOST_BIN="$bin/poise-host" \
        POISE_HOST_START_LIMIT=90 systemd-cat -t poise-session "$bin/poise-session"
}

# Starts build $1 on the first console, in place of what runs there.
start() {
    if [[ "$here" == /dev/tty1 ]]; then
        run_poise "$1"
        return
    fi
    # Only those that run now: the first console starts the next Poise as soon as they are gone.
    local old
    mapfile -t old < <(pgrep -x poise-host; pgrep -f 'bin/poise-session|poise.* --drm')
    echo "$1" >"$next"
    if ((${#old[@]})); then
        pkill -TERM -x poise-host || true
        for _ in {1..20}; do
            kill -0 "${old[@]}" 2>/dev/null || break
            sleep 0.5
        done
        # They did not listen.
        kill -KILL "${old[@]}" 2>/dev/null || true
    fi
    chvt 1 2>/dev/null || echo "Press Ctrl+Alt+F1 to go there."
}

[[ "$here" != /dev/tty1 ]] || start "${LIVE_BUILD:-try}"
while true; do
    if [[ "$here" == /dev/tty1 && -s "$next" ]]; then
        build="$(<"$next")"
        : >"$next"
        start "$build"
        continue
    fi
    cat <<END

  Poise from a USB stick. Nothing on this computer's disks changes.
  Type a digit and press Enter.

    1  Start the Poise to try ($LIVE_TRY_NAME)
    2  Start the Poise to go back to ($LIVE_MAIN_NAME)
    3  Look at the report and save it on the stick
    4  A shell
    5  Turn the computer off, then pull the stick out

  Poise is on the first screen: Ctrl+Alt+F1. This menu is also on Ctrl+Alt+F2.

END
    # The first console looks up now and then: another one may ask it to start Poise.
    choice=
    while [[ -z "$choice" ]]; do
        read -r -t 1 choice
        status=$?
        ((status == 0 || status > 128)) || exit 0
        [[ "$here" != /dev/tty1 || ! -s "$next" ]] || break
        ((status != 0)) || [[ -n "$choice" ]] || break
    done
    case "$choice" in
        1) start try ;;
        2) start main ;;
        3) live-report ;;
        4) echo "Type exit to come back."; LIVE_SHELL=1 bash -i ;;
        5) systemctl poweroff ;;
    esac
done
