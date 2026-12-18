# Poise developer workflow commands

default:
    @just --list

# Tier 1: pure logic & property tests (<1-2s incremental)
test-core:
    cargo nextest run -p poise-math -p poise-wm -p poise-scene -p poise-input -p poise-ipc -p poise-config

# Tier 2: render graph DAG & recording backend tests
test-render:
    cargo nextest run -p poise-render

# Tier 3: real headless Wayland compositor integration tests
test-harness:
    cargo nextest run -p poise-harness

# Run all workspace tests
test:
    cargo nextest run --workspace

# Strict formatting + clippy gate
check:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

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
