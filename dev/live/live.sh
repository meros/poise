#!/usr/bin/env bash
# Developer tool: puts a tested commit of main on the developer's own computer. Users do not need it (docs/INSTALL.md).
#
# Installs a commit of main in the Nix profile and moves the running session to it. Apps stay open.
# dev/live/README.md says what it needs and what it changes.
#
#   dev/live/live.sh COMMIT           at most a minute when all has passed
#   dev/live/live.sh --ask COMMIT     only say whether it may be installed. Changes nothing
#   dev/live/live.sh --stage COMMIT   all the slow work: the checks and the package. Installs nothing
#
# Exit 0: done. 1: this commit failed, do not try it again. 2: refused, a later try may work.
#
# It installs a commit that has passed, and no other:
# - on GitHub, the workflows Checks and Main, for exactly this commit;
# - on this computer, `dev/gate.sh --here`, from the Poise that is installed. It runs now if it has
#   not. To save the time, start it right after the merge, while GitHub works.
#
# The package is built here, or copied from another computer that has it (POISE_LIVE_FROM). Settings
# are variables, from the environment or from ~/.config/poise/dev-live.conf:
#   POISE_LIVE_FROM   a Nix store, such as ssh://builder. Its packages are taken without a signature
#   POISE_LIVE_WAIT   how many seconds to wait for the unlock (3000)
# Back: `poise-host ctl back`, and `nix profile rollback`.
set -euo pipefail

# A command that another program starts can have neither. The session's own values stay.
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

