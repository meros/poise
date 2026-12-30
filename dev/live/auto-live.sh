#!/usr/bin/env bash
# Developer tool: puts a tested commit of main on the developer's own computer. Users do not need it (docs/INSTALL.md).
#
# Moves this computer to the newest tested commit of main, without a press, when a timer runs it every
# few minutes. dev/live/README.md has the timer, and says how to stop it.
#
#   dev/live/auto-live.sh                  one look: install what is new, or say why not
#   dev/live/auto-live.sh --again COMMIT   forget that COMMIT failed or was installed
#
# live.sh, beside it, decides whether a commit may be installed, and installs it. This decides when:
# - The tests and the package first (`live.sh --stage`), which change nothing and may run while the
#   screen is locked. Not on battery.
# - The install and the switch only while the screen is unlocked and not shared, because a switch ends
#   screen sharing, and while NixOS does not switch to a new system. Not in the first half minute after the unlock, and for up to ten minutes not while
#   the computer is short of memory.
# - A commit that is ready stays ready until a newer one is. At the unlock the newest ready one is
#   installed at once, and the preparation of a newer one stops and starts again after it.
# - Each commit is installed once. After a failed switch the profile goes back too, and the commit is
#   left alone until main moves. So is one that you left with `poise-host ctl back`.
#
# It does nothing while ~/.config/poise/no-auto-live or no-host exists, while the session runs a
# trial build (`ctl switch -- ...`), or when the installed Poise is not a commit of main.
#
# Environment, for its test: POISE_AUTO_LIVE_WAIT, _POLL, _SETTLE and _BUSY, in seconds, and
# POISE_AUTO_LIVE_PRESSURE, a file such as /proc/pressure/memory.
set -euo pipefail

say() { echo "auto-live: $*"; }
# Nothing to do now. The timer looks again.
rest() { say "$*"; exit 0; }
# The comment at the top of this file.
help() { sed -n '2,/^[^#]/s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"; }

main() {
    case "${1:-}" in -h | --help) help; return ;; esac
    local here common
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    common="$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)"
    CHECKOUT="$(dirname "$common")"
    PROFILE="$HOME/.nix-profile"
    CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/poise"
    # One file for each commit: `live`, `failed: why`, `1 attempt` or `again`. And `ready`: the newest
    # commit that is prepared, and the installed one that its switch was tested from.
    STATE="${XDG_STATE_HOME:-$HOME/.local/state}/poise/auto-live"
    mkdir -p "$STATE"

    if [[ "${1:-}" == --again && $# == 2 ]]; then
        local again
        again="$(git -C "$CHECKOUT" rev-parse --verify "$2^{commit}")"
        echo again >"$STATE/$again"
        return
    fi
    [[ $# == 0 ]] || { echo "usage: dev/live/auto-live.sh [--again COMMIT]" >&2; exit 2; }

    exec 9>"$STATE/lock"
    flock -n 9 || rest "another one is at work"

    local why
    why="$(paused)" && rest "$why"

    local installed sha hold=""
    installed="$(installed_commit)"
    [[ -n "$installed" ]] || rest "the profile's Poise does not come from $CHECKOUT"
    git -C "$CHECKOUT" fetch --quiet origin main || rest "GitHub does not answer"
    git -C "$CHECKOUT" merge-base --is-ancestor "$installed" origin/main \
        || rest "the installed ${installed:0:12} is not on main"
    [[ "$(git -C "$CHECKOUT" rev-parse origin/main)" != "$installed" ]] || rest "up to date"

    sha="$(newest_passed "$installed")" || rest "GitHub does not answer"
    [[ -n "$sha" ]] || rest "no newer commit has passed on GitHub"
    case "$(record "$sha")" in
        live) rest "${sha:0:12} was installed before; waiting for main to move" ;;
        failed*) hold="${sha:0:12} $(record "$sha"); waiting for main to move" ;;
    esac
    if [[ -z "$hold" && ! -e "$common/poise-passed-here/$sha" ]] && ! systemd-ac-power; then
        hold="on battery: the tests of ${sha:0:12} wait"
    fi

    READY="$(ready_after "$installed")"
    PREPARING=""
    if [[ "$READY" != "$sha" ]]; then
        [[ -z "$hold" || -n "$READY" ]] || rest "$hold"
        if [[ -n "$hold" ]]; then say "$hold"; else prepare "$sha"; fi
    fi
    if [[ -z "$READY" ]]; then
        prepared "$installed" || exit 1
        [[ -n "$READY" ]] || exit 0
    fi
    wait_for_calm "$installed"
    [[ "$(installed_commit)" == "$installed" ]] || rest "somebody else installed a Poise meanwhile"

    # Ready no more, whatever comes of it: one that cannot be installed must not stop the
    # preparation of the next one again and again.
    sha="$READY"
    rm -f "$STATE/ready"
    local generation code=0
    generation="$(profile_generation)"
    "$here/live.sh" "$sha" 9>&- || code=$?
    if [[ $code == 0 ]]; then
        echo live >"$STATE/$sha"
        say "${sha:0:12} is live"
        tell low "Poise was updated" "$(git -C "$CHECKOUT" log -1 --format=%s "$sha")"
    elif [[ "$(profile_generation)" == "$generation" ]]; then
        [[ $code != 2 ]] || rest "${sha:0:12} cannot be installed now"
        attempt_failed "$sha" "it could not be installed"
        exit 1
    else
        # A lock in between, not a failure, is 2. Else the host has gone back to the build before.
        [[ $code == 2 ]] || failed "$sha" "the session did not move to it"
        # The next login must not start a build that the session does not run.
        [[ "$(installed_commit)" != "$sha" ]] || nix profile rollback --to "$generation"
        [[ $code != 2 ]] || rest "the screen was locked before the session moved to ${sha:0:12}"
        exit 1
    fi
}

# The commit that is ready to replace $1. One that was tested from another build does not count, so
# after a rollback by hand no older one comes back either.
ready_after() {
    local sha="" from=""
    read -r sha from 2>/dev/null <"$STATE/ready" || true
    [[ "$from" != "$1" ]] || echo "$sha"
}

# Starts the slow part for commit $1. In a process group of its own, to stop all of it.
prepare() {
    PREPARING="$1"
    say "preparing ${1:0:12}"
    setsid "$(dirname "${BASH_SOURCE[0]}")/live.sh" --stage "$1" 9>&- &
    PREPARER=$!
    trap stop_preparing EXIT
}

# The end of that part, which it waits for. Fails when the commit did. $1 is the installed commit.
prepared() {
    local sha="$PREPARING" code=0
    wait "$PREPARER" || code=$?
    PREPARING=""
    case $code in
        0) READY="$sha"; echo "$sha $1" >"$STATE/ready" ;;
        2) say "${sha:0:12} cannot be prepared now" ;;
        *) attempt_failed "$sha" "its tests on this computer did not pass"; return 1 ;;
    esac
}

