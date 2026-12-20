# Engine and shell: Poise as a stack, i3 as one application of it

Status: proposal, draft 2. Nothing is built.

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
pub trait Shell {
    /// One event at a time, after the engine applied it to `World`.
    fn event(&mut self, world: &World, ev: &Event, fx: &mut Vec<Effect>) -> Handled;
    /// Cheap and pure apart from caching. Called by settle, when the shell said it is dirty.
    fn arrange(&mut self, world: &World) -> &Arrangement;
    /// Called at most once per output frame, only when something to draw changed.
    fn scene(&mut self, world: &World, out: &mut SceneBuilder);
    /// For live switch only. `restore` reconciles old bytes against the windows that exist now.
    fn snapshot(&self) -> Vec<u8>;
    fn restore(&mut self, world: &World, bytes: &[u8]);
}

pub struct World { pub windows: Windows, pub outputs: Outputs, pub seat: SeatView, pub now: Instant }
pub struct ClientWindow {
    pub title: String, pub app_id: Option<String>, pub x11: Option<X11Props>, pub pid: Option<u32>,
    pub parent: Option<WindowId>, pub limits: SizeLimits,
    pub size: Size,                    // committed window geometry, not buffer size
    pub wants: Wants,                  // fullscreen, maximise, minimise, urgent
    pub decoration: DecorationMode,
}

pub enum Event {
    WindowOpened(WindowId),            // at the initial commit: title, app_id and parent are known
    WindowChanged(WindowId, What),
    WindowClosed(WindowId, Box<ClientWindow>),
    ClientResized(WindowId),           // only when no newer configure is outstanding
    OutputAdded(OutputId), OutputChanged(OutputId), OutputRemoved(OutputId, Box<Output>),
    Key(KeyEvent),                     // has `inhibited` when a client asked for the shortcuts
    Pointer(PointerEvent),             // what is under it, and the part that was pressed (capture)
    Entered { target: Target, cause: EnterCause },
    Gesture(GestureEvent), Switch(SwitchEvent),
    Ipc { client: IpcClient, bytes: Vec<u8> },
    Timer(TimerId),
}
pub enum Effect {
    Close(WindowId), Spawn(Command), WarpPointer(Point), Output(OutputRequest),
    ToggleInhibitor, IpcSend { client: IpcClient, bytes: Vec<u8> }, SetTimer(TimerId, Duration), Exit,
}

