# Engine and shell: Poise as a stack, i3 as one application of it

Status: proposal, draft 4. Nothing is built. The Rust below is a sketch that shows who knows what, not a final API.

## Goal

Poise becomes an **engine** for window systems. The i3 window manager with the SwayFX look is one **shell** on top of it.
A Windows 3.1 look on the i3 WM, or a Mac-like WM and look, should need no engine change except new general capabilities.

This is about crates, types and dependency direction inside one binary. Not goals: runtime plugins, a stable ABI, WASM,
a WM in another process, choosing a shell at runtime.

## Words

- **Engine**: what is mechanically true. Clients, buffers, outputs, devices, hit-testing, transitions, rendering, KMS, lock.
- **WM**: what the desktop means. Which windows exist where, how they are grouped, which one should have focus. No pixels.
- **Look**: what that looks like. Frames, title bars, tabs, shadows, materials, motion, wallpaper. No policy.
- **Shell**: the crate that combines one WM and one look, and owns bindings, config format, overlays (overview, palette, HUD), Sway IPC and AI tools.
- **World**: the engine's read-only description of windows, outputs, devices and seat.
- **Plan**: what the shell wants clients and the keyboard to be told.
- **Scene**: what the shell wants drawn.
- **Desktop**: what the WM tells the look.

## Two contracts

The engine needs to know very little about a desktop. A WM and a look share much more with each other. So:

1. **`poise-shell`**, engine and shell: World and events in; plan, scene and effects out. No workspace, group, tab or title bar.
2. **`poise-desktop`**, WM and look: workspaces, groups, frames, labels. The engine never sees it. It is *not* neutral: it describes
   desktops with framed windows in movable spaces. A shell that does not fit can skip it and implement the first contract alone.

```text
            events, &World                      &Desktop
  engine ───────────────────▶ shell: WM ─────────────────────▶ look
     ▲                              │                            │
     ├───────── plan, effects ──────┘                            │
     └───────── scene ───────────────────────────────────────────┘
```

## Crates

```text
poise-math
poise-scene        keyed scene nodes, differ, transitions, materials, damage, hit tags
poise-shell        contract 1: ids, World, Event, Effect, Plan, trait Shell
poise-input        key state and matching, gestures, hit-testing
poise-render       render graph, GLES, Vulkan, text
poise-backend      Smithay, DRM, devices, sockets, lock: "the engine"
─────────────────────────────── nothing above depends on anything below
poise-desktop      contract 2: Desktop, Part, LookMetrics
poise-wm-i3        today's poise-wm, without vocabulary and effect types
poise-look-fx      the look half of today's reconciler
poise-ai           control plane; uses contract 1 and wm-i3
poise-config, poise-ipc    sway config and wire formats
poise-shell-i3     combines all of these
poise-compositor   the binary: backend + shell-i3
```

Two rules, checked in CI from `cargo metadata`: nothing above the line depends on anything below it, and WM and look crates never
depend on each other. The harness tests the engine with a small fixture shell, and the product with `poise-shell-i3`.

## State: who owns what

| State | Owner | Others see it as |
| --- | --- | --- |
| Windows as clients describe them, outputs, usable areas, devices, effective focus, lock | engine | `&World` |
| Surfaces, buffers, subsurfaces, popups, damage, configure serials, frozen frames | engine | nothing; a scene names a window |
| Running transitions, ghosts of removed nodes | engine (scene) | nothing |
| Tree, workspaces, focus history, marks, rules, undo | WM | `&Desktop` |
| Theme, hover and press on decorations | look | scene nodes |
| Bindings, config, overlays, IPC subscriptions, agent status | shell | nothing |

The engine allocates `WindowId`. The WM does so today.

## Contract 1: engine and shell

```rust
pub trait Shell {
    fn event(&mut self, world: &World, ev: &Event, fx: &mut Effects) -> Handled;
    fn plan(&mut self, world: &World) -> &Plan;                     // cached when nothing changed
    fn scene(&mut self, world: &World, out: &mut SceneBuilder);     // one scene for all outputs
    fn snapshot(&self) -> Vec<u8>;                                  // for live switch
    fn restore(&mut self, world: &World, bytes: &[u8]);
}

pub struct Plan { pub windows: BTreeMap<WindowId, WindowPlan>, pub focus: Focus }   // every open window
pub struct WindowPlan {
    pub content: Rect,          // layout coordinates, snapped to pixels, never transformed
    pub size: SizeRule,         // Exact, or ClientChooses
    pub states: WindowStates,   // tiled edges, fullscreen, maximised, resizing, activated
    pub active: bool,           // false: takes no input, and the client may be told it is suspended
}
pub enum Focus { Window(WindowId), Shell, None }      // Shell: an overlay has the keys
```

