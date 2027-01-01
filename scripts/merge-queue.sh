#!/usr/bin/env bash
# A merge train: test several pull requests together on the newest main, here instead of on GitHub.
#
#   scripts/merge-queue.sh [-n] <pr>...   main with these pull requests merged in this order
#   scripts/merge-queue.sh [-n] --main    main alone; posts nothing
#   -n   build the train and check format and crate rules, but no clippy, no tests, and post nothing
#
# A tool of the maintainer: you do not need it to contribute. Fyr, the program that merges for the
# maintainer, runs this by itself when a merge waits for checks, or when its checks ran on an older main. It
# takes the file from origin/main at this path and reads the lines that start with "merge-queue:" and
# the words "on main <sha>" in the status, so change neither alone. Fyr finds the pull request that
# breaks a train by running shorter ones, and runs --main to see whether main itself is broken.
#
# A pull request that conflicts, or that is not based on main, is left out and named. The gate is what
# .github/workflows/checks.yml runs: keep the two the same. When it passes, each pull request that did
# not get a new commit meanwhile gets the commit status local/test=success. Nothing is merged or pushed.
#
# One thing GitHub has and this has not: other processors, on which drawing in software rounds a little
# differently, and which have failed a test that passed here. So this prints no line "covers checks.yml",
# with which Fyr would stop GitHub's runs of a train that passed.
#
# It runs the code of the pull requests as you, without a sandbox: name only those you trust.
#
# One train at a time, in one worktree in the git folder (mq-worktree) that keeps its target folder, so
# cargo builds again only what changed. No awk, and flock only if it is there: Fyr's service has a
# short PATH.
set -euo pipefail

# Above this many GB the target folder starts over: cargo never removes old builds.
TARGET_MAX_GB=60

say() { echo "merge-queue: $*"; }

usage() {
    echo "usage: scripts/merge-queue.sh [-n] <pr>... | [-n] --main" >&2
    exit 2
}

