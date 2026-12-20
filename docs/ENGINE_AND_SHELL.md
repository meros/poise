# Engine and shell: Poise as a stack, i3 as one application of it

Status: proposal, draft 3. Nothing is built.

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

## Two contracts, not one

The engine needs to know very little about a desktop. The WM and the look share much more with each other. So there are two contracts:

- **`poise-shell`**, between engine and shell: windows, outputs, input, focus, sizes, and a scene to draw. It has no workspace, group, tab or title bar.
- **`poise-desktop`**, between WM and look: workspaces, groups, frames, labels, reasons for a change. The engine never sees it.

A shell that does not want our WM/look split can implement `poise-shell` alone.

## Crates

```text
poise-math
poise-scene        keyed scene graph, differ, transitions, damage, hit tags
poise-shell        engine contract: ids, World, Event, Effect, Plan, trait Shell      (uses scene)
poise-input        key state and matching, gestures, hit-testing, grabs
poise-render       render graph, GLES, Vulkan
poise-backend      Smithay, DRM, devices, sockets, lock: "the engine"
───────────────────────────────────────────────── the engine never depends on anything below
poise-desktop      WM/look contract: Desktop, Space, Group, Frame, Metrics, traits Wm and Look
poise-wm-i3        today's poise-wm, without vocabulary and effect types
poise-look-fx      the look half of today's reconciler
poise-overlays     overview, palette, HUD, timeline
poise-shell-i3     wm-i3 + look-fx + overlays + sway config + sway IPC
poise-compositor   the binary: backend + shell-i3
```

Rules, checked in CI from `cargo metadata`:

1. Nothing above the line depends on anything below it. Only the binary joins the two.
2. WM and look crates never depend on each other. They meet in `poise-desktop`.
3. Only a shell crate names a combination of WM and look.

## State: who owns what

| State | Owner | Others see it as |
| --- | --- | --- |
| Windows as clients describe them, outputs, usable areas, effective focus, lock | engine | `&World` |
| Surfaces, buffers, subsurfaces, popups, damage | engine | nothing; a scene names a window |
| Running transitions and ghosts of removed nodes | engine scene | nothing |
| Tree, workspaces, focus history, marks, rules, undo | WM | `&Desktop` |
| Hover and press on decorations, theme | look | scene nodes |
| Bindings, config format, IPC subscriptions | shell | nothing |

The engine allocates `WindowId` (the WM does today).

## Engine contract

```rust
pub trait Shell {
    /// Called inline, after the engine applied the change to `World`.
    fn event(&mut self, world: &World, ev: &Event, fx: &mut Effects) -> Handled;
    /// What clients must be told. Returns the cached plan when nothing changed.
    fn plan(&mut self, world: &World) -> &Plan;
    /// What to draw: one scene for all outputs. Called when a frame is due and the shell or World changed.
    fn scene(&mut self, world: &World, out: &mut SceneBuilder);
    fn snapshot(&self) -> Vec<u8>;
    fn restore(&mut self, world: &World, bytes: &[u8]);
}

pub struct Plan { pub windows: BTreeMap<WindowId, WindowPlan>, pub focus: Focus }   // every open window
pub struct WindowPlan {
    pub content: Rect,                 // layout coordinates in physical-pixel-snapped logical units, untransformed
    pub size: SizeRule,                // Exact, or ClientChooses
    pub states: WindowStates,          // tiled edges, fullscreen, maximised, resizing, activated
    pub visible: bool,                 // false also stops frame callbacks
}
pub enum Focus { Window(WindowId), Shell, None }       // Shell: an overlay has the keys

pub struct World { pub windows: Windows, pub outputs: Outputs, pub seat: SeatView, pub now: Instant }
pub struct ClientWindow {
    pub title: String, pub app_id: Option<String>, pub x11: Option<X11Props>, pub pid: Option<u32>,
    pub parent: Option<WindowId>, pub limits: SizeLimits, pub wants: Wants, pub decoration: DecorationMode,
    pub size: Size,                    // committed window geometry, not buffer size
    pub mapped: bool,                  // has content
}

pub enum Event {
    WindowOpened(WindowId),            // at the initial commit: title, app_id and parent are known
    WindowChanged(WindowId, What),     // title, mapped, wants, size (only when no newer configure is outstanding)
    WindowClosed(WindowId, Box<ClientWindow>),
    OutputAdded(OutputId), OutputChanged(OutputId), OutputRemoved(OutputId, Box<Output>),
    Key(KeyEvent),                     // has `inhibited` when a client asked for the shortcuts
    Pointer(PointerEvent),             // what is under it, and the part that was pressed (capture)
    Entered { target: Target, cause: EnterCause },     // the pointer moved, or the scene did
    Gesture(GestureEvent), Switch(SwitchEvent), Timer(TimerId),
    Ipc { client: IpcClient, bytes: Vec<u8> },
}
pub enum Effect {
    Close(WindowId), Spawn(Command), WarpPointer(Point), Output(OutputRequest), ToggleInhibitor,
    IpcSend { client: IpcClient, bytes: Vec<u8> }, SetTimer(TimerId, Duration), Exit,
}
```

Scene nodes have a stable key, a parent key, geometry, and a hit tag: client content or a part number that the shell chose.
A `Window(id)` node draws the whole surface tree; the engine adds subsurfaces, clipping passes and popups.
A window may be drawn several times, but exactly one node is its anchor, where popups attach.

Animatable properties (rect, opacity, colour, crossfade, and transform as scale, rotation and offset) carry a transition:
jump, spring, spring with a start velocity, or loop. The engine runs it. A look that needs something else asks for another `scene` call next frame.

Ghosts: a removed node with an exit transition keeps its texture and its world transform, cannot be hit, and is revived if its key returns.
A node that gets a new parent keeps its position and velocity on screen.

