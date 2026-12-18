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

### `v0.3` M1 — AI-Native Control Plane, MCP Server, Transactional Undo & Per-Window Capture (`main` `9f5e4fa`)
- **Status:** Shipped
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

### `v0.3` M2 — Reactive Event Stream, Watch Triggers, Sandboxed Agent Workspaces & Zero-Copy Agent Peek (`main` `3634ce7`)
- **Status:** Shipped
- **Scope:**
  - Persistent streaming JSON-RPC 2.0 event subscriptions (`ai.subscribe` / `ai.unsubscribe`) pushing `method: "poise.event"` notifications over `POISE_AI_SOCK` across `window`, `workspace`, `focus`, `layout`, `annotation`, `layer`, and `mode` topics with zero polling.
  - Declarative server-side wait/trigger RPCs (`ai.wait_for_event`, `ai.wait_for_window`) with filter predicates (`app_id`, `title_contains`, `workspace`, `annotation_status`, `event_kind`), `include_existing`, and bounded `timeout_ms`.
  - First-class `WorkspaceKind::User` vs `WorkspaceKind::Agent { owner, logical_size }` offscreen workspaces in `poise-wm`, decoupled from physical outputs with independent layout geometry and non-disruptive window assignment/focus.
  - `AgentCapabilities::allowed_workspaces` workspace sandbox scoping enforced across all mutating RPCs.
  - Non-destructive zero-copy `AgentPeek` scene overrides (`pip` card & `split` right-edge mirror) rendering `CloneNode` tiles of offscreen Agent Workspace windows onto the user's active output with Oklch framing & squircle clips without mutating `poise-wm` or stealing focus.
  - MCP `resources/subscribe`, `resources/unsubscribe`, resource update notifications, and 4 new tools (`poise_wait_for_window`, `poise_create_agent_workspace`, `poise_destroy_agent_workspace`, `poise_peek_workspace` — 16 tools total).
  - `poisectl ai {watch, wait-window, workspace create/destroy, peek}` CLI subcommands + Tier 3 E2E integration tests.

### `v0.3` M3 — Visual Agent Feedback, Living Oklch Halos, Liquid Glass Badges & Ghost Layout Previews
- **Status:** Completed (`feat/v0.3-ai-native-m3`)
- **Scope:**
  - Living perceptually uniform linear-light Oklch agent presence halos (`working` with deterministic time-phase breathing modulation, `needs_approval` warm amber/gold with high-contrast rim, `done` crisp emerald, `error` coral/crimson, `observing` violet-indigo) + frosted Liquid Glass corner status indicator pills (`SceneNodeKind::LiquidGlassRect` + `SceneNodeKind::HaloOutline`) in `poise-scene` + `poise-render`.
  - Deterministic bounded-decay Visual Provenance Pulses (`ProvenancePulse` for `capture` and `arrange`) rendering a luminous rim highlight whenever an AI agent observes (`capture_window`) or rearranges a window.
  - Non-destructive Ghost Layout Preview Mode (`LayoutPreviewMode` in `CompositionModeStack`) dimming the live desktop underneath and projecting translucent zero-copy `CloneNode` ghost tiles + Oklch target outlines + frosted Liquid Glass HUD banner before human sign-off (`Enter`/`ai.commit_preview` commits atomically with undo checkpoint; `Escape`/`ai.cancel_preview` dismisses with zero mutation).
  - JSON-RPC 2.0 `ai.preview_layout` (`commands` / `recipe` / `arrange_workspace`), `ai.commit_preview`, `ai.cancel_preview` with live `mode.changed` notifications, 3 new MCP tools (`poise_preview_layout`, `poise_commit_preview`, `poise_cancel_preview` — 19 tools total), and `poisectl ai {preview, commit-preview, cancel-preview}`.
  - Hermetic Mesa `llvmpipe` golden-frame visual regression tests (`agent_halos_and_badges.png`, `ghost_layout_preview_mode.png`) + Tier 3 E2E integration tests.

### `v0.3` M4 — Multi-Agent Spatial Sandboxes & Constraint-Based Layout Solver
- **Status:** Queued (Next)
- **Scope:**
  - Per-agent scoped capability tokens with workspace sandboxing and audit journal export.
  - Constraint-based declarative spatial solver (aspect ratios, primary/secondary weights, pinned reference panes).
  - Multi-agent Tier 3 reliability & isolation benchmark suite.

---

## Active Branches & Coordination

| Milestone | Branch | Status |
| --- | --- | --- |
| `v0.2` Unified Daily Driver | `main` (`37db949`) | Shipped |
| `v0.3` M1 AI-Native Control Plane | `main` (`9f5e4fa`) | Shipped |
| `v0.3` M2 Reactive Events, Agent Workspaces & Peek | `main` (`3634ce7`) | Shipped |
| `v0.3` M3 Visual Agent Halos, Liquid Glass Badges & Ghost Previews | `feat/v0.3-ai-native-m3` | Completed (landing into `main`) |
| `v0.3` M4 Multi-Agent Spatial Sandboxes & Constraint-Based Layout Solver | *(queued)* | Next up once M3 lands |
