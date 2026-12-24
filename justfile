# Poise developer workflow commands

default:
    @just --list

# Tier 1: pure logic & property tests (<1-2s incremental)
test-core:
    cargo nextest run -p poise-math -p poise-types -p poise-wm -p poise-scene -p poise-look-edge -p poise-input -p poise-ipc -p poise-config

# Tier 2: render graph DAG, recording backend, and golden frames on llvmpipe and Lavapipe
test-render:
    cargo nextest run -p poise-render --features gles,vulkan

# Regenerate checked-in golden PNG baselines from current Mesa llvmpipe output
update-goldens:
    POISE_UPDATE_GOLDENS=1 cargo nextest run -p poise-render --features gles,vulkan --test golden_frames

# Tier 3: real headless Wayland compositor integration tests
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

# Compare performance with the recorded baseline, about 20 minutes with 3 runs (docs/PERFORMANCE.md)
baseline *ARGS:
    cargo bench -p poise-bench --bench baseline -- --against "$PWD/docs/baselines/v0.9.json" {{ARGS}}

# Format all crates
fmt:
    cargo fmt --all

# Build compositor and CLI binaries
build:
    cargo build --bin poise --bin poisectl

# Launch interactive nested Wayland dev session
nested *ARGS:
    ./dev/run-nested.sh {{ARGS}}

# Full Nix flake check (fmt + clippy + tests + package build)
nix-check:
    nix flake check

# Local part of a gate on COMMIT, in one worktree that keeps its build output (dev/gate.sh)
gate *ARGS:
    ./dev/gate.sh {{ARGS}}