# Its tests are of a switch from the build that is installed now, so they start again after an install.
stop_preparing() {
    [[ -n "$PREPARING" ]] || return 0
    say "the preparation of ${PREPARING:0:12} stops, and starts again later"
    PREPARING=""
    kill -TERM -- "-$PREPARER" 2>/dev/null || true
    # The tests clean up after themselves.
    for _ in {1..150}; do
        kill -0 -- "-$PREPARER" 2>/dev/null || break
        sleep 0.2
    done
    kill -KILL -- "-$PREPARER" 2>/dev/null || true
    wait "$PREPARER" 2>/dev/null || true
}

record() { cat "$STATE/$1" 2>/dev/null || true; }

# Says why nothing may be installed at all, or fails.
paused() {
    local file status
    for file in no-auto-live no-host; do
        [[ ! -e "$CONFIG/$file" ]] || { echo "paused by $CONFIG/$file"; return; }
    done
    status="$(host_status)" || { echo "no session under poise-host"; return; }
    [[ "$(jq -r '.given[0]' <<<"$status")" == "$PROFILE/bin/poise" ]] \
        || { echo "the session runs a trial build"; return; }
    return 1
}

# The state of the running session's host, as JSON.
host_status() {
    local socket
    for socket in "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"/wayland-*.host; do
        [[ -S "$socket" ]] || continue
        timeout 5 "$PROFILE/bin/poise-host" --admin-socket "$socket" ctl status 2>/dev/null && return
    done
    return 1
}

installed_commit() {
    nix profile list --json | jq -r --arg from "git+file://$CHECKOUT" \
        '.elements.poise | select(.originalUrl == $from) | .url | capture("[?&]rev=(?<rev>[0-9a-f]{40})").rev'
}

# profile-12-link: 12.
profile_generation() {
    local link
    link="$(readlink "$(readlink "$PROFILE")")"
    link="${link%-link}"
    echo "${link##*-}"
}