pub struct Arrangement {
    pub spaces: Vec<Space>,
    pub items: Vec<Item>,              // bottom to top; every open window is in here once
    pub focus: Focus,                  // Window(id) | Shell (an overlay has the keys) | None
    pub gone: Vec<(ItemKey, Reason)>,  // left since the last arrange: closed, hidden, moved space
}
/// Things that move together: a workspace, the scratchpad, the sticky layer.
pub struct Space {
    pub id: SpaceId, pub output: OutputId, pub clip: Rect,
    pub transform: Mat4, pub opacity: f32, pub enter_from: Option<Mat4>,
}
pub enum Item { Window(Placement), Group(GroupPlacement) }
pub struct Placement {
    pub window: WindowId, pub space: SpaceId, pub band: Band, pub visible: bool,
    pub outer: Rect, pub content: Rect,    // layout coordinates, never transformed
    pub ask: Option<Size>,                 // None: the client picks its size
    pub states: WindowStates,              // tiled edges, fullscreen, maximised, minimised, resizing
    pub frame: FrameDesc, pub change: Change,
}
pub struct GroupPlacement {
    pub group: GroupId, pub space: SpaceId, pub visible: bool,
    pub outer: Rect, pub body: Rect, pub slots: Vec<Slot>, pub kind: GroupKind,
}
pub struct Slot { pub child: ItemKey, pub rect: Rect, pub label: String, pub state: SlotState, pub style: StyleOverrides }
pub struct FrameDesc {
    pub kind: FrameKind,               // none, border only, title bar
    pub width: Option<f32>, pub edges: EdgeMask,   // WM policy; None means the look's default
    pub label: String, pub focused: bool, pub style: StyleOverrides,
}
```

A shell is normally built from a WM and a look. These traits are a convention for shell authors; the engine does not know them.

```rust
pub trait Wm {
    fn event(&mut self, world: &World, ev: &Event, fx: &mut Vec<Effect>) -> Handled;
    fn arrange(&mut self, world: &World, metrics: &dyn Metrics) -> &Arrangement;
}
/// What layout must know about a look. Pure: same input, same answer.
pub trait Metrics {
    fn frame(&self, f: &FrameDesc) -> Insets;
    fn group(&self, g: &GroupDesc, outer: Rect) -> GroupMetrics;   // body and slot rects
}
pub trait Look: Metrics {
    fn event(&mut self, world: &World, ev: &PartEvent) -> Dirty;   // nothing, scene, or metrics
    fn scene(&mut self, world: &World, desk: &Arrangement, out: &mut SceneBuilder);
}
```

- The shell never calls the engine. It returns effects.
- `content` is computed once, in `arrange`. Client configures, the look and Sway IPC all read that value.
- The scene is declarative and keyed. The engine diffs it, runs springs, and keeps a ghost of a removed node while its exit transition runs.
- Nodes carry a hit tag: client content, or a part such as `Close`, `Title`, `Edge(e)`, `Tab { group, child }`. A press captures: until the last release, pointer events carry the pressed part.
- A window may be drawn several times. Exactly one node is its anchor; popups and IME popups attach there and use `content` for constraints.

## One turn of the loop

1. Take **one** input: a client request, a device event, an IPC message, a timer.
2. The engine handles what is its own: lock, reserved keys (VT switch, emergency exit), popup grabs, layer-shell clients.
3. It applies the change to `World` and calls `shell.event`. Keys, buttons, axis and enter events go to the shell before the client; `Handled` means that the client does not get them. The engine pairs each release with its press.
4. **Settle**, if dirty: `arrange`, then focus, configures and hit geometry. The next key goes to the right window and an IPC reply reads the new layout. Nothing is drawn.
5. Repeat until the queue is empty.
6. **Draw**, per output when a frame is due and something changed: `scene`, diff, render.
7. Animation frames run in the engine alone. With nothing animating, the loop sleeps.

## Who decides what

- **Focus:** the WM says what should have focus. Lock, an exclusive layer surface and a popup grab come first.
- **Resize:** the engine owns configure, ack by the real xdg serial, commit and the frozen snapshot. The look picks how the gap is shown (crossfade, clip, stretch).
- **Layer-shell:** the engine places panels, because the protocol decides it. The WM sees the usable area. The look may attach materials by namespace.
- **Popups:** engine only.
- **Bands:** Background, Bottom, Windows, Top, AboveTop (fullscreen and its dialogs), Overlay, Lock. The shell orders within Windows and AboveTop.
- **Lock:** while locked, the engine gives the shell no input and does not draw its scene.
- **Outputs:** the engine applies modes and positions on request. With no outputs there are no configures.
- **Undo:** inside the WM, as an ordinary event. It must cope with windows that have closed since.

## Migration

1. Move ids, output types and effect types to `poise-desktop`.
2. Build `World`; the engine allocates `WindowId`.
3. WM produces `Arrangement`; the reconciler reads it and not `WmState`.
4. Split the reconciler: differ into scene, look into `poise-look-fx`. Add the fixture shell to the harness.
5. Add `Shell`; move bindings, config, IPC and overlays into `poise-shell-i3`.

## Review log

1. **Case tracing.** 16 findings, all accepted. The contract gained spaces, visibility, `gone`, style overrides, slot rects, pointer capture,
   IPC events and shell-first input. Arranging once per frame was wrong: settle and draw are now separate.
