# Testing, Harness & Iterative Development Design

Poise treats **fast feedback loops** and **deterministic testing** as first-class architectural requirements from commit 1.

## 1. Four-Tier Testing Pyramid

1. **Tier 1 — Pure Logic Unit & Property Tests (`<1s` via `cargo nextest`)**
   - Crates: `poise-math`, `poise-types`, `poise-wm`, `poise-scene`, `poise-look-fx`, `poise-input`, `poise-ipc`, `poise-config`.
   - Zero OS/Wayland/GPU dependencies.
   - Property-based testing (`proptest`) on `poise-wm` invariants:
     - Tree structural integrity after arbitrary sequences of splits, moves, closes, floating toggles, reparents, and workspace switches.
     - No orphan nodes, no overlapping tiled sibling rects, exact coverage of workspace usable area, focus always points to a valid live container (when non-empty).
   - Spring convergence & interruption monotonicity tests in `poise-scene`.
   - Inverse-transform hit-testing accuracy tests in `poise-input` (normal, scaled, rotated, cloned surfaces).

2. **Tier 2 — Headless Render Graph & Golden Frame Tests (`~1–2s`)**
   - `poise-render` supports a **Noop/Recording backend** (verifies pass DAG compilation, direct scanout promotion/demotion, blur damage expansion, occlusion culling without a GPU) and a **Software EGL/llvmpipe offscreen backend** (`OffscreenGlesRenderer`, enabled via `--features gles`; the golden tests also need `vulkan`, which they compare with) that renders real `RenderGraph` frames through Poise's custom $C^2$ squircle & `wlrfx-background-effect-shape-v1` Liquid Glass shaders into RGBA PNGs and verifies them against checked-in golden baselines (`crates/poise-render/tests/goldens/`, regenerated via `just update-goldens` / `POISE_UPDATE_GOLDENS=1`).

3. **Tier 3 — Real Wayland Headless Integration Harness (`poise-harness`, `~2–5s`)**
   - Spins up a real `poise` compositor instance on a headless virtual output (`1280x720`, configurable scale & multi-output) bound to an isolated temporary `WAYLAND_DISPLAY` and `SWAYSOCK`, with optional live Mesa `llvmpipe` offscreen GLES3 rendering (`HeadlessCompositor::start_with_gles`, `poise --headless --offscreen-gles`, and `poise_capture_png <path>` / `poise_tick <ms>` IPC commands).
   - Connects real in-process/subprocess Wayland test clients (`wayland-client` + `xdg-shell` + `wl_shm`) to exercise:
     - Surface creation, commit, configure handshake, and snapshot async transactions.
     - Tiling geometry verification (actual `xdg_toplevel.configure` sizes match `poise-wm` layout).
     - Synthetic pointer/keyboard input injection verifying focus, clicks, drags, and Exposé/cloned-surface hit-testing.
     - A simulated touchscreen and pen (`poise_test_screen_device`, `poise_test_touch`, `poise_test_pen`; `tests/touch_and_pen.rs`). Only the harness can turn these commands on (`HeadlessConfig::test_screen_input`); an installed Poise refuses them.
     - `SWAYSOCK` IPC queries (`get_tree`, `get_workspaces`, `get_outputs`) and commands (`split`, `focus`, `move`, `layout`, `floating`).
     - The same command sequences in Poise and in a real headless sway, comparing `get_tree` after every step (`tests/sway_parity.rs`). Needs a sway binary, so it only runs through `dev/run-sway-parity.sh [random sequences] [seed]`; see [SWAY_PARITY.md](SWAY_PARITY.md).

   - **Waiting under load.** A harness test waits for a condition, never for a time, so a busy machine (many parallel builds, a frozen job) cannot fail it. Use `wait_until`, `pump_until`, `wait_for_size`, `wait::wait_for` and friends; their only deadline is a hang guard in `poise_harness::wait`: 30 s (IPC sockets 60 s), times `POISE_TEST_TIMEOUT_SCALE` (the nix check sets 2), counting only time the test process ran, so a `SIGSTOP` does not use it up. `pump(d)` makes at least one roundtrip per 10 ms of `d`; each roundtrip is one compositor loop turn whatever the clock says. A short window (`pump_for`, `holds_within`) is only for checking that something does *not* happen: load can make such a check weaker, never wrong. A test that depends on compositor timers counts in compositor time: an IPC event stream with a `SEND_TICK` mark (`sway_shortcuts::a_held_binding_repeats_unless_told_not_to`), or `HeadlessCompositor::ai_call_armed`, which returns once the compositor has armed an AI wait.

   - **Real Chrome against an offscreen Poise.** Start Chrome with `env -u LD_LIBRARY_PATH -u __EGL_VENDOR_LIBRARY_FILENAMES`: the dev shell's values make Chrome's GPU process segfault (exit 139). After three crashes Chrome falls back to software and `wl_shm`, which hides every DMA-BUF bug. Check that Chrome's log has `zwp_linux_buffer_params_v1.add` lines (`WAYLAND_DEBUG=1`).

4. **Tier 4 — Interactive Nested Dev Loop (`dev/run-nested.sh`)**
   - One-command nested Wayland window (`winit`/Wayland backend) with `RUST_LOG=poise=debug`, automatic test client spawning, live config reload, and sub-2-second edit-compile-run turnaround using `mold` + thin crates.

## 2. Recompilation Speed Targets

| Change Scope | Target Incremental Rebuild + Test |
| :--- | :--- |
| `poise-wm` / `poise-scene` / `poise-input` / `poise-ipc` | **< 1.5s** (`cargo nextest run -p <crate>`) |
| `poise-render` (shaders / graph) | **< 2.5s** |
| Full `poise` binary relink (`mold` + unpacked split-debuginfo) | **< 3–4s** |
| Full `nix flake check` (cached `crane` deps) | Fast CI parity with clippy `-D warnings`, `fmt`, and headless integration tests |
