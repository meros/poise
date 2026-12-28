#!/usr/bin/env bash
# Install a commit of main in the Nix profile and move the running session to it. Apps stay open.
#
#   dev/live.sh COMMIT      at most a minute when all has passed
#   dev/live.sh --ask COMMIT   only say whether it may be installed. Changes nothing
#   dev/live.sh --stage COMMIT   all the slow work: the checks and the package. Installs nothing
#
# Exit 0: done. 1: this commit failed, do not try it again. 2: refused, a later try may work.
#
# It installs a commit that has passed, and no other:
# - on GitHub, the workflows Checks and Main, for exactly this commit;
# - on this computer, `dev/gate.sh --here`, from the Poise that is installed. It runs now if it has
#   not. To save the time, start it right after the merge, while GitHub works.
#
# The package comes from the owner's server, which built it for Main, and is built here when the
# server does not have it (POISE_LIVE_FROM, default ssh://meros-server; empty: always here).
# Back: `poise-host ctl back`, and `nix profile rollback`.
set -euo pipefail

say() { echo "live: $*"; }
refuse() { echo "live: $*" >&2; exit 2; }

main() {
    local mode=install
    case "${1:-}" in
        --ask) mode=ask; shift ;;
        --stage) mode=stage; shift ;;
    esac
    [[ $# == 1 && "$1" != -* ]] || refuse "usage: dev/live.sh [--ask|--stage] COMMIT"

    local here common checkout sha
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    common="$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)"
    checkout="$(dirname "$common")"
    if [[ $mode != ask ]]; then
        exec 8>"$common/poise-live.lock"
        flock -n 8 || refuse "another dev/live.sh is running"
    fi
    git -C "$checkout" fetch --quiet origin main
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
    git -C "$checkout" merge --quiet --ff-only "$sha"
    nix profile upgrade poise
    [[ "$(readlink -f "$HOME/.nix-profile/bin/poise")" == "$store/bin/poise" ]] \
        || { echo "live: FAIL: the profile has $(readlink -f "$HOME/.nix-profile/bin/poise"), not $store" >&2; exit 1; }
    say "installed $store"
    # The bus starts poise-portal by its path in the store, which it read when the session began.
    busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig \
        >/dev/null || say "the session bus did not read its services again: the next login does"
    switch "$store"
}

# Each workflow's newest run for the commit on main. A pull request can come from anybody.
passed_on_github() {
    local runs name state
    runs="$(cd "$1" && gh run list --commit "$2" --branch main --limit 50 --json workflowName,event,status,conclusion,createdAt)"
    for name in Checks Main; do
        state="$(jq -r --arg name "$name" '[.[] | select(.workflowName == $name and .event != "pull_request")]
            | sort_by(.createdAt) | last | if . == null then "not run" else "\(.status) \(.conclusion)" end' <<<"$runs")"
        [[ "$state" == "completed success" ]] || refuse "$name on ${2:0:12}: $state. A newer commit may have passed"
    done
    say "GitHub passed ${2:0:12}"
}

# Package $1 of commit $3 into the store. The link keeps it from garbage collection until the next.
fetch() {
    local from="${POISE_LIVE_FROM-ssh://meros-server}"
    # Unsigned, but over ssh from the owner's own server.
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

# Until the session runs $1. An older host refuses while the screen is locked: then after the unlock.
switch() {
    local want="$1" socket="" s host="$HOME/.nix-profile/bin/poise-host" reply deadline=$((SECONDS + 3000))
    for s in "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"/wayland-*.host; do
        [[ -S "$s" ]] && "$host" --admin-socket "$s" ctl status >/dev/null 2>&1 && socket="$s"
    done
    if [[ -z "$socket" ]]; then
        say "no session under poise-host: the next login has it"
        return
    fi
    while ! reply="$("$host" --admin-socket "$socket" ctl switch 2>&1)"; do
        [[ "$("$host" --admin-socket "$socket" ctl status | jq -r .locked)" == true && $SECONDS -lt $deadline ]] \
            || { echo "live: FAIL: not switched: $reply" >&2; exit 1; }
        say "the screen is locked; it switches after the unlock"
        while [[ "$("$host" --admin-socket "$socket" ctl status | jq -r .locked)" == true && $SECONDS -lt $deadline ]]; do
            sleep 2
        done
    done
    local pid
    pid="$("$host" --admin-socket "$socket" ctl status | jq -r .poise_pid)"
    [[ "$(readlink -f "/proc/$pid/exe")" == "$want"/* ]] || { echo "live: FAIL: the session runs $(readlink -f "/proc/$pid/exe")" >&2; exit 1; }
    say "LIVE: the session runs $want"
}

# In a function, so that bash has read all of it before a merge can change this file.
main "$@"
exit
