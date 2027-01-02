#!/usr/bin/env bash
# Developer tool: the test of a release. Users do not need it (docs/INSTALL.md).
#
# Everything that a commit has to pass before a release, in one fixed worktree that keeps its target
# folder: all tests (with a real graphics card, which GitHub does not have), the virtual screens, the
# package and the sessions in VMs (or the run on GitHub that passed them on this commit). The last
# line says PASS or FAIL, the commit and the package's store path.
#
#   dev/gate.sh COMMIT              all of it
#   dev/gate.sh --baseline COMMIT   then also `just baseline --runs 3` (about 20 minutes)
#   dev/gate.sh --here COMMIT       only what GitHub cannot run: the tests that touch the graphics
#                                   card, and the switch from POISE_OLD, which it needs. A few minutes.
#                                   All else has to pass on GitHub: dev/live/live.sh, which installs a
#                                   commit, asks for both. It may start before GitHub has ended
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
#   POISE_OLD=<poise>      also switch live from this older build and back; poise-host lies beside it,
#                          as in an installed package: /nix/store/...-poise-0.9.0/bin/poise
set -euo pipefail

refuse() { echo "gate: $*" >&2; exit 2; }

main() {
    local baseline=0 only_here=0
    case "${1:-}" in
        --baseline) baseline=1; shift ;;
        --here) only_here=1; shift ;;
    esac
    [[ $# == 1 && "$1" != -* ]] || refuse "usage: dev/gate.sh [--baseline|--here] COMMIT"
    [[ $only_here == 0 || -x "${POISE_OLD:-}" ]] || refuse "--here needs POISE_OLD, the poise that is installed"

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

    # Every run names the whole workspace, so that all of them use one build.
    TESTS=(env LP_NUM_THREADS=0 cargo nextest run --workspace)

    # Tests left out of a normal run because they need a real GPU, by the words of their
    # `#[ignore]`. The other ignored tests measure or draw pictures and stay out.
    # All of a crate's test files are one program, so a file is chosen by its module's name.
    local ignored
    ignored="$(modules_with '#\[ignore = "needs a GPU')"
    IGNORED_GPU_TESTS=()
    # Two at a time: they draw 4K pictures.
    [[ -z "$ignored" ]] || IGNORED_GPU_TESTS=("${TESTS[@]}" -E "test(/^($ignored)::/)"
        --run-ignored only --test-threads 2)

    if [[ $only_here == 1 ]]; then
        here "$common"
        return
    fi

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

    step tests all_tests || ok=0
    if [[ ${#IGNORED_GPU_TESTS[@]} -gt 0 ]]; then
        step gpu-ignored-tests ignored_gpu_tests || ok=0
    fi
    if [[ -n "${POISE_OLD:-}" ]]; then
        # The tests of a switch between two of this build are among all the tests above.
        step old-switch "${TESTS[@]}" -E 'test(/^live_switch_old_build::/)' --run-ignored all || ok=0
    fi
    step run-vkms dev/run-vkms.sh || ok=0
    step run-vkms-renderers dev/run-vkms-renderers.sh || ok=0
    # Crashes, switches and the lock under poise-host, and first the switch from the older build.
    local from=()
    [[ -z "${POISE_OLD:-}" ]] || from=(--from "$(dirname "$(dirname "$POISE_OLD")")")
    step run-vkms-hosted env POISE_PROFILE=debug dev/run-vkms-hosted.sh "${from[@]}" || ok=0
    step package package || ok=0
    local vms
    vms="$(passed_on_github)"
    if [[ -n "$vms" ]]; then
        echo "gate: the VMs passed on GitHub: $vms"
    else
        step nix-check nix flake check --print-build-logs || ok=0
    fi
    if [[ $baseline == 1 && $ok == 1 ]]; then step baseline just baseline --runs 3 || ok=0; fi
    local store
    store="$(cat "$LOGS/store-path" 2>/dev/null || echo "no package")"
    [[ $ok == 1 ]] || { echo "gate: FAIL $sha $store" >&2; exit 1; }
    echo "gate: PASS $sha $store"
}

# The part of the gate that needs this computer. Leaves a note for dev/live/live.sh when it passes.
here() {
    local common="$1" gpu ok=1
    # Each file that opens the card or can skip itself without one, more rather than fewer.
    gpu="$(modules_with '/dev/dri\|render_node\|on_the_gpu\|skipping: no ')"
    [[ -n "$gpu" ]] || { echo "gate: FAIL: found no test of the graphics card" >&2; exit 1; }
    step build-debug debug_builds || { echo "gate: FAIL: the build failed" >&2; exit 1; }
    # Beside the tests: it draws in software, on the virtual card.
    local hosted
    step run-vkms-hosted env POISE_PROFILE=debug dev/run-vkms-hosted.sh \
        --from "$(dirname "$(dirname "$POISE_OLD")")" & hosted=$!
    step gpu-tests all_tests -E "test(/^($gpu)::/)" || ok=0
    if [[ ${#IGNORED_GPU_TESTS[@]} -gt 0 ]]; then step gpu-ignored-tests ignored_gpu_tests || ok=0; fi
    step old-switch "${TESTS[@]}" -E 'test(/^live_switch_old_build::/)' --run-ignored all || ok=0
    wait "$hosted" || ok=0
    [[ $ok == 1 ]] || { echo "gate: FAIL $SHA here" >&2; exit 1; }
    mkdir -p "$common/poise-passed-here"
    readlink -f "$POISE_OLD" >"$common/poise-passed-here/$SHA"
    echo "gate: PASS $SHA here; the rest is GitHub's"
}

# The address of a run of .github/workflows/main.yml that passed on this commit, if there is one.
passed_on_github() {
    command -v gh >/dev/null || return 0
    gh run list --workflow main.yml --commit "$SHA" --status success --limit 1 \
        --json url --jq '.[].url' 2>/dev/null || true
}

package() {
    in_shell nix build --no-link --print-out-paths --print-build-logs .#poise >"$LOGS/store-path"
}

# modules_with PATTERN: the names of the test files that hold it, as `a|b|c`.
modules_with() {
    grep -l "$1" crates/poise-render/tests/*.rs crates/poise-shell-i3/tests/pictures/*.rs crates/poise-harness/tests/*.rs \
        | sed 's|.*/||; s|\.rs$||' | sort -u | paste -sd'|'
}

# Always the dev shell of the commit itself: another caller's variables would make cargo rebuild.
in_shell() {
    env -u CARGO_TARGET_DIR -u CARGO_INCREMENTAL -u RUSTFLAGS -u POISE_BIN \
        nix develop "$GATE" --command "$@"
}

# `set -e` is off inside a step (it runs left of `||`), so these return their failures.
debug_builds() {
    in_shell "${TESTS[@]}" --no-run || return
    # What dev/run-vkms.sh and dev/run-vkms-hosted.sh build.
    in_shell cargo build --bin poise --bin poisectl --bin lock-fader --bin busy-window || return
    in_shell cargo build --bin poise --bin poisectl --bin poise-host --bin kms-watch
}

all_tests() {
    POISE_REQUIRE_XWAYLAND=1 POISE_REQUIRE_FCITX5=1 in_shell "${TESTS[@]}" "$@" --no-fail-fast --success-output final 2>&1 \
        | tee "$LOGS/tests-output.log" || return
    # The tests of the graphics card pass when they find none. In a gate that is a failure.
    if grep -E 'skipping: no |render-node half of this test did not run' "$LOGS/tests-output.log"; then
        echo "gate: a test of the graphics card skipped itself" >&2
        return 1
    fi
}

# With the system's GL driver, as the installed Poise. They fail by themselves without a GPU.
# Some start the poise that debug_builds built, in a window of their own.
ignored_gpu_tests() {
    mkdir -p "$LOGS/pictures"
    # shellcheck disable=SC2016
    WALLPAPER_OUT="$LOGS/pictures" G2_OUT="$LOGS/pictures" \
        in_shell bash -c '. nix/system-gl.sh; POISE_BIN="$PWD/target/debug/poise" exec "$@"' _ \
        "${IGNORED_GPU_TESTS[@]}" \
        --no-fail-fast --success-output final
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
