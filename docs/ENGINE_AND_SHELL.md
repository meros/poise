# Engine and shell: Poise as a stack, i3 as one application of it

Status: proposal, draft 1. Nothing is built.

## Goal

Poise becomes an **engine** for window systems. The i3 window manager with the SwayFX look is one **shell** on top of it.
A Windows 3.1 look on the i3 WM, or a Mac-like WM and look, should need no engine change beyond new general capabilities.

This is about crates, types and dependency direction inside one binary. Not goals: runtime plugins, a stable ABI, WASM,
a WM in another process, choosing a shell at runtime.

## Roles

- **Engine**: what is mechanically true. Clients, buffers, outputs, devices, hit-testing, animation, rendering, KMS, lock.
- **WM**: what the desktop means. Which windows exist where, grouped how, which one has focus. No pixels.
- **Look**: what that looks like. Frames, title bars, tabs, shadows, materials, motion. No policy.
- **Overlay**: a temporary mode on top, such as overview, palette, agent HUD.
- **Shell**: the crate that picks a WM, a look and overlays, and owns config format, bindings and compatibility IPC.

## Crates

```text
poise-math
poise-desktop      contract: ids, World, Arrangement, Shell/Wm/Look traits, effects
poise-scene        keyed scene graph, differ, springs, damage, hit tags
poise-input        key state and matching, gestures, hit-testing, grabs
poise-render       render graph, GLES, Vulkan
poise-backend      Smithay, DRM, devices, sockets, lock: "the engine"
poise-wm-i3        today's poise-wm without vocabulary and effects types
poise-look-fx      the look half of today's reconciler
poise-overlays     overview, palette, HUD, timeline
poise-shell-i3     wm-i3 + look-fx + overlays + sway config + sway IPC
poise-compositor   the binary: backend + shell-i3
```

Rules, checked in CI from `cargo metadata`:

1. No engine crate depends on a WM, look, overlay or shell crate.
2. WM and look crates never depend on each other. They meet in `poise-desktop`.
3. Only the shell crate names a combination. Only the binary names a shell.
4. WM crates do not depend on `poise-scene`. Look crates may.

## State: who owns what

| State | Owner | Others see it as |
| --- | --- | --- |
| Windows as clients describe them, outputs, usable areas | engine (`World`) | `&World` |
| Tree, workspaces, focus history, marks, rules, undo | WM | `&Arrangement` (and opaque snapshot bytes) |
| Hover and press on decorations, theme | look | scene nodes |
| Springs, ghosts, snapshots, damage | engine scene | nothing |
| Effective keyboard focus, grabs, lock | engine | `World.seat` |

`WindowId` is allocated by the engine when a toplevel is created. Today the WM allocates it.

## Contract

```rust
pub struct World { pub windows: Windows, pub outputs: Outputs, pub seat: SeatView, pub now: Instant }

pub struct ClientWindow {
    pub title: String, pub app_id: Option<String>, pub x11: Option<X11Props>, pub pid: Option<u32>,
    pub parent: Option<WindowId>, pub limits: SizeLimits, pub committed_size: Size,
    pub wants: Wants, pub decoration: DecorationMode, pub mapped: bool,
}

pub trait Shell {
    fn event(&mut self, world: &World, ev: Event, fx: &mut Vec<Effect>) -> Handled;
    fn arrange(&mut self, world: &World) -> &Arrangement;
    fn scene(&mut self, world: &World, out: &mut SceneBuilder);
    fn snapshot(&self) -> Vec<u8>;
    fn restore(&mut self, world: &World, bytes: &[u8]);
}

pub trait Wm {
    fn event(&mut self, world: &World, ev: &Event, fx: &mut Vec<Effect>) -> Handled;
    fn arrange(&mut self, world: &World, metrics: &dyn Metrics) -> &Arrangement;
}

/// The part of a look that layout needs. Pure: same input, same answer.
pub trait Metrics {
    fn frame(&self, f: &FrameDesc) -> Insets;
    fn group_header(&self, g: &GroupDesc) -> f32;
}

pub trait Look: Metrics {
    fn event(&mut self, world: &World, ev: &PartEvent) -> Redraw;
    fn scene(&mut self, world: &World, desk: &Arrangement, out: &mut SceneBuilder);
}

pub struct Arrangement {
    pub items: Vec<Item>,              // bottom to top
    pub focus: Option<WindowId>,
}
pub enum Item { Window(Placement), Group(GroupPlacement) }
pub struct Placement {
    pub window: WindowId, pub outer: Rect, pub content: Rect,
    pub states: WindowStates,          // tiled edges, fullscreen, maximised, minimised, urgent
    pub frame: FrameDesc, pub band: Band, pub change: Change,
}
```

- The engine holds `Box<dyn Shell>`. `Wm` and `Look` are conventions between a shell and its parts; the engine does not know them.
- The shell never calls the engine. It returns `Effect`s: close, spawn, warp pointer, output request, exit.
- `content` is computed once, in `arrange`, from `outer` and `Metrics`. Client configure, look and IPC all read it.
- A scene is declarative and keyed. The engine diffs it, runs springs, and keeps ghosts for removed nodes with an exit transition.
- Nodes carry a hit tag: client content, or a part (`Close`, `Title`, `Edge`, `Tab(n)`, `Custom`). A part click comes back as an event.

## One turn of the loop

1. Wayland, device or socket input changes `World` and yields events.
2. The engine handles what is its own: lock, reserved keys, popup grabs, client input.
3. Other events go to `shell.event`.
4. Before the next frame, if anything changed: `arrange` once, configures for changed sizes, `scene` once, diff.
5. Animation frames run in the engine only. With nothing animating, the loop sleeps.

## Who decides what

- **Focus:** the WM wants a window focused; the engine grants it unless lock, an exclusive layer surface, a popup grab or an overlay holds the seat.
- **Resize:** the engine owns configure/ack/commit and the frozen snapshot. The look picks how the gap is shown (crossfade, clip, stretch).
- **Layer-shell:** the engine places panels, because the protocol decides it. The WM sees the usable area. The look may attach materials by namespace.
- **Popups:** engine only. They follow their parent's transform.
- **Stacking:** bands Background, Bottom, Windows, Top, AboveTop (fullscreen), Overlay, Lock. The shell orders within Windows and AboveTop.
- **Lock:** while locked the engine does not call the shell for input and does not draw its scene.
- **Outputs:** the engine applies modes and positions. The shell sends requests from its config.

## Migration

1. Move ids, output types and effect types to `poise-desktop`.
2. Build `World`; the engine allocates `WindowId`.
3. WM produces `Arrangement`; the reconciler reads it and not `WmState`.
4. Split the reconciler: differ into scene, look into `poise-look-fx`. Add the fixture shell to the harness.
5. Add `Shell`; move bindings, config, IPC and overlays into `poise-shell-i3`.
