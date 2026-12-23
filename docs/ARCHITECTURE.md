# Poise Architecture Blueprint

> Where this is going: [Engine and shell](ENGINE_AND_SHELL.md) separates the engine, the window manager and the look. This page describes the code as it is until those steps land.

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
- **Reconciler + spring physics** (in `poise-look-fx`): Diffs the `Desktop` that `poise-wm` describes into scene targets driven by critically damped / configurable springs that preserve velocity across rapid interruptions.
- **Full transforms & subsurface masking:** Every node carries full 2D/3D transforms (`Mat4`), opacity, desaturation, and $C^2$ squircle SDF clip shapes. Complex multi-subsurface clients that require rounded clipping automatically route through a single offscreen `GroupNode` pass (preventing SwayFX-style subsurface bleed).

### Plane 3: `poise-input` — Unified Hit-Testing & Composition Mode Stack
- **Single source of truth for hit-testing:** Pointer/touch coordinates walk `poise-scene` via inverse node transforms, so clicking/dragging scaled, tilted, or cloned windows works natively.
- **Non-destructive Mode Stack:** `NormalMode` sits at the base. Experimental composition modes (`ExposeMode`, `WorkspaceOverviewMode`, `LiveSwitcherMode`, `DragToTileMode`, `MagnifierMode`) push onto the stack, override scene transforms/clones, and intercept input **without mutating `poise-wm`** until the user commits an action (which dispatches one atomic command back to `poise-wm`).