say() { echo "live: $*"; }
refuse() { echo "live: $*" >&2; exit 2; }
# The comment at the top of this file.
help() { sed -n '2,/^[^#]/s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"; }

# The environment wins over the file, which is shell.
settings() {
    local file="${XDG_CONFIG_HOME:-$HOME/.config}/poise/dev-live.conf" from="${POISE_LIVE_FROM-unset}" wait="${POISE_LIVE_WAIT-unset}"
    [[ -e "$file" ]] || return 0
    # shellcheck source=/dev/null
    source "$file"
    [[ "$from" == unset ]] || POISE_LIVE_FROM="$from"
    [[ "$wait" == unset ]] || POISE_LIVE_WAIT="$wait"
}

main() {
    local mode=install
    case "${1:-}" in
        -h | --help) help; return ;;
        --ask) mode=ask; shift ;;
        --stage) mode=stage; shift ;;
    esac
    [[ $# == 1 && "$1" != -* ]] || refuse "usage: dev/live/live.sh [--ask|--stage] COMMIT"

    local here common checkout sha
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
    settings
    common="$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)"
    checkout="$(dirname "$common")"
    if [[ $mode != ask ]]; then
        exec 8>"$common/poise-live.lock"
        flock -n 8 || refuse "another dev/live/live.sh is running"
    fi
    git -C "$checkout" fetch --quiet origin main || refuse "GitHub does not answer"
    sha="$(git -C "$checkout" rev-parse --verify --quiet "$1^{commit}")" || refuse "no commit $1"
    git -C "$checkout" merge-base --is-ancestor "$sha" origin/main || refuse "${sha:0:12} is not on main at GitHub"

    local installed store
    installed="$(readlink -f "$HOME/.nix-profile/bin/poise")" || refuse "no Poise in the Nix profile"
    installed="$(dirname "$(dirname "$installed")")"
    store="$(nix eval --raw "git+file://$checkout?rev=$sha#poise.outPath")"

    passed_on_github "$checkout" "$sha"
    if [[ $mode == ask ]]; then
        [[ -e "$common/poise-passed-here/$sha" ]] || refuse "dev/gate.sh --here has not passed on ${sha:0:12}"
        say "${sha:0:12} may be installed"
        return
    fi

    # The profile follows the branch main of the checkout, so that has to stand on the commit.
    [[ "$(git -C "$checkout" symbolic-ref --short HEAD)" == main ]] || refuse "$checkout is not on main"
    git -C "$checkout" merge-base --is-ancestor main "$sha" || refuse "main in $checkout is newer than ${sha:0:12}"

    if [[ "$installed" != "$store" ]]; then
        # A pass from another old build says nothing about the switch from this one.
        local from=""
        from="$(cat "$common/poise-passed-here/$sha" 2>/dev/null || true)"
        if [[ "$from" != "$installed"/* ]]; then
            say "the checks for this computer"
            POISE_OLD="$installed/bin/poise" "$here/dev/gate.sh" --here "$sha"
        fi
        fetch "$store" "$checkout" "$sha"
    fi
    if [[ $mode == stage ]]; then
        say "${sha:0:12} is ready: $store"
        return
    fi
    # Before anything changes: a night behind the lock screen must not leave a new Poise in the
    # profile and the old one in the session.
    local socket
    socket="$(host_socket)"
    [[ -z "$socket" ]] || wait_for_unlock "$socket"
    git -C "$checkout" merge --quiet --ff-only "$sha"
    nix profile upgrade poise
    [[ "$(readlink -f "$HOME/.nix-profile/bin/poise")" == "$store/bin/poise" ]] \
        || { echo "live: FAIL: the profile has $(readlink -f "$HOME/.nix-profile/bin/poise"), not $store" >&2; exit 1; }
    say "installed $store"
    # The bus starts poise-portal by its path in the store, which it read when the session began.
    busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig \
        >/dev/null || say "the session bus did not read its services again: the next login does"
    switch "$store" "$socket"
}

# Each workflow's newest run for the commit on main. A pull request can come from anybody.
passed_on_github() {
    local runs name state
    runs="$(cd "$1" && gh run list --commit "$2" --branch main --limit 50 --json workflowName,event,status,conclusion,createdAt)" \
        || refuse "GitHub does not answer"
    for name in Checks Main; do
        state="$(jq -r --arg name "$name" '[.[] | select(.workflowName == $name and .event != "pull_request")]
            | sort_by(.createdAt) | last | if . == null then "not run" else "\(.status) \(.conclusion)" end' <<<"$runs")"
        [[ "$state" == "completed success" ]] || refuse "$name on ${2:0:12}: $state. A newer commit may have passed"
    done
    say "GitHub passed ${2:0:12}"
}

# Package $1 of commit $3 into the store. The link keeps it from garbage collection until the next.
fetch() {
    local from="${POISE_LIVE_FROM:-}"
    # Unsigned: it is the developer's own computer, named in the settings.
    if nix path-info "$1" >/dev/null 2>&1; then
        say "the package is here"
    elif [[ -n "$from" ]] && NIX_SSHOPTS="-o BatchMode=yes -o ConnectTimeout=5" \
        timeout 120 nix copy --no-check-sigs --substitute-on-destination --from "$from" "$1"; then
        say "the package came from $from"
    else
        say "the package is built here"
    fi
    nix build --out-link "$common/poise-live" "git+file://$2?rev=$3#poise"
}

HOST="$HOME/.nix-profile/bin/poise-host"

# The socket of the running session's host. Nothing when there is none.
host_socket() {
    local s
    for s in "$XDG_RUNTIME_DIR"/wayland-*.host; do
        if [[ -S "$s" ]] && "$HOST" --admin-socket "$s" ctl status >/dev/null 2>&1; then
            echo "$s"
            return
        fi
    done
}

locked() { [[ "$("$HOST" --admin-socket "$1" ctl status | jq -r .locked)" == true ]]; }

# Whatever started this may stop it after an hour, so this gives up before that.
wait_for_unlock() {
    local until=$((SECONDS + ${POISE_LIVE_WAIT:-3000})) said=0
    while locked "$1"; do
        [[ $said == 1 ]] || say "the screen is locked; it goes on after the unlock"
        said=1
        [[ $SECONDS -lt $until ]] || refuse "still locked, and the session is as it was: run this again"
        sleep 2
    done
}

# Move the session under the host at $2 to $1.
switch() {
    local want="$1" socket="$2" reply pid
    if [[ -z "$socket" ]]; then
        say "no session under poise-host: the next login has it"
        return
    fi
    # Locked again since: an older host refuses then.
    while ! reply="$("$HOST" --admin-socket "$socket" ctl switch 2>&1)"; do
        locked "$socket" || { echo "live: FAIL: not switched: $reply" >&2; exit 1; }
        wait_for_unlock "$socket"
    done
    pid="$("$HOST" --admin-socket "$socket" ctl status | jq -r .poise_pid)"
    [[ "$(readlink -f "/proc/$pid/exe")" == "$want"/* ]] || { echo "live: FAIL: the session runs $(readlink -f "/proc/$pid/exe")" >&2; exit 1; }
    say "LIVE: the session runs $want"
}

# In a function, so that bash has read all of it before a merge can change this file.
main "$@"
exit