**World** per window: title, app id, X11 properties, pid, parent, size limits, requests (fullscreen, maximise, minimise, urgent),
decoration mode, committed geometry size, and whether it has content. Also outputs, input devices, seat state with `locked`, time, frame statistics.

**Events:** window opened (at its initial commit, so title and parent are known), changed, closed (with its last state); output and
device added, changed, removed; key, pointer, enter, gesture, switch, timer; a message on a named socket; a finished capture; content changed (opt-in).

**Effects:** close, spawn, warp pointer, cursor shape, dismiss popups, timer, send on a socket, configure the engine (devices, outputs,
cursor theme), capture a window, inject input, watch content, toggle the shortcuts inhibitor, exit.

**Scene** nodes have a stable key, a parent, geometry, a band and a hit tag (client content, or an opaque number that the shell decodes).

- `Window(id)` draws the whole surface tree. The engine adds subsurfaces, clipping passes and popups. A window may be drawn several times; one node is its anchor, where popups attach.
- The engine sends frame callbacks to windows that are drawn, whatever the plan says. A window that shrinks into a dock stays live.
- Layer-shell panels are the engine's nodes. The shell can attach a material to them by namespace.
- Rect, opacity, colour, crossfade and transform (as scale, rotation, offset) can carry a transition: jump, spring, or spring with a start velocity. The engine runs it. A look that needs another kind of motion asks for a `scene` call on the next frame.
- A removed node with an exit transition becomes a ghost: it keeps its texture and place, cannot be hit, and is revived if its key returns.
- Materials (blur, shadow, glass) are general engine capabilities with parameters. The look chooses them.

## Contract 2: WM and look

```rust
pub struct Desktop { pub spaces: Vec<Space>, pub items: Vec<Item>, pub focus: Focus, pub cause: Option<Cause> }
pub struct Space { pub id: SpaceId, pub output: OutputId, pub clip: Rect, pub view: View }   // View: offset, scale, opacity, motion
pub enum Item { Window(Placement), Group(Group) }                                            // bottom to top
pub struct Placement { pub window: WindowId, pub space: SpaceId, pub outer: Rect, pub plan: WindowPlan, pub frame: Frame }
pub struct Group { pub id: GroupId, pub space: SpaceId, pub outer: Rect, pub body: Rect, pub slots: Vec<Slot>, pub kind: GroupKind }
pub struct Frame { pub kind: FrameKind, pub width: Option<f32>, pub edges: EdgeMask, pub label: String, pub style: StyleOverrides }

/// What layout must know about a look. Plain data, made by the look for one output scale.
pub struct LookMetrics { pub frames: [Insets; FrameKind::COUNT], pub strip: f32, pub min_content: Size }

/// What a decoration means. The look draws it, the WM acts on it.
pub enum Part { Title, Close, Minimise, Maximise, Menu, Edge(Edge), Slot { group: GroupId, child: ItemKey } }
```

- WM: `desktop(&World, &LookMetrics) -> &Desktop` and `event(...)`, which also takes a `Part` that was clicked or dragged.
- Look: `metrics(scale) -> LookMetrics`, `scene(&World, &Desktop, out)`, and hover and press on its parts.
- The shell derives the engine's `Plan` from `Desktop` in one function.
- `content` is computed once, from `outer`, the metrics, the client's size and pixel rounding. Configures, look and Sway IPC all read it.
- Opened and closed items show in the key diff. `Cause` is only for what a diff cannot show: minimised to a place, or a space switch with its direction. It is kept until a draw has used it.
- The shell turns things like agent status into `StyleOverrides`. Neither WM nor look knows the word "agent".

## The loop

- **Inline events.** A protocol handler applies its change to `World` and calls `shell.event` right there. `World` and shell are separate fields, so the borrow is legal. Effects are queued.
- **Settle**: run effects, take `plan`, send focus and configures. It happens before each key or button, after each socket message, and at the end of a dispatch, but never inside a Smithay focus callback. The number of rounds is bounded. Nothing is drawn.
- **Draw** when a frame is due and something changed: `scene`, diff, damage per output, render. The differ writes only real changes.
- **Plain buffer commits** go to the surface store and damage. The shell is not called, unless it watches that window.
- **Shell first.** Keys, buttons, axis and enter go to the shell before the client. `Handled` means the client does not get them. The engine pairs releases with presses. A press on a part captures the pointer until the last release.
- **Hits** use the last drawn scene, because that is what the user saw. Keyboard focus uses the plan.
- **Drags:** a shell that has the pointer captured gets at most one motion event per frame. While resizing, each window has at most one unanswered configure.
- With nothing animating, the loop sleeps.