### Plane 4: `poise-render` — Render Graph DAG & Hardware Fast-Path
Compiles visible `poise-scene` subtrees per output into an explicit DAG of passes:
1. **Zero-copy fast-path analyzer (runs first):** Promotes fullscreen opaque windows (when unobstructed by blur/overlays/rounded clips) to **DRM Direct Scanout**, and video/cursor layers to **KMS Hardware Overlays** (`libliftoff` / atomic KMS).
2. **Damage-aware scheduler & blur caching:** Expands damage rectangles by blur radius for blurred surfaces and caches static backdrop Kawase blur pyramids (with optional `blur_xray` mode).
3. **Mipmapped thumbnail pre-pass:** Downscales high-DPI textures when rendered as tiny Exposé/switcher clones to avoid aliasing shimmer.
4. **Linear `F16` color pipeline & `wp-color-management-v1` (v2):** Surfaces decode via exact per-surface EOTF (sRGB, Gamma 2.2/2.8, BT.1886, ST 2084 PQ, HLG, ExtendedLinear/scRGB, Power) anchored to reference white (`1.0 = reference_white_nits`) and convert via 3×3 Bradford-adapted gamut matrices into linear half-float (`RGBA16F`) working space where Oklch halos, Dual-Kawase blurs, shadows, and Liquid Glass optics execute. The presentation pass applies ITU-R BT.2408 Hermite knee tone-mapping and encodes to SDR sRGB, wide-gamut Display-P3, HDR10 BT.2020/PQ (including 10-bit `A2B10G10R10` + DRM `HDR_OUTPUT_METADATA` / `Colorspace=BT2020_RGB`), HLG, or scRGB. Direct scanout automatically demotes on `ColorSpaceMismatch` and promotes when surface and output color descriptions match.
   - **HDR10 outputs** (`output <name> hdr on|off`; unset: off, `HDR_BY_DEFAULT` in `drm/hdr.rs`; the laptop's own panel stays black with it, see [HARDWARE.md](HARDWARE.md#hdr-on-the-built-in-panel)). `on` needs a connector with `HDR_OUTPUT_METADATA` and `BT2020_RGB`, an EDID that says PQ and 10 bits, and a 10-bit scanout format; else the output stays SDR. Peak, frame average, black and primaries come from the EDID.
     - *Same scene as on an SDR output*: the scene is linear sRGB, and only the last pass differs. It gives SDR light the gamma 2.2 of an SDR panel, applies the gamma-control ramp, and encodes to BT.2020 PQ. The scene target is `RGBA16F` only while HDR or wide-gamut content is shown and for 10 s after it (`RenderGraph::needs_float_scene`, `scene_format_for`). Captures use the SDR encoding.
     - *SDR white*: `sdr_brightness <nits>|auto`. `auto` follows a backlight that counts in cd/m² (its maximum is the EDID's frame average), else 203. Whether such a panel also dims a PQ picture itself is not documented: `poise_hdr_dimming panel|poise` over IPC switches between the two assumptions.
     - *Switching*: the connector is switched only while its CRTC is dark, after a test commit, so no frame is shown with the wrong encoding. A refusal at the test, the switch or the first frame goes back to SDR and stands until the `hdr` setting changes. Poise's own VT switch turns HDR off first. After a crash the connector keeps PQ until the next compositor sets it.
     - *Check*: `dev/run-vkms-hdr.sh`. vkms has no HDR, so `POISE_TEST_HDR` pretends it and refuses it at one step.
5. **Two-stage `Plane4Renderer` (`--renderer auto|gles|vulkan`):**
   - **Stage 1 (GLES3):** Extended GLES3 (`GlesRenderer` + custom FBOs, `F16` targets, Dual-Kawase blur, explicit sync), which draws the real screen (DRM/KMS) always, whatever `--renderer` says, and is the fallback elsewhere when Vulkan 1.3 or an ICD is unavailable.
   - **Stage 2 (Vulkan 1.3):** Native Vulkan 1.3 renderer (`crates/poise-render/src/vulkan/`, dynamically loading `libvulkan.so.1`) that draws with the GLES shader sources, compiled to SPIR-V by `build.rs`. Its picture is compared with the GLES one, pixel by pixel, on llvmpipe and Lavapipe inside `nix flake check`. See `docs/VULKAN.md`. Offscreen only so far: the DRM/KMS backend probes Vulkan but does not draw with it.
6. **Dedicated KMS/cursor thread (Phase 3):** Offloads atomic page-flips and hardware cursor plane updates off the main loop.

---

## 3. Protocol Capability Bus & Extensibility

Wayland protocols are thin adapters registered against internal capability traits (`ToplevelHost`, `LayerHost`, `WorkspaceProvider`, `CaptureTarget`, `BackdropEffectHost`, `ColorManager`), guarded by a privilege boundary (`wp-security-context-v1` + explicit privileged protocol allowlist).

### 3-Tier External Control & Plugin Model
1. **Tier 1 — Drop-in i3/Sway IPC (`SWAYSOCK`):** Wire-compatible JSON IPC so `waybar`, `swaymsg`, and existing scripts work immediately.
2. **Tier 2 — Typed Control RPC + Standard Shell Protocols:** `ext-foreign-toplevel-list-v1`, `ext-image-copy-capture-v1`, `wlrfx-background-effect-shape-v1`, plus a structured streaming socket. `ext-workspace-v1` and `ext-background-effect-v1` are planned, not built.
3. **Tier 3 — Sandboxed Shaders & Extensions (Post-MVP):** Custom GLSL/WGSL transition shaders + fuel-budgeted WASM/Lua layouts and modes (crash-isolated, ABI-stable).

---

### XWayland: xwayland-satellite, not Smithay `X11Wm`

X11 apps (Steam, older Electron builds, Java/Wine tools) run through
[`xwayland-satellite`](https://github.com/Supreeeme/xwayland-satellite), which Poise starts on
demand (`crates/poise-backend/src/xwayland.rs`). Satellite is a rootless X11 window manager and
Wayland client in one process: it runs `Xwayland`, manages its windows, and shows each one to
Poise as an ordinary `xdg_toplevel` (menus, tooltips and override-redirect windows as
`xdg_popup`). Poise never speaks X11 itself.

**Why not Smithay's built-in `xwayland` + `X11Wm`?** It does not fit the backend state model.
`PoiseState` uses bare `WlSurface` as the seat's `KeyboardFocus`/`PointerFocus`/`TouchFocus`, and
every input path in `state.rs` (pointer motion and buttons, keyboard focus, session lock, layer
focus) is written against it. `X11Wm` needs focus targets that can also be an `X11Surface`
(its `KeyboardTarget::enter` is what sends `SetInputFocus`/`WM_TAKE_FOCUS`), i.e. a focus enum
threaded through all of those paths, plus an `XwmHandler` with ~20 callbacks (configure/stacking
requests, override-redirect tracking, `xwayland_shell` surface association) and X11<->Wayland
selection bridging in the `SelectionHandler`. That is a broad rewrite of the busiest file in the
backend, while several feature branches edit it concurrently. Satellite keeps all of that out of
process:

| | Smithay `X11Wm` | xwayland-satellite (chosen) |
| --- | --- | --- |
| Changes to `state.rs` | focus-target enum, XWM handler, selection bridge | three fields and a handful of one-line hooks |
| Crash isolation | an X11 bug can take down the compositor | satellite or Xwayland can crash; Poise restarts it on the next X11 connection |
| Clipboard / primary bridging | compositor code | built in (X11 `CLIPBOARD`/`PRIMARY` <-> `wl_data_device`/primary selection) |
| HiDPI | compositor policy | built in (see below) |
| Window types, transient-for, size hints | full X11 detail | translated to xdg semantics (see below) |
| Extra runtime dependency | none | `xwayland-satellite` (packaged in nixpkgs, wrapped onto `PATH`) |

The cost is X11 detail that does not survive the translation (`instance`, `window_role` and the
raw `_NET_WM_WINDOW_TYPE` are not visible to Poise). The placement policy in
`poise-wm/src/placement.rs` still takes the full X11 hints, so moving to `X11Wm` later only
changes where the hints come from.

**Lazy start.** At startup Poise reserves the first free X display: `/tmp/.X<n>-lock` (taken over
when its owner pid is dead), the `/tmp/.X11-unix/X<n>` socket and its abstract twin. `DISPLAY=:<n>`
is set for every spawned command (`exec`, `exec_always`, bindings) and, on bare metal, exported to
systemd and D-Bus activation with the other session variables (`start_systemd_session`).
Nothing else runs: the first X11 connection wakes a calloop source, which starts `xwayland-satellite :<n> -listenfd <unix> -listenfd <abstract>` with the
listening sockets inherited, so satellite (and the Xwayland it launches) accepts that same
connection. If satellite exits, the sources are re-armed and the next X11 client starts it again;
if it exits within 10 s of starting, re-arming backs off (1 s doubling to 60 s) so a broken install
cannot crash-loop. Satellite needs `XDG_RUNTIME_DIR`; when the session has none (CI sandboxes),
Poise gives it a private `0700` directory.
Satellite gets the same sanitized environment as every launched app (`crates/poise-host/src/child_env.rs`): Xwayland
loaded against Poise's Mesa build segfaults at startup.
`xwayland disable` (Sway syntax, also `xwayland = "disable"` in TOML) reserves nothing and
removes `DISPLAY` from children; `xwayland force` starts satellite at startup.
`poisectl`/`swaymsg poise_xwayland` reports the display and whether satellite runs.
The binary is taken from `$POISE_XWAYLAND_SATELLITE` or `PATH`; the Nix package wraps
`xwayland-satellite` and `Xwayland` onto `PATH`.

**Which windows are X11.** Poise recognises satellite by the peer pid of its Wayland connection
(the process Poise spawned). A private `WAYLAND_SOCKET` connection does not work: satellite starts
Xwayland before it connects itself, and Xwayland inherits and steals it. Every toplevel of that
client gets `shell: "xwayland"` in the tree. Its `app_id` is the X11 `WM_CLASS` class, which Poise reports as
Sway does: `app_id: null`, `window_properties: {class, instance, title}`, and matches with
`[class="..."]` criteria and `for_window [class="..."]` rules (`[app_id=...]` matches Wayland
windows only; `[shell="xwayland"]` matches all X11 windows).

**Placement.** `poise_wm::placement::initial_placement` decides on the first commit of every
toplevel, Wayland or X11:

| Hint (X11 source -> what Poise sees through satellite) | Placement |
| --- | --- |
| override-redirect; `_NET_WM_WINDOW_TYPE` menu, dropdown, popup menu, tooltip, combo, DnD, notification -> `xdg_popup` | unmanaged: drawn above windows at its own position, never in the tree |
| `WM_TRANSIENT_FOR`, untyped transients, `_NET_WM_WINDOW_TYPE_DIALOG` -> `xdg_toplevel.set_parent` | floating |
| `WM_NORMAL_HINTS` min == max -> `xdg_toplevel` min/max size | floating, centred at that size |
| everything else | tiled |

`for_window` rules run afterwards and can override the result. `xdg_popup`s (Wayland and X11
alike) are placed by `crates/poise-backend/src/popups.rs`: positioner geometry unconstrained
against the parent's output, a scene node above windows and the `top` layer, and dismissal of
grabbing popups on a click outside them.

**X11 coordinates.** Wayland never tells a client where its window is, so to X11 clients every
toplevel sits at its output's origin. Menus that toolkits place relative to their own window land
correctly; an X11 app that positions windows at absolute root coordinates, or reads the position
of another app's window, sees these coordinates and not Poise's layout.

**HiDPI policy.** Poise does not scale X11 windows itself. Satellite gives the X server one
global scale: it picks the scale of the *smallest* output scale in use, renders X11 clients at
that many physical pixels per logical pixel and has Poise scale the buffers through
`wp_viewporter`, and publishes the matching `Xft/DPI` / `Gdk/WindowScalingFactor` through its
XSETTINGS manager (it steps aside if another XSETTINGS manager runs). GTK and Qt X11 apps come
out sharp at integer scales; on mixed-DPI setups text is sized for the lowest-DPI output, and
apps that ignore XSETTINGS (Wine, some Java) need per-app settings (`GDK_SCALE`, `QT_SCALE_FACTOR`,
Wine's DPI setting). This is the same trade-off Sway's `xwayland force`/`scale` discussion and
niri make; it keeps X11 sharp on the common single-HiDPI-laptop setup without compositor work.

### Live switch: `poise-host` in front of Poise (opt-in)

`poise-host -- poise <args>` puts a small process between the apps and Poise
([LIVE_SWITCH.md](LIVE_SWITCH.md)). The host accepts every app connection and opens one connection
per app to Poise, decodes the wire format with the protocol tables Poise sends when it connects, and
keeps a ledger of the live objects. When Poise exits, crashes or hangs, the host starts a new one
and replays each ledger into it; the apps never see their socket close. Poise sends the host a WM
snapshot (`poise_wm::WmSession`, versioned) so windows keep their workspace, place and focus; the
host also keeps the lock state, serials, global names and the X11 sockets with
`xwayland-satellite`. The host has no Smithay and no GPU code, and it knows protocols only through
the tables and a short list of rules (`crates/poise-host/src/rules.rs`). Without the host, Poise
runs as before.

---

## 4. Workspace Crate Layout (Engineered for Fast Rust Recompilation)

Keep heavy dependencies (`smithay`, `drm`, `wayland-server`, `xkbcommon`) strictly quarantined at the edges so 90% of day-to-day edits recompile tiny pure-Rust leaf crates in `<1s`:

```text
crates/
├── poise-math/        # Pure geometry, Mat4, SDF primitives, springs, color (Oklab/Oklch) — 0 heavy deps
├── poise-types/       # Shared vocabulary: window and output ids, output settings, materials, layer-shell types — depends only on poise-math
├── poise-shell/       # Contract between engine and shell; so far the Plan that clients and the keyboard are told — depends on poise-math, poise-types
├── poise-desktop/     # Contract between WM and look: Desktop, frames, style overrides, look metrics — depends on poise-math, poise-types, poise-shell
├── poise-wm/          # Plane 1: i3 container tree, workspaces, floating, marks, layout trait, and the Desktop it shows — depends on poise-math, poise-types, poise-shell, poise-desktop
├── poise-scene/       # Plane 2: retained scene graph, SurfaceSource/clones, overlay data, damage, motion — depends on poise-math, poise-types
├── poise-look-fx/     # The look: the reconciler that turns a Desktop into scene nodes, and the AI overlays — depends on poise-math, poise-types, poise-scene, poise-desktop, poise-shell
├── poise-input/       # Plane 3: hit-testing, keymap actions, Composition Mode Stack — depends on poise-wm, poise-scene, poise-look-fx
├── poise-ipc/         # i3/Sway IPC wire protocol + modern typed RPC types — depends on poise-wm
├── poise-config/      # KDL/TOML config schema, validation, hot-reload diffing — depends on poise-math, poise-wm
├── poise-render/      # Plane 4: Render Graph DAG, RenderBackend trait, GLES3/noop backends, shaders — depends on poise-math, poise-types, poise-scene
├── poise-backend/     # Smithay integration: DRM/KMS, winit/nested, headless, libinput, Wayland protocol adapters
├── poise-compositor/  # Thin binary wiring everything together (`poise`)
├── poisectl/          # Fast thin CLI client (`poisectl`, Sway-compatible commands)
├── poise-host/        # Optional process in front of Poise: owns app connections, ledger + replay, X11 sockets (`poise-host`) — no Smithay, no GPU
├── poise-testkit/     # For tests only: the glue between WM, agent presence and look that the backend has (Fx)
├── poise-harness/     # Test & dev harness: headless compositor runner, mock/real Wayland test clients, golden frame checks
└── poise-bench/       # The performance baseline bench (docs/PERFORMANCE.md)
```

### Fast-Recompilation Guardrails
- **`mold` linker** (`-C link-arg=-fuse-ld=mold`) + **`split-debuginfo = "unpacked"`** in `.cargo/config.toml`.
- **`dev` profile:** `opt-level = 0`, `debug = "line-tables-only"` for workspace crates (fast compile + clean backtraces), `[profile.dev.package."*"] opt-level = 2` (fast runtime in nested dev sessions without recompiling deps).
- **Thin crate boundaries & trait dispatch** where `smithay` types must never leak into `poise-wm`, `poise-scene`, `poise-input`, `poise-ipc`, or `poise-config`.
- **Nix `crane` `buildDepsOnly`** so CI and `nix flake check` cache all crates.io dependencies cleanly, plus `cargo-nextest` for parallel test runs.

---

## 5. Phased Roadmap

- **v0.1 Alpha (MVP Foundation):** SOTA Nix/Cargo workspace, fast incremental build setup, `poise-wm` i3 tree + property tests, `poise-scene` with spring animations + zero-copy clone primitives, `poise-input` hit-testing + basic mode stack, `poise-render` Render Graph with GLES3 + headless/noop backend, Smithay nested (winit/wayland) + headless backend, minimal `xdg-shell` clients tiling & moving/splitting/focusing, `SWAYSOCK` IPC basics, `poisectl`, and automated headless Wayland client integration tests.
- **v0.2 Daily Driver:** Full DRM/KMS + `libinput` + `libseat`, `XWayland`, `wlr-layer-shell`, `linux-drm-syncobj-v1`, multi-output fractional scaling (outputs with different scales: being fixed in `fix/per-output-scale`), full Sway IPC parity.
- **v0.3 Visual Craft & Cloned Compositions:** Direct scanout & KMS overlay fast-path, `F16` linear blending, cached Dual-Kawase blur + `wlrfx-background-effect-shape-v1`, $C^2$ squircles + 1px HiDPI specular rims, Oklch borders, modern GPU tab/stack chrome, Exposé, Workspace Overview, Live Switcher, PiP mirror.
- **v0.4+ Scale-Up:** Dedicated KMS/cursor thread, `fifo-v1`/`commit-timing-v1`, custom shaders & sandboxed WASM/Lua extensions, Vulkan 1.3 linear `F16` backend + `wp-color-management-v1` HDR10 (shipped in `v0.6` M2; the real screen still draws with GLES3).