## WM and look contract

```rust
pub trait Wm {
    fn event(&mut self, world: &World, ev: &Event, fx: &mut Effects) -> Handled;
    fn desktop(&mut self, world: &World, metrics: &dyn Metrics) -> &Desktop;      // cached
    fn take_causes(&mut self) -> Vec<Cause>;   // why things changed since the last draw
}
/// What layout must know about a look. Pure: same input, same answer.
pub trait Metrics {
    fn frame(&self, f: &Frame, scale: f32) -> Insets;
    fn group(&self, g: &GroupDesc, outer: Rect, scale: f32) -> GroupMetrics;      // body and slot rects
}
pub trait Look: Metrics {
    fn event(&mut self, world: &World, ev: &PartEvent) -> Dirty;                  // nothing, scene, or metrics
    fn scene(&mut self, world: &World, desk: &Desktop, causes: &[Cause], out: &mut SceneBuilder);
}

pub struct Desktop { pub spaces: Vec<Space>, pub items: Vec<Item>, pub focus: Focus }   // items bottom to top
/// Things that move together, such as a workspace or the sticky layer.
pub struct Space { pub id: SpaceId, pub output: OutputId, pub clip: Rect, pub offset: Point, pub scale: f32, pub opacity: f32, pub motion: Motion }
pub enum Item { Window(Placement), Group(GroupPlacement) }
pub struct Placement { pub window: WindowId, pub space: SpaceId, pub layer: Layer, pub outer: Rect, pub plan: WindowPlan, pub frame: Frame }
pub struct GroupPlacement { pub id: GroupId, pub space: SpaceId, pub outer: Rect, pub body: Rect, pub slots: Vec<Slot>, pub kind: GroupKind }
pub struct Frame {
    pub kind: FrameKind,               // none, border only, title bar
    pub width: Option<f32>, pub edges: EdgeMask,       // WM policy; None means the look's default
    pub label: String, pub style: StyleOverrides,
}
pub enum Cause { Opened(ItemKey), Closed(ItemKey), Minimised { item: ItemKey, to: Rect }, SpaceSwitched { from: SpaceId, to: SpaceId }, Dragged(ItemKey) }
```

- `Desktop` is state only. Causes are kept until the next draw takes them, so several changes between two frames lose nothing.
- `plan.content` is computed once, from `outer`, `Metrics`, the client's size and pixel rounding. Configures, look and Sway IPC all read it.

## The loop

- A protocol handler applies its change to `World` and calls `shell.event` right there. `world` and `shell` are separate fields, so the borrow is legal. Effects are queued, never run inside.
- **Settle** = run effects, take `plan`, then send focus and configures. It happens before each key or button event, after each IPC message, and at the end of a dispatch. Never inside a Smithay focus callback. The number of rounds is bounded.
- To answer an IPC query the shell asks its own WM for a fresh `Desktop` first, so the reply has the new layout.
- **Shell first:** keys, buttons, axis and enter events go to the shell before the client. `Handled` means that the client does not get them. The engine pairs a release with its press.
- **Hits** use the last drawn scene, where things are on screen. Ghosts and windows that are no longer visible are skipped. Keyboard focus uses the plan.
- **Drag:** the client gets every motion event. The shell gets at most one per frame while it has a capture. Each window has at most one unanswered configure while it is being resized.
- **Draw** when a frame is due and something changed: `scene`, diff, damage per output, render. The differ writes only real changes.
- **A plain buffer commit** goes to the surface store and damage. The shell is not called.
- With nothing animating, the loop sleeps.

## Who decides what

- **Focus:** the shell says what should have it. Lock, an exclusive layer surface and a popup grab come first.
- **Resize:** the engine owns configure, ack by the real xdg serial, commit and the frozen frame. The look picks how the gap is shown.
- **Layer-shell:** the engine places panels, because the protocol decides it. The shell sees the usable area and may attach a material by namespace.
- **Bands:** Background, Bottom, Windows, Top, AboveTop (fullscreen and its dialogs), Overlay, Lock. The shell draws in Windows and AboveTop, its overlays in Overlay.
- **Lock:** the engine does not draw the shell's scene. The shell gets only keys and switches, with `world.seat.locked` set, and the engine accepts only a short list of effects. Capture and injected input are refused in one place, whoever asks. The lock is confirmed when every powered output has shown a frame drawn after it.
- **Outputs:** the engine applies modes and positions on request. With no outputs there are no configures.
- **Undo:** inside the WM, as an ordinary event. It must cope with windows that have closed since.
- **Live switch:** the engine keeps a map from host object to `WindowId`. After replay it calls `restore` once, then settles; no events come before that. The shell's snapshot goes to the host after changes, because a killed process cannot be asked.

## Migration

1. Move ids, output types and effect types out of `poise-wm`.
2. Build `World`; the engine allocates `WindowId`.
3. WM produces `Desktop`; the reconciler reads it and not `WmState`.
4. Split the reconciler: differ into scene, look into `poise-look-fx`. Add the fixture shell to the harness.
5. Add `poise-shell`; move bindings, config, IPC and overlays into `poise-shell-i3`.

## Review log

1. **Case tracing.** 16 findings, all accepted. The contract gained spaces, visibility, `gone`, style overrides, slot rects, pointer capture,
   IPC events and shell-first input. Arranging once per frame was wrong: settle and draw are now separate.
2. **Feasibility against Smithay and the code.** 12 findings, all accepted. The engine contract was split from the WM/look contract. Events are
   delivered inline, because Smithay's dispatch cannot yield between requests. Causes are no longer lost between two draws. Lock,
   ghosts, live switch, drag cost and buffer commits got explicit rules.
