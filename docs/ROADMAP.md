# Poise Roadmap

Living tracker of shipped milestones, active branches, and queued milestones for **Poise** — a deterministic, visually refined, AI-native Wayland tiling compositor built in Rust.

## Architectural Guardrails

- **4-Plane Decoupling & Strict Dependency Quarantine:** Pure core crates (`poise-math`, `poise-wm`, `poise-scene`, `poise-input`, `poise-ipc`, `poise-config`, `poise-ai`) have **zero** Smithay, Wayland, DRM, or GPU dependencies.
- **Sway Drop-in Compatibility:** `SWAYSOCK` remains 100% Sway/i3 IPC compatible; AI-native extensions live cleanly on a dedicated `POISE_AI_SOCK` JSON-RPC 2.0 control plane.
- **Verification Gate (required before landing any milestone into `main`):**
  1. `cargo fmt --all -- --check`
  2. `cargo clippy --workspace --all-targets -- -D warnings`
  3. `cargo nextest run --workspace`
  4. `nix flake check`

---

## Shipped Milestones

### `v0.1` — Alpha 4-Plane Foundation (`main` `aca8de3`)
- **Status:** Shipped
- **Highlights:**
  - Pure 4-plane workspace (`poise-math`, `poise-wm`, `poise-scene`, `poise-input`, `poise-ipc`, `poise-config`, `poise-render`, `poise-backend`, `poise-compositor`, `poisectl`, `poise-harness`).
  - Deterministic manual n-ary tiling tree (`splith`, `splitv`, `tabbed`, `stacked`), floating layer, scratchpad, marks, and pluggable `MasterStack` engine with `proptest` invariants.
  - Non-destructive `CompositionModeStack` with zero-copy `CloneNode` Exposé Overview and Picture-in-Picture preview.
  - `SWAYSOCK` binary i3/Sway IPC protocol + `poisectl` CLI.
  - Tier 3 headless Wayland integration harness with real `wayland-client` tests.

### `v0.2` — Unified Daily Driver (`main` `37db949`)
- **Status:** Shipped
- **Highlights:**
  - **Bare-Metal DRM/KMS Backend:** `udev` GPU/connector hotplug, `libinput` input & switch handling, `libseat` VT switching, multi-output fractional scaling (`wp-fractional-scale-v1`), and atomic KMS direct scanout + dedicated hardware cursor planes.
  - **Modern Wayland Protocols:** Zero-copy `zwp-linux-dmabuf-v1` (v3/v4 scanout feedback), `linux-drm-syncobj-v1` explicit sync, `ext-session-lock-v1`, `wp-viewporter`, `wp-single-pixel-buffer-v1`, `xdg-activation`, `idle-notify`/`idle-inhibit`, and `foreign-toplevel-list`.
  - **Linear `F16` Liquid Glass & `swaypplet` Support:** Full GLES3 Dual-Kawase frosted blur, $C^2$ squircle refraction/specular shaders, `zwlr-layer-shell-v1`, `wlrfx-background-effect-shape-v1` v2 feathered shapes, and `wp-alpha-modifier-v1`.
  - **Sway / SwayFX Drop-In Config & IPC:** Sway config parser, `for_window` rules, workspace numbers, `layer_effects`, and persistent multi-request `SWAYSOCK` clients.
  - **Hermetic Visual Regression Suite:** Offscreen Mesa `llvmpipe` EGL/GLES3 golden-frame tests running inside `nix flake check`.

---

## Active Cycle: `v0.3` — AI-Native Wayland Compositor

### `v0.3` M1 — AI-Native Control Plane, MCP Server, Transactional Undo & Per-Window Capture
- **Status:** Completed (`feat/v0.3-ai-native-m1`)
- **Scope:**
  - Bounded transactional `WmHistory` undo/redo checkpoint journal (`apply_transaction`, `undo`, `redo`) and side-effect-free `dry_run_transaction` returning structured `LayoutDiff` in `poise-wm`.
  - Typed per-window `AgentAnnotation` metadata (`badge`, `status`, `owner`, custom `tags`) on `WindowMeta` plus `poise_undo` / `poise_redo` commands.
  - New pure-Rust crate `poise-ai` (zero Wayland/Smithay/GPU deps):
    - Newline-delimited JSON-RPC 2.0 control protocol (`POISE_AI_SOCK`) with capability-scoped sessions (`AgentCapabilities`: `read_tree`, `capture_window`, `arrange_windows`, `spawn`, `annotate`).
    - `SemanticDesktopSnapshot` covering outputs, workspaces, windows (including buffer state & annotations), layer surfaces, composition mode, and undo/redo journal depth.
    - Declarative `WorkspaceRecipe` compiler (`focus-code`, `review-pr`, `side-by-side`, `pip-watch`, and custom `arrange_workspace`) compiling to atomic transactions with `dry_run` + undo checkpoints.
    - Built-in pure-Rust MCP (Model Context Protocol) stdio server (`poise_ai::mcp`) with 12 tools and 2 resources.
  - Backend integration across headless, nested, offscreen-GLES, and DRM backends serving `POISE_AI_SOCK` alongside `SWAYSOCK` (exported to spawned child processes).
  - Non-disruptive per-window visual capture (`capture_window(window_id, max_width?)`) reading live/frozen window buffers to RGBA8 → PNG with aspect-preserving downscale without switching workspaces or stealing focus.
  - `poisectl ai {snapshot, capture, undo, redo, recipe}` and `poisectl mcp` CLI subcommands.
  - End-to-end Tier 3 integration tests verifying off-workspace capture, dry-run diff accuracy, atomic undo/redo restoration, and MCP stdio protocol round-trips.

### `v0.3` M2 — Reactive Event Stream, Watch Triggers & Live Agent Subscriptions
- **Status:** Queued (Next)
- **Scope:**
  - Streaming JSON-RPC event subscriptions over `POISE_AI_SOCK` (window open/close/title/focus, workspace switches, layout diffs, annotation updates, layer surface changes).
  - Declarative wait/trigger predicates (`wait_for_window`, `wait_for_focus`, `wait_for_idle`) so agents avoid polling loops.
  - MCP resource subscriptions and live change notifications.

### `v0.3` M3 — Visual Agent Feedback, Oklch Halos & Non-Destructive Ghost Previews
- **Status:** Planned
- **Scope:**
  - Render `WindowMeta::annotations` as subtle Oklch focus/status halos and Liquid Glass badges in `poise-scene` + `poise-render`.
  - Non-destructive `DryRunPreviewMode` in `CompositionModeStack` projecting a `LayoutDiff` ghost overlay before an agent commits a rearrangement.
  - Visual provenance indicator when an agent captures or arranges a workspace.

### `v0.3` M4 — Multi-Agent Spatial Sandboxes & Constraint-Based Layout Solver
- **Status:** Planned
- **Scope:**
  - Per-agent scoped capability tokens with workspace sandboxing and audit journal export.
  - Constraint-based declarative spatial solver (aspect ratios, primary/secondary weights, pinned reference panes).
  - Multi-agent Tier 3 reliability & isolation benchmark suite.

---

## Active Branches & Coordination

| Milestone | Branch | Status |
| --- | --- | --- |
| `v0.2` Unified Daily Driver | `main` (`37db949`) | Shipped |
| `v0.3` M1 AI-Native Control Plane | `feat/v0.3-ai-native-m1` | Completed (landing into `main`) |
| `v0.3` M2 Reactive Event Stream | *(queued)* | Next up once M1 lands |
