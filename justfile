# Poise developer workflow commands

default:
    @just --list

# Tests of the crates without Smithay
test-core:
    cargo nextest run -p poise-math -p poise-types -p poise-scene -p poise-shell -p poise-desktop -p poise-wm -p poise-look-edge -p poise-look-retro -p poise-input -p poise-ipc -p poise-config -p poise-ai -p poise-presence

# The render graph, and the golden pictures on Mesa's software drivers
test-render:
    cargo nextest run -p poise-render --features gles,vulkan

# Draw the golden pictures again
update-goldens:
    POISE_UPDATE_GOLDENS=1 cargo nextest run -p poise-render --features gles,vulkan --test render golden_frames::

# A whole Poise without a screen, with real Wayland clients
test-harness:
    cargo nextest run -p poise-harness

# Run all workspace tests
test:
    cargo nextest run --workspace

# Strict formatting + crate dependency + clippy gate
check: check-deps
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

# Dependency direction between the workspace crates (docs/ENGINE_AND_SHELL.md), and the bench's features
check-deps:
    python3 dev/test-check-crate-deps.py
    python3 dev/test-dev-scripts.py
    python3 dev/check-crate-deps.py
    python3 dev/check-bench-features.py

# Compare performance with the recorded baseline, about 20 minutes with --runs 3 (docs/PERFORMANCE.md)
baseline *ARGS:
    cargo bench -p poise-bench --bench baseline -- --against "$PWD/docs/baselines/v0.9.json" {{ARGS}}

# Format all crates
fmt:
    cargo fmt --all

# Build poise, poisectl and poise-host
build:
    cargo build --bin poise --bin poisectl --bin poise-host

# Install into PREFIX, after `cargo build --release` of the three programs (dist/install.sh)
install PREFIX="/usr/local":
    ./dist/licences.py > target/release/licences.txt
    ./dist/install.sh {{PREFIX}} target/release target/release/licences.txt

# Poise in a window (dev/run-nested.sh)
nested *ARGS:
    ./dev/run-nested.sh {{ARGS}}

# Format, clippy, tests, the package and the VM checks (needs KVM)
nix-check:
    nix flake check

# Local part of a gate on COMMIT, in one worktree that keeps its build output (dev/gate.sh)
gate *ARGS:
    ./dev/gate.sh {{ARGS}}