main() {
    local dry=0 main_only=0 n
    if [[ "${1:-}" == -n ]]; then dry=1; shift; fi
    if [[ "${1:-}" == --main ]]; then
        main_only=1
        shift
        [[ $# == 0 ]] || usage
    else
        [[ $# -gt 0 ]] || usage
        for n in "$@"; do [[ "$n" =~ ^[1-9][0-9]*$ ]] || usage; done
    fi

    cd "$(git rev-parse --show-toplevel)"
    local common wt repo=""
    common="$(git rev-parse --path-format=absolute --git-common-dir)"
    wt="$common/mq-worktree"

    # The status of a train holds for what lands on main, so not for a stacked pull request.
    local prs=()
    if [[ $main_only == 0 ]]; then
        repo="$(gh repo view --json nameWithOwner -q .nameWithOwner)"
        local open num base found
        open="$(gh pr list --state open --limit 200 --json number,baseRefName \
            -q '.[] | "\(.number) \(.baseRefName)"')"
        for n in "$@"; do
            found=""
            while read -r num base; do [[ "$num" != "$n" ]] || found="$base"; done <<<"$open"
            case "$found" in
                main) prs+=("$n") ;;
                "") say "left out #$n: not an open PR" ;;
                *) say "left out #$n: its base is $found, not main; retarget it to main" ;;
            esac
        done
        [[ ${#prs[@]} -gt 0 ]] || { say "no PR to test" >&2; exit 1; }
    fi

    # Held until this script ends. Builds and tests do not get it (8>&-), so that nothing they leave
    # running can keep it.
    local flock=(flock)
    command -v flock >/dev/null || flock=(nix shell --inputs-from . "nixpkgs#util-linux" -c flock)
    exec 8>>"$common/mq-worktree.lock"
    "${flock[@]}" 8

    git worktree prune
    [[ -d "$wt" ]] || git worktree add --quiet --detach "$wt" HEAD
    cd "$wt"
    # A run that was stopped can leave a half merge or files behind. The target folder is ignored,
    # so it stays.
    git reset --quiet --hard
    git clean --quiet -ffd

    # FETCH_HEAD is this worktree's own. origin/main can move while this runs.
    local main_sha
    git fetch --quiet origin main
    main_sha="$(git rev-parse FETCH_HEAD)"
    git checkout --quiet --detach "$main_sha"
    say "main $main_sha"

    local in=() heads=() conflicts=() head
    for n in ${prs[@]+"${prs[@]}"}; do
        git fetch --quiet origin "pull/$n/head"
        head="$(git rev-parse FETCH_HEAD)"
        if git merge --quiet --no-ff --no-edit -m "train: merge #$n" "$head" >/dev/null 2>&1; then
            in+=("$n")
            heads+=("$head")
        else
            git merge --abort
            conflicts+=("$n")
        fi
    done
    [[ ${#conflicts[@]} == 0 ]] \
        || say "left out (conflict; rebase on main after this train): ${conflicts[*]/#/#}"
    if [[ $main_only == 0 && ${#in[@]} == 0 ]]; then
        say "no PR merged cleanly" >&2
        exit 1
    fi
    local list="${in[*]/#/#}" sha
    sha="$(git rev-parse HEAD)"
    say "train ${sha:0:12} = main${list:+ + $list}"

    local started=$SECONDS
    step rules rules
    if [[ $dry == 1 ]]; then
        say "the quick checks passed; no gate (-n)"
        exit 0
    fi
    if [[ $main_only == 0 ]] && scripts/only-documents.sh "$main_sha" HEAD; then
        say "only documents differ from main: no clippy, no tests"
    else
        limit_target
        step clippy in_shell cargo clippy --locked --workspace --all-targets -- -D warnings
        step clippy-render in_shell cargo clippy --locked -p poise-render --features gles,vulkan \
            --all-targets -- -D warnings
        step build in_shell cargo nextest run --locked --workspace --no-run
        step tests tests
        step wlcs wlcs
    fi
    local took=$((SECONDS - started))
    if [[ $main_only == 1 ]]; then
        say "the gate passed on main alone (${took}s); no status posted"
        exit 0
    fi

    local i now
    for i in "${!in[@]}"; do
        n="${in[i]}" head="${heads[i]}"
        now="$(gh pr view "$n" --json headRefOid -q .headRefOid)"
        if [[ "$now" != "$head" ]]; then
            say "#$n moved to $now after the train took $head; no status, it goes into the next train"
            continue
        fi
        gh api -X POST "repos/$repo/statuses/$head" -f state=success -f context=local/test \
            -f description="passed in merge train ${sha:0:12} on main ${main_sha:0:12} (${took}s): $list" \
            >/dev/null
        say "local/test=success on #$n ($head)"
        sleep 1 # GitHub limits how fast one may write.
    done
    say "merge in this order: $list"
}

# step NAME COMMAND...: run it and say how long it took; a failure ends the script.
step() {
    local name="$1" start=$SECONDS code=0
    shift
    "$@" 8>&- || code=$?
    if [[ $code != 0 ]]; then
        say "the gate FAILED at $name (exit $code). No status posted" >&2
        exit "$code"
    fi
    say "$name passed ($((SECONDS - start))s)"
}

# The shell of GitHub's checks. Another caller's variables would make cargo build everything again.
in_shell() {
    env -u CARGO_TARGET_DIR -u CARGO_INCREMENTAL -u RUSTFLAGS -u POISE_BIN \
        nix develop .#ci --command "$@"
}

rules() {
    local c=.#checks.x86_64-linux
    nix shell --inputs-from . nixpkgs#jq --command scripts/test-ci-tested.sh || return
    nix build --no-link --print-build-logs --keep-going \
        "$c.fmt" "$c.crate-deps" "$c.bench-features" "$c.licences" "$c.vkms-module" "$c.module" "$c.system-gl"
}

tests() {
    # As on GitHub. More time before a wait counts as a hang: other work runs on this computer too.
    LP_NUM_THREADS=0 POISE_REQUIRE_XWAYLAND=1 POISE_REQUIRE_FCITX5=1 POISE_TEST_TIMEOUT_SCALE=2 \
        in_shell cargo nextest run --locked --workspace --no-fail-fast
}

wlcs() {
    LP_NUM_THREADS=0 POISE_TEST_TIMEOUT_SCALE=2 in_shell dev/run-wlcs.sh
}

limit_target() {
    [[ -d target ]] || return 0
    local kb
    read -r kb _ < <(du -sk target)
    if ((kb > TARGET_MAX_GB * 1024 * 1024)); then
        say "the target folder holds $((kb / 1024 / 1024)) GB: starting over"
        rm -rf target
    fi
}

main "$@"
exit
