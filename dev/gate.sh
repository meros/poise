#!/usr/bin/env bash
# Run the local part of a gate on a commit, in one fixed worktree that keeps its target folder.
#
#   dev/gate.sh COMMIT              GPU tests, run-vkms, bench build
#   dev/gate.sh --baseline COMMIT   then also `just baseline --runs 3` (about 20 minutes)
#
# `nix flake check` is the other part. It builds in its own sandbox and gains nothing from this.
#
# Why one place: cargo reuses what it built only under the same path, and sccache's key for Rust
# holds the working directory and CARGO_MANIFEST_DIR, so two worktrees never share Poise's own
# crates. `git checkout` rewrites only the files that differ, so the others keep their timestamps
# and cargo rebuilds only what changed since the last gate.
#
# Refuses (exit 2) when another gate runs there or when the tree holds changes; it never cleans up.
# Every step's time goes to target/gate-times.tsv in the gate worktree.
#
# Environment:
#   POISE_GATE_DIR=<dir>   the gate worktree (default: .claude/worktrees/gate in the main checkout)
set -euo pipefail

refuse() { echo "gate: $*" >&2; exit 2; }

main() {
    local baseline=0
    if [[ "${1:-}" == --baseline ]]; then baseline=1; shift; fi
    [[ $# == 1 && "$1" != -* ]] || refuse "usage: dev/gate.sh [--baseline] COMMIT"

    local here common sha
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    common="$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)"
    sha="$(git -C "$here" rev-parse --verify --quiet "$1^{commit}")" || refuse "no commit $1"
    GATE="${POISE_GATE_DIR:-$(dirname "$common")/.claude/worktrees/gate}"

    # Taken before the tree is looked at, and held until this script ends.
    exec 9>"$common/poise-gate.lock"
    flock -n 9 || refuse "another gate is running in $GATE"

    [[ -e "$GATE" ]] || git -C "$here" worktree add --quiet --detach "$GATE" "$sha"
    [[ "$(git -C "$GATE" rev-parse --show-toplevel)" == "$(realpath "$GATE")" ]] \
        || refuse "$GATE is not a worktree of its own"
    [[ -z "$(git -C "$GATE" status --porcelain)" ]] \
        || refuse "$GATE has changes; look at them with: git -C $GATE status"
    git -C "$GATE" checkout --quiet --detach "$sha"
    cd "$GATE"

    TIMES="$GATE/target/gate-times.tsv"
    LOGS="$GATE/target/gate-logs/$(date +%Y%m%d-%H%M%S)-${sha:0:12}"
    SHA="$sha"
    mkdir -p "$LOGS"
    echo "gate: ${sha:0:12} in $GATE, logs in $LOGS"

    # The tests that open a render node, which the Nix sandbox does not have.
    local file gpu=()
    while read -r file; do gpu+=(--test "$(basename "$file" .rs)"); done \
        < <(grep -l /dev/dri crates/poise-render/tests/*.rs crates/poise-harness/tests/*.rs)
    [[ ${#gpu[@]} -gt 0 ]] || refuse "found no test that opens /dev/dri"
    GPU_TESTS=(cargo nextest run -p poise-render -p poise-harness "${gpu[@]}" --no-fail-fast)

    # Its own package since poise-bench; older commits have it in poise-harness.
    local bench_dir
    bench_dir="$(echo crates/*/benches/baseline)"

    # Build side by side (debug and release have separate cargo locks), then run one at a time, so
    # that no build slows a test down.
    local bench debug
    step build-bench cargo bench -p "$(cut -d/ -f2 <<<"$bench_dir")" --bench baseline --no-run & bench=$!
    step build-debug debug_builds & debug=$!
    local ok=1
    wait "$bench" || ok=0
    wait "$debug" || ok=0
    [[ $ok == 1 ]] || { echo "gate: FAIL: a build failed" >&2; exit 1; }

    step gpu-tests gpu_tests || ok=0
    step run-vkms dev/run-vkms.sh || ok=0
    if [[ $baseline == 1 && $ok == 1 ]]; then step baseline just baseline --runs 3 || ok=0; fi
    [[ $ok == 1 ]] || { echo "gate: FAIL ${sha:0:12}" >&2; exit 1; }
    echo "gate: PASS ${sha:0:12} (without nix flake check)"
}

# Always the dev shell of the commit itself: another caller's variables would make cargo rebuild.
in_shell() {
    env -u CARGO_TARGET_DIR -u CARGO_INCREMENTAL -u RUSTFLAGS -u POISE_BIN \
        nix develop "$GATE" --command "$@"
}

# `set -e` is off inside a step (it runs left of `||`), so these two return their failures.
debug_builds() {
    in_shell "${GPU_TESTS[@]}" --no-run || return
    # What dev/run-vkms.sh builds.
    in_shell cargo build --bin poise --bin poisectl --bin lock-fader --bin busy-window
}

gpu_tests() {
    in_shell "${GPU_TESTS[@]}" --success-output final 2>&1 | tee "$LOGS/gpu-output.log" || return
    # These tests pass when they find no GPU. In a gate that is a failure.
    if grep -E 'skipping: no |render-node half of this test did not run' "$LOGS/gpu-output.log"; then
        echo "gate: a GPU test skipped itself" >&2
        return 1
    fi
}

# step NAME COMMAND...: run it, log it, record its time. The lock is not passed on (9>&-), so
# that nothing a step leaves running can keep it.
step() {
    local name="$1" start code=0
    shift
    local run=(in_shell "$@")
    [[ "$(type -t "$1")" == function ]] && run=("$@")
    start="$(date +%s)"
    echo "gate: $name..."
    "${run[@]}" >"$LOGS/$name.log" 2>&1 9>&- || code=$?
    local secs=$(($(date +%s) - start))
    printf '%s\t%s\t%s\t%ss\texit %s\tload %s\n' "$(date '+%F %T')" "${SHA:0:12}" "$name" \
        "$secs" "$code" "$(cut -d' ' -f1 /proc/loadavg)" >>"$TIMES"
    echo "gate: $name: ${secs} s, exit $code"
    [[ $code == 0 ]] || tail -n 40 "$LOGS/$name.log" >&2
    return "$code"
}

# In a function, so that bash has read all of it before the checkout can change this file.
main "$@"
exit
