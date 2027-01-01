# Poise developer workflow commands

# Tests run beside each other, so each draws on the one thread it has
nextest := "LP_NUM_THREADS=0 cargo nextest run"

default:
    @just --list

# Tests of the crates that need no whole Poise
test-core:
    {{nextest}} -p poise-math -p poise-types -p poise-buffer -p poise-kms -p poise-devices -p poise-wayland -p poise-scene -p poise-shell -p poise-desktop -p poise-wm -p poise-look-edge -p poise-look-retro -p poise-input -p poise-ipc -p poise-config -p poise-ai -p poise-presence

# The render graph, and the golden pictures on Mesa's software drivers
test-render:
    {{nextest}} -p poise-render --features gles,vulkan
    {{nextest}} -p poise-shell-i3 --test pictures

# Draw the golden pictures again, and write the lists beside them
update-goldens:
    POISE_UPDATE_GOLDENS=1 {{nextest}} -p poise-shell-i3 --test pictures golden_frames:: beside_windows::

# A whole Poise without a screen, with real Wayland clients
test-harness:
    {{nextest}} -p poise-harness

# Every test. GitHub does this for a pull request (.github/workflows/checks.yml)
test:
    {{nextest}} --workspace

# After an edit: format, the crate rules, clippy. No tests
check: check-deps
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy -p poise-render --features gles,vulkan --all-targets -- -D warnings

# Before a pull request: `check`, and the tests of the crates that differ from BASE
pr BASE="origin/main": check
    #!/usr/bin/env bash
    set -euo pipefail
    from="$(git merge-base "{{BASE}}" HEAD)"
    # A changed test file stands for its own tests, anything else in a crate for all of the crate's.
    # Where the test files are one program (tests/main.rs), a file is a module of it.
    # The copy of Smithay has no tests here: those of the crates that use it stand for it.
    tests="$({ git diff --name-only "$from"; git ls-files --others --exclude-standard; } | sort -u \
        | while IFS=/ read -r top crate dir file rest; do
            if [[ "$top" == vendor ]]; then
                printf 'package(=poise-%s)\n' render backend harness
            fi
            [[ "$top" == crates && -n "$dir" ]] || continue
            name="${file%.rs}"
            if [[ "$dir" != tests || "$file" != *.rs || "$name" == main || ! -e "crates/$crate/tests/$file" ]]; then
                echo "package(=$crate)"
            elif [[ -e "crates/$crate/tests/main.rs" ]]; then
                echo "(package(=$crate) & test(/^$name::/))"
            else
                echo "(package(=$crate) & binary(=$name))"
            fi
        done | sort -u | paste -sd'|')"
    [[ -n "$tests" ]] || { echo "no crate differs from {{BASE}}: no tests to run"; exit 0; }
    echo "tests: $tests"
    # Always the whole workspace, with a filter: with -p cargo picks other features for the
    # libraries, and builds them again.
    {{nextest}} --workspace --no-tests pass -E "$tests"

# Dependency direction between the workspace crates (docs/internals/ENGINE_AND_SHELL.md), what is used of Smithay, that only poise-kms changes screens, that pure files name nothing of Wayland, which files add to PoiseState, the files the docs name, the bench's features, the developer's own updates (dev/live/), and the USB image's programs (dev/usb-image/)
check-deps:
    python3 dev/test-check-crate-deps.py
    python3 dev/check-crate-deps.py
    python3 dev/test-check-smithay-uses.py
    python3 dev/check-smithay-uses.py
    python3 dev/test-check-quirks.py
    python3 dev/check-quirks.py
    python3 dev/test-check-kms-writes.py
    python3 dev/check-kms-writes.py
    python3 dev/test-check-pure-files.py
    python3 dev/check-pure-files.py
    python3 dev/test-check-poise-state.py
    python3 dev/check-poise-state.py
    python3 dev/test-upstream-fixes.py
    python3 dev/test-wlcs.py
    python3 dev/check-files.py
    python3 dev/check-bench-features.py
    python3 dev/live/test-auto-live.py
    python3 dev/usb-image/test.py

# Compare performance with the recorded baseline, about 47 minutes with --runs 3 (docs/internals/PERFORMANCE.md)
baseline *ARGS:
    cargo bench -p poise-bench --bench baseline -- --against "$PWD/docs/baselines/v0.9.json" {{ARGS}}

# Format all crates
fmt:
    cargo fmt --all

# Build the programs
build:
    cargo build --bin poise --bin poisectl --bin poise-host --bin poise-portal

# Install into PREFIX, after `cargo build --release` of the programs (dist/install.sh)
install PREFIX="/usr/local":
    ./dist/licences.py > target/release/licences.txt
    ./dist/install.sh {{PREFIX}} target/release target/release/licences.txt

# Poise in a window (dev/run-nested.sh)
nested *ARGS:
    ./dev/run-nested.sh {{ARGS}}

# Before a release: everything on COMMIT, in one worktree that keeps its build output (dev/gate.sh)
gate *ARGS:
    ./dev/gate.sh {{ARGS}}
