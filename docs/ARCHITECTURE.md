# Poise Architecture Blueprint

## 1. Core Thesis

Sway and SwayFX hit a hard ceiling because they couple **window management state**, **scene presentation**, **input hit-testing**, and **hardware scanout** into a rigid axis-aligned pipeline (`wlr_scene`). Poise eliminates this ceiling by separating the compositor into **four strictly decoupled planes** built in **Rust** on top of **Smithay** (using Smithay selectively for DRM/KMS, `libinput`, `libseat`, `XWayland`, `wayland-server`, and protocol state — **not** `smithay::desktop::Space` as our scene graph).

---

## 2. The Four Decoupled Planes

### Plane 1: `poise-wm` — Pure Logical WM Core (Zero GPU / Wayland Dependencies)
- **First-class i3/Sway invariants:** `Output -> Workspace -> Container Tree (SplitH | SplitV | Tabbed | Stacked)` + Floating layer + Scratchpad + Marks + Criteria/Rules + Focus history stack.
- **Decoupled workspaces & outputs:** Workspaces are independent logical entities dynamically assigned to outputs (clean hotplug, workspace migration, pinned workspaces).
- **Pluggable per-workspace layout engines:** Manual i3 container tree by default, with a clean layout trait so individual workspaces can opt into alternative layouts (scrolling strip, master-stack, scripted).
- **Snapshot-assisted async transactions:** Logical layout commits immediately and sends `xdg_toplevel.configure`; each animating window holds a frozen snapshot of its previous buffer and interpolates smoothly until the new buffer commits (with a tight per-window fallback deadline), never stalling unrelated windows or input.
- **100% headlessly testable:** Compiles in milliseconds with zero C/Wayland/GPU libraries; every invariant is covered by unit and property tests.

### Plane 2: `poise-scene` — Retained, Transformable, Multi-Instanced Scene Graph
- **`SurfaceStore` & zero-copy clones:** Wayland `wl_surface` (+ subsurface trees) live in a central store holding the latest GPU buffer handle plus a **frozen last-good-frame snapshot** (so obscured/minimized/off-workspace windows never render blank). Multiple `SurfaceInstanceNode` / `CloneNode` entries reference the same `SurfaceSource` with zero extra client rendering or CPU copies.
- **Reconciler + spring physics:** Diffs `poise-wm` state changes into scene targets driven by critically damped / configurable springs that preserve velocity across rapid interruptions.
- **Full transforms & subsurface masking:** Every node carries full 2D/3D transforms (`Mat4`), opacity, desaturation, and $C^2$ squircle SDF clip shapes. Complex multi-subsurface clients that require rounded clipping automatically route through a single offscreen `GroupNode` pass (preventing SwayFX-style subsurface bleed).

### Plane 3: `poise-input` — Unified Hit-Testing & Composition Mode Stack
- **Single source of truth for hit-testing:** Pointer/touch coordinates walk `poise-scene` via inverse node transforms, so clicking/dragging scaled, tilted, or cloned windows works natively.
- **Non-destructive Mode Stack:** `NormalMode` sits at the base. Experimental composition modes (`ExposeMode`, `WorkspaceOverviewMode`, `LiveSwitcherMode`, `DragToTileMode`, `MagnifierMode`) push onto the stack, override scene transforms/clones, and intercept input **without mutating `poise-wm`** until the user commits an action (which dispatches one atomic command back to `poise-wm`).

### Plane 4: `poise-render` — Render Graph DAG & Hardware Fast-Path
Compiles visible `poise-scene` subtrees per output into an explicit DAG of passes:
1. **Zero-copy fast-path analyzer (runs first):** Promotes fullscreen opaque windows (when unobstructed by blur/overlays/rounded clips) to **DRM Direct Scanout**, and video/cursor layers to **KMS Hardware Overlays** (`libliftoff` / atomic KMS).
2. **Damage-aware scheduler & blur caching:** Expands damage rectangles by blur radius for blurred surfaces and caches static backdrop Kawase blur pyramids (with optional `blur_xray` mode).
3. **Mipmapped thumbnail pre-pass:** Downscales high-DPI textures when rendered as tiny Exposé/switcher clones to avoid aliasing shimmer.
4. **Linear `F16` color pipeline:** Blends, blurs, shadows, and Oklab/Oklch gradients operate in linear half-float space, then tone-map/encode for `wp-color-management-v1`.
5. **Two-stage `RenderBackend` trait:**
   - **Stage 1 (v0.1 → daily driver):** Extended GLES3 (`GlesRenderer` + custom FBOs, `F16` targets, Dual-Kawase blur, explicit sync).
   - **Stage 2:** Native Vulkan 1.3 (`ash`, dynamic rendering, `VK_EXT_image_drm_format_modifier`, `VK_EXT_semaphore_drm_syncobj`) for full HDR10/scRGB and multi-GPU.
6. **Dedicated KMS/cursor thread (Phase 3):** Offloads atomic page-flips and hardware cursor plane updates off the main loop.