### Example: Mod+Enter until the terminal is on screen

1. Key → `shell.event(Key)`. The binding matches: `Handled`, effect `Spawn`.
2. The terminal makes its initial commit → `World` gets the window → `event(WindowOpened)`. The WM applies its rules and puts it in the tree.
3. Settle → `plan`: the new window and its shrunken neighbour get configures, and focus moves.
4. Draw → the look sees a new item without content and reserves its place. The neighbour shows its frozen frame.
5. The terminal commits its first buffer → `event(WindowChanged: has content)`.
6. Draw → the look adds the window node with an opening transition. The engine runs it, and then sleeps.

## Who decides what

- **Focus:** the shell says what should have it. Lock, an exclusive layer surface and a popup grab come first.
- **Resize:** the engine owns configure, ack by the real xdg serial, commit and the frozen frame. The look picks how the gap is shown. Whether tiled neighbours wait for each other is private to the engine, because one settle is one transaction.
- **Layer-shell:** the engine places panels, because the protocol decides it. The shell sees the usable area.
- **Stacking:** the shell picks a band for each node: below panels, between panels and above them, or on top. Cursor and lock are above all, and only the engine draws there.
- **Lock:** the engine does not draw the shell's scene. The shell gets only keys and switches, and the engine accepts a short list of effects. Capture and injected input are refused in one place, whoever asks. The lock is confirmed when every powered output has shown a frame drawn after it.
- **Config reload:** the shell parses. Engine settings go in one effect; WM and look get their own typed settings.
- **Undo:** an ordinary WM event. It must cope with windows that have closed since.
- **Live switch:** the engine keeps a map from host object to `WindowId`. After replay it calls `restore` once, then settles. No events come before that. The shell's snapshot goes to the host after changes, because a killed process cannot be asked.

## Migration

Small PRs on `main`, no long branch. Steps 1 to 4 change no behaviour: every golden frame and IPC test stays identical.

| Step | Work | Done when |
| --- | --- | --- |
| 0 | Land `fix/fullscreen-bar-and-groups`. Record frame time, input latency and idle wakeups. Add the dependency check with an allowlist that may only shrink | baselines in the repo |
| 1 | Move ids, outputs, materials and layer types out of `poise-wm` | render and scene graph import nothing from `poise-wm` |
| 2 | Move overlay and agent drawing out of the reconciler | `reconcile()` has neither |
| 3 | WM produces `Desktop`; the reconciler reads only that | no `WmState` in the look |
| 4 | Split out `poise-look-fx`. Write a Windows 3.1 look as a test fixture | it renders, and its close button works, without edits to WM or scene |
| — | **Stop point.** WM and look are separate. Do v0.7 M3 layouts here | a week of daily use |
| 5 | `World`, and ids from the engine, agreed with the live-switch work | host snapshot round-trips |
| 6 | Move bindings, config, IPC and AI into a concrete `ShellI3` | no `WmState` or `poise_ai` in the backend |
| 7 | Change the loop rules, one PR each | within 10% of the baselines |
| 8 | Extract `trait Shell` | a fixture shell of a few hundred lines runs |

**Stop and keep what we have** if, at step 4, the look still needs a way around `Desktop`, or the 3.1 look needs more than two additions to it.

## Second opinion

A clean-room thread (Gemini Neon) got the problem and not this design. It arrived at the same skeleton: one synchronous loop, `dyn Shell`,
separate WM and look crates, a declarative scene, engine-owned lock, popups and scanout, and a Windows 3.1 look as the test.

| It said | Here |
| --- | --- |
| Device changes, input config, cursor and popup dismissal belong in the contract | taken |
| A minimising window must stay live; a mesh on the window node can do the genie effect | frame callbacks taken; the mesh waits until a look needs it |
| One WM/look vocabulary may become a kitchen sink | it is optional, and openly framed-window shaped |
| Look computes all animation per frame, no transition service | not taken: the engine runs common transitions, and per-frame `scene` is the way out |
| Tiled neighbours flip together, up to 60 ms | left private to the engine; today each window is independent |
| WM computes exclusive zones | not taken: the protocol decides them |

## Review log

1. **Case tracing.** 16 findings. Added spaces, style overrides, capture, socket events, shell-first input. Settle and draw were separated.
2. **Feasibility against Smithay and the code.** 12 findings. Two contracts instead of one, inline events, and rules for lock, ghosts, live switch, drags and commits.
3. **Cost and simplicity.** AI got a home, decoration clicks got a meaning, metrics became data, and the overlay crate, custom loops and most causes were cut. The migration was reordered so that the first half stands alone.