# The newest commit of main after $1 for which the newest run of both workflows passed. live.sh asks
# again; this only spares it the commits that cannot be installed.
newest_passed() {
    local runs passed sha
    runs="$(cd "$CHECKOUT" && gh run list --branch main --limit 100 \
        --json headSha,workflowName,event,status,conclusion,createdAt)" || return
    passed="$(jq -r '[.[] | select(.event != "pull_request")] | group_by(.headSha)[]
        | select([("Checks", "Main") as $name | map(select(.workflowName == $name)) | sort_by(.createdAt)
            | last | . != null and .status == "completed" and .conclusion == "success"] | all)
        | .[0].headSha' <<<"$runs")" || return
    while read -r sha; do
        if grep -qx "$sha" <<<"$passed"; then echo "$sha"; return; fi
    done < <(git -C "$CHECKOUT" rev-list --first-parent "$1..origin/main")
}

# Whether a switch disturbs nobody now. What cannot be read counts as no.
calm() {
    host_status | jq -e '.locked == false and (.lock // "unlocked") == "unlocked"
        and .ready and (.switching | not) and .seat.active' >/dev/null || return
    # Screen sharing, and recorders that use the portal: a video stream that runs.
    pw-dump 2>/dev/null | jq -e 'any(.[]; .type == "PipeWire:Interface:Node" and .info.state == "running"
        and ((.info.props["media.class"] // "") | contains("Video"))) | not' >/dev/null || return
    # Records without PipeWire.
    ! pgrep -x -u "$(id -u)" wf-recorder >/dev/null || return
    # NixOS switches to a new system, by the first 15 letters of the program's name. It restarts parts of
    # the desktop too, and one such moment was among those that froze the screen for 5 s.
    ! pgrep -x '\.switch-to-conf|switch-to-confi' >/dev/null
}

# Whether tasks wait for memory for more than a twentieth of the time. Such a switch froze the screen
# for 5 s: the graphics driver held its locks while pictures came back from swap. A high load alone does
# no harm: 0.7 s at a load of 52.
short_of_memory() {
    awk '$1 == "some" { split($2, a, "="); found = a[2] > 5 } END { exit !found }' \
        "${POISE_AUTO_LIVE_PRESSURE:-/proc/pressure/memory}" 2>/dev/null
}

# Until it has been calm for a while, so not right after the unlock, when everything wakes up, and until
# the memory has recovered. That wait has an end: a computer that is always busy gets its updates too.
# Gives up when the screen stays locked, so that a night still prepares the commits that come. While one
# is prepared it goes on, and takes that one when it is ready first. $1 is the installed commit.
wait_for_calm() {
    local poll="${POISE_AUTO_LIVE_POLL:-2}" until=$((SECONDS + ${POISE_AUTO_LIVE_WAIT:-1200}))
    local settle="${POISE_AUTO_LIVE_SETTLE:-30}" busy="${POISE_AUTO_LIVE_BUSY:-600}" since="" said="" why
    while true; do
        if [[ -n "$PREPARING" ]] && ! kill -0 "$PREPARER" 2>/dev/null; then
            # A failure is recorded, and the one that was ready before is still there.
            prepared "$1" || true
            until=$((SECONDS + ${POISE_AUTO_LIVE_WAIT:-1200}))
        fi
        if ! calm; then
            why="${READY:0:12} is ready; waiting until the screen is unlocked and not shared, and no system update switches"
            since=""
            [[ -n "$PREPARING" ]] || ((SECONDS < until)) || rest "still locked or shared, or a system update switches"
        else
            since="${since:-$SECONDS}"
            if ((SECONDS - since < settle)); then
                why=""
            elif [[ -n "$PREPARING" ]]; then
                # It would take much of the memory too.
                stop_preparing
                until=$((SECONDS + ${POISE_AUTO_LIVE_WAIT:-1200}))
                continue
            elif ! short_of_memory; then
                break
            elif ((SECONDS - since >= busy)); then
                say "still short of memory; it goes on now"
                break
            else
                why="${READY:0:12} is ready; waiting because the computer is short of memory"
            fi
        fi
        [[ -z "$why" || "$why" == "$said" ]] || say "$why"
        said="${why:-$said}"
        sleep "$poll"
    done
    # It may have been a while.
    why="$(paused)" && rest "$why"
    return 0
}

# The network can be the reason, or a computer under load: one more attempt.
attempt_failed() {
    if [[ "$(record "$1")" == "1 attempt" ]]; then failed "$1" "$2, twice"; return; fi
    echo "1 attempt" >"$STATE/$1"
    say "${1:0:12}: $2; one more attempt"
}

failed() {
    echo "failed: $2" >"$STATE/$1"
    say "${1:0:12} failed: $2"
    tell critical "Poise was not updated" \
        "${1:0:12}: $2. You keep the build you have until main moves. Log: journalctl --user -u poise-auto-live"
}

tell() { notify-send --app-name Poise --icon poise --urgency "$1" "$2" "$3" 9>&- || true; }

# In a function, so that bash has read all of it before live.sh moves the checkout.
main "$@"
exit