---

## 3. Protocol Capability Bus & Extensibility

Wayland protocols are thin adapters registered against internal capability traits (`ToplevelHost`, `LayerHost`, `WorkspaceProvider`, `CaptureTarget`, `BackdropEffectHost`, `ColorManager`), guarded by a privilege boundary (`wp-security-context-v1` + explicit privileged protocol allowlist).

### 3-Tier External Control & Plugin Model
1. **Tier 1 — Drop-in i3/Sway IPC (`SWAYSOCK`):** Wire-compatible JSON IPC so `waybar`, `swaymsg`, and existing scripts work immediately.
2. **Tier 2 — Typed Control RPC + Standard Shell Protocols:** `ext-workspace-v1`, `ext-foreign-toplevel-list-v1`, `ext-image-copy-capture-v1`, `ext-background-effect-v1`, plus a structured streaming socket.
3. **Tier 3 — Sandboxed Shaders & Extensions (Post-MVP):** Custom GLSL/WGSL transition shaders + fuel-budgeted WASM/Lua layouts and modes (crash-isolated, ABI-stable).

---

## 4. Workspace Crate Layout (Engineered for Fast Rust Recompilation)

Keep heavy dependencies (`smithay`, `drm`, `wayland-server`, `xkbcommon`) strictly quarantined at the edges so 90% of day-to-day edits recompile tiny pure-Rust leaf crates in `<1s`:

```text
crates/
├── poise-math/        # Pure geometry, Mat4, SDF primitives, springs, color (Oklab/Oklch) — 0 heavy deps
├── poise-wm/          # Plane 1: i3 container tree, workspaces, floating, marks, layout trait — depends only on poise-math
├── poise-scene/       # Plane 2: retained scene graph, SurfaceSource/clones, reconciler, damage — depends on poise-math, poise-wm
├── poise-input/       # Plane 3: hit-testing, keymap actions, Composition Mode Stack — depends on poise-wm, poise-scene
├── poise-ipc/         # i3/Sway IPC wire protocol + modern typed RPC types — depends on poise-wm
├── poise-config/      # KDL/TOML config schema, validation, hot-reload diffing — depends on poise-math, poise-wm
├── poise-render/      # Plane 4: Render Graph DAG, RenderBackend trait, GLES3/noop backends, shaders
├── poise-backend/     # Smithay integration: DRM/KMS, winit/nested, headless, libinput, Wayland protocol adapters
├── poise-compositor/  # Thin binary wiring everything together (`poise`)
├── poisectl/          # Fast thin CLI client (`poisectl`, Sway-compatible commands)
└── poise-harness/     # Test & dev harness: headless compositor runner, mock/real Wayland test clients, golden frame checks
```

### Fast-Recompilation Guardrails
- **`mold` linker** (`-C link-arg=-fuse-ld=mold`) + **`split-debuginfo = "unpacked"`** in `.cargo/config.toml`.
- **`dev` profile:** `opt-level = 0`, `debug = "line-tables-only"` for workspace crates (fast compile + clean backtraces), `[profile.dev.package."*"] opt-level = 2` (fast runtime in nested dev sessions without recompiling deps).
- **Thin crate boundaries & trait dispatch** where `smithay` types must never leak into `poise-wm`, `poise-scene`, `poise-input`, `poise-ipc`, or `poise-config`.
- **Nix `crane` `buildDepsOnly`** so CI and `nix flake check` cache all crates.io dependencies cleanly, plus `cargo-nextest` for parallel test runs.

---

## 5. Phased Roadmap

- **v0.1 Alpha (MVP Foundation):** SOTA Nix/Cargo workspace, fast incremental build setup, `poise-wm` i3 tree + property tests, `poise-scene` with spring animations + zero-copy clone primitives, `poise-input` hit-testing + basic mode stack, `poise-render` Render Graph with GLES3 + headless/noop backend, Smithay nested (winit/wayland) + headless backend, minimal `xdg-shell` clients tiling & moving/splitting/focusing, `SWAYSOCK` IPC basics, `poisectl`, and automated headless Wayland client integration tests.
- **v0.2 Daily Driver:** Full DRM/KMS + `libinput` + `libseat`, `XWayland`, `wlr-layer-shell`, `linux-drm-syncobj-v1`, multi-output fractional scaling, full Sway IPC parity.
- **v0.3 Visual Craft & Cloned Compositions:** Direct scanout & KMS overlay fast-path, `F16` linear blending, cached Dual-Kawase blur + `ext-background-effect-v1`, $C^2$ squircles + 1px HiDPI specular rims, Oklch borders, modern GPU tab/stack chrome, Exposé, Workspace Overview, Live Switcher, PiP mirror.
- **v0.4+ Scale-Up:** Dedicated KMS/cursor thread, `fifo-v1`/`commit-timing-v1`, custom shaders & sandboxed WASM/Lua extensions, Vulkan 1.3 (`ash`) + `wp-color-management-v1` HDR10.
