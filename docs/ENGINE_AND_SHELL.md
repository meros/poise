# Engine and shell: Poise as a stack, i3 as one application of it

Status: accepted by the owner 2026-12-20, steps 0 to 8. Reviewed in six rounds. Progress is in [ROADMAP.md](ROADMAP.md). The Rust below is a sketch that shows who knows what, not a final API.

## Goal

Poise becomes an **engine** for window systems. The i3 window manager with the SwayFX look is one **shell** on top of it.
A Windows 3.1 look on the i3 WM, or a Mac-like WM and look, should need no engine change except new general capabilities.

This is about crates, types and dependency direction inside one binary. Not goals: runtime plugins, a stable ABI, WASM,
a WM in another process, choosing a shell at runtime.

## Words

- **Engine**: what is mechanically true. Clients, buffers, outputs, devices, hit-testing, transitions, rendering, KMS, lock.
- **WM**: what the desktop means. Which windows exist where, how they are grouped, which one should have focus. It computes rectangles but draws nothing.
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
poise-types        ids, output vocabulary, materials, layer-shell types; depends only on poise-math
poise-scene        keyed scene nodes, differ, transitions, damage, hit tags
poise-shell        contract 1: World, Event, Effect, Plan, trait Shell; depends on poise-scene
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

Two rules, checked from `cargo metadata` in `just check` and `nix flake check`, dev-dependencies excepted: nothing above the line depends on anything below it, and WM and look crates never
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
    pub size: SizeRule,         // Exact(size), or ClientChooses { gravity }
    pub output: OutputId,       // for scale and wl_output while the window is not drawn
    pub states: WindowStates,   // tiled edges, fullscreen, maximised, minimised, resizing, activated
    pub decoration: Decoration, // who draws the frame: server or client
    pub live: bool,             // false: takes no input, and the client may be told it is suspended
}
pub enum Focus { Window(WindowId), Shell, None }      // Shell: an overlay has the keys
```

Several windows may be `activated` at once: a Mac-like shell keeps the parent of a dialog active. The keyboard goes to one place.

**World** per window: title, app id, X11 properties, pid, parent, modal, size limits, wished decoration, urgent,
committed geometry size, and whether it has content. Also outputs, input devices, seat state with `locked`, time, frame statistics.

**Events:** window opened (at its initial commit, so title and parent are known), changed, closed (with its last state); a client's
request (move, resize, fullscreen, maximise, minimise, activate, window menu); output and device added, changed, removed; key, pointer, enter,
gesture, switch, timer, frame, locked binding used.

**Effects:** close, spawn, cursor shape, dismiss popups, timer, request a frame, configure the engine (devices, outputs, cursor theme, which bindings work while locked), exit.

**Optional services**, for shells with automation or IPC; a minimal shell never meets them: named sockets, window capture, injected input, watching a
window's content, warping the pointer, the shortcuts inhibitor, frame statistics.

**Scene** nodes are: window, rectangle, outline, text, image, shadow, backdrop (blur, glass), group, clone. Each has a stable key, a parent,
geometry, a band and a hit tag (client content, or an opaque number that the shell decodes). In an overview the look tags windows with a number, so clients get no clicks. Text can be measured outside `scene`, through `World`.

- `Window(id)` draws the whole surface tree. The engine adds subsurfaces, clipping passes and popups. A window may be drawn several times; one node is its anchor, where popups attach. The engine works out output enter and popup limits from where the anchor is going. The scale told to a client is always its output's, so an overview that draws windows small does not make them redraw. Popups are not clipped by the group around their window.
- The engine sends frame callbacks to windows that are drawn, whatever the plan says. A window that shrinks into a dock stays live.
- Layer-shell panels are the engine's nodes. The shell can attach a material to them by namespace.
- Rect, opacity, colour, crossfade and transform (as scale, rotation, offset) can carry a transition: jump, spring, or spring with a start velocity. The engine runs it. A shell that needs another kind of motion, such as scrolling with inertia, requests frames and computes the positions itself.
- A removed node with an exit transition becomes a ghost: it keeps its place, cannot be hit, and is revived if its key returns. It shows the live window while the client has one, and the last frame after that. Ghosts on a removed output are dropped, and what moves to another output because of that jumps.
- **Direct scanout** is the engine's choice. A window qualifies when it covers the output, is opaque, has no scaling, clip, material or opacity below 1, and nothing is drawn above it on that output, a software cursor included. A look helps by drawing nothing else for a fullscreen window.
- Layer materials go straight from the shell's config to the scene, not through the look.
- Materials (blur, shadow, glass) are general engine capabilities with parameters. The look chooses them.

## Contract 2: WM and look

```rust
pub struct Desktop { pub spaces: Vec<Space>, pub items: Vec<Item>, pub focus: Focus }        // items bottom to top
pub struct Space { pub id: SpaceId, pub output: OutputId, pub clip: Rect, pub view: View }
pub struct View { pub offset: Point, pub scale: f32, pub opacity: f32, pub motion: Motion }
pub enum Motion { Follow, Settle, SettleFast, Jump }    // held by a finger, finds its place, the same after a resize key, no motion. The look picks the curve

pub enum Item { Window(Placement), Group(Group) }
pub struct Placement {
    pub window: WindowId, pub space: Option<SpaceId>, pub outer: Rect, pub content: Rect,    // no space: scratchpad
    pub shown: Shown,                       // Normal, Minimised, Hidden
    pub view: Option<View>,                 // an overview moves single windows with this
    pub motion: Motion,                     // how a change of `outer` should feel
    pub plan: WindowPlan, pub frame: Frame,
}
pub enum ItemKey { Window(WindowId), Group(GroupId) }
pub struct Group {
    pub id: GroupId, pub space: Option<SpaceId>, pub outer: Rect, pub body: Rect,
    pub frame: Frame, pub kind: GroupKind, pub slots: Vec<Slot>,
}
pub enum GroupKind { Tabs, Stack }
pub struct Slot { pub item: ItemKey, pub rect: Rect, pub label: String, pub active: bool, pub focused: bool, pub urgent: bool, pub style: StyleOverrides }
pub struct Frame { pub kind: FrameKind, pub label: String, pub parts: PartSet /* of Part */, pub style: StyleOverrides }
pub enum FrameKind { Normal, Dialog, Maximised, Fullscreen, Bare }

/// What layout must know about a look. Plain data, made by the look for each output.
pub struct LookMetrics { pub frames: Map<FrameKind, Insets>, pub groups: Map<GroupKind, GroupInsets>,   // GroupInsets: insets plus an amount per slot
    pub minimised: Size, pub min_content: Size }

/// What a decoration means. The look draws it, the WM acts on it.
pub struct Hit { pub item: ItemKey, pub part: Part, pub pointer: PartPointer }   // press, drag, release, double click; button; modifiers; drawn rect
pub enum Part { Title, Menu, Close, Minimise, Maximise, Edge(EdgeOrCorner), Slot(ItemKey), Icon }
```

- WM: `desktop(&World, metrics per output, style overrides per window) -> &Desktop` and `event(...)`, which also takes a `Hit`.
- Look: `metrics(&Output) -> LookMetrics`, `scene(&World, &Desktop, out)`, and hover and press on its parts, which may request a frame.
- The shell derives the engine's `Plan` from `Desktop` in one function.
- `content` is computed once, from `outer`, the metrics, the client's size and pixel rounding. Plan, look and Sway IPC all read it.
- `items` holds every open window, hidden ones too, because `Plan` needs them all.
- `Desktop` is state only, never "what just happened". The look compares it with what it drew last, so several changes between two frames lose nothing.
- `Frame.parts` is what the WM supports for this item, so a look draws no dead minimise button on i3.
- `StyleOverrides` holds what rules, users and the shell set for one item: border width, hidden edges, blur, shadow, accent, halo, badge, raise. Layout and look read the same value; a look may clamp or ignore it.
- The look shows an item as active from `plan.states.activated`, not from `focus`: opening a menu must not grey the title.
- A menu from a title bar is a shell overlay. The look supplies its style.
- An overview is the shell changing `view` on placements before the look runs. Only the look draws windows.
- The shell turns things like agent status into `StyleOverrides`. Neither WM nor look knows the word "agent".

## The loop

- **Inline events.** A protocol handler applies its change to `World` and calls `shell.event` right there. `World` and shell are separate fields, so the borrow is legal. Effects are queued.
- **Settle**: run effects, take `plan`, send focus and configures. It happens before each key or button, after each socket message, and at the end of a dispatch, but never inside a Smithay focus callback. The number of rounds is bounded. Nothing is drawn.
- **Draw.** The shell requests a frame when its desktop or look state changed; only that leads to a `scene` call. Buffers, transitions and the cursor redraw without it. An IPC query or plain pointer motion draws nothing. Then: diff, damage per output, render. The differ writes only real changes.
- **Buffer commits** that change nothing in `World` go to the surface store and damage. The shell is called when size, limits or title change, or when it watches that window.
- **Shell first.** Keys, buttons, axis and enter go to the shell before the client. `Handled` means the client does not get them. The engine pairs releases with presses. One exception: while a popup has a grab, a button press belongs to the popup first, and one outside dismisses it and goes no further. Bindings still work, as in Sway, and a focus change dismisses the popup. A press on a part captures the pointer until the last release.
- **Hits** use the last drawn scene, because that is what the user saw. Keyboard focus uses the plan.
- **Drags:** a shell that has the pointer captured gets at most one motion event per frame. While resizing, each window has at most one unanswered configure, and windows do not wait for each other.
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
- **Resize:** the engine owns configure, ack by the real xdg serial, commit and the frozen frame. The look picks how the gap is shown. For a single layout change the engine may later let neighbours wait for each other for a short, bounded time. The contract does not change, because one settle holds the whole change.
- **Layer-shell:** the engine places panels, because the protocol decides it. The shell sees the usable area.
- **Stacking:** layer-shell has four layers (background, bottom, top, overlay). The shell picks for each node which of them it is directly above. Windows are above bottom; fullscreen is above top and still under overlay. Cursor and lock are above everything, and only the engine draws there.
- **Lock:** the engine does not draw the shell's scene. Keys go to the lock surface and never to the shell. The shell has told the engine in advance which bindings work while locked, such as volume; the engine matches them and sends only "binding 12 was used". Lid switches still arrive. While locked the engine accepts only timers, output power, and a spawn caused by a locked binding. On unlock it always calls `scene` once. Capture and injected input are refused in one place, whoever asks. The lock is confirmed when every powered output has shown a frame drawn after it.
- **Config reload:** the shell parses. Engine settings go in one effect; WM and look get their own typed settings.
- **Undo:** an ordinary WM event. It must cope with windows that have closed since.
- **Live switch:** the engine keeps a map from host object to `WindowId`. After replay it calls `restore` once, then settles. No events come before that. If the host says the session is locked, the engine starts locked, before anything is drawn. The shell's snapshot goes to the host after changes, because a killed process cannot be asked.

## Known gaps, added when a shell needs them

Mesh on a window node and a target from the dock (genie), dialogs that move with their parent, app icons and nearest-neighbour fonts, global menu address, panels that slide with a full-screen space.
Each adds to a contract and reshapes nothing.

## Migration

Small PRs on `main`, no long branch. Steps 1 to 4 change no behaviour: every golden frame and IPC test stays identical.

| Step | Work | Done when |
| --- | --- | --- |
| 0 | Record frame time, input latency and idle wakeups. Add the dependency check; its allowlist starts with today's violations | baselines in the repo |
| 1 | Create `poise-types` (list below). `poise-wm` re-exports it, so nothing else has to change at once | non-test code in `poise-render`, and in `graph`, `surface`, `damage` and `overlay` of `poise-scene`, does not import `poise-wm` |
| 2 | Move `reconciler.rs` unchanged into `poise-look-fx`. Allowlist three new edges: look-fx to `poise-wm`, and `poise-input` and `poise-backend` to look-fx. The data types in `overlay.rs` stay in `poise-scene`; the code that draws spotlight, callouts and walkthrough becomes its own module in look-fx | `poise-scene` does not depend on `poise-wm` |
| 3 | Create `poise-desktop`, and `poise-shell` with the `Plan` types only. The WM produces `Desktop`; the look reads that and the surface store. Agent borders, halos, badges and the spotlight raise go through `StyleOverrides`: until step 6 the backend turns annotations into a map per window and passes it to `desktop()`, before `content` is computed, and refreshes it each frame while one is animated | `poise-look-fx` does not depend on `poise-wm` |
| 4 | Write a Windows 3.1 look as a test fixture: system menu, minimised icons (with a small test WM), maximised window | it works without edits to the i3 WM or the scene |
| — | **Checkpoint.** WM and look are separate. v0.7 M3 layouts start here, beside step 5 | a week of daily use |
| 5 | `World`, and ids from the engine, agreed with the live-switch work | host snapshot round-trips |
| 6 | Move bindings, config, IPC, AI, and the modes and keymap actions of `poise-input` into a concrete `ShellI3` | nothing above the line depends on a crate below it; the allowlist is empty |
| 7 | Change the loop rules, one PR each | within 10% of the baselines |
| 8 | Extract `trait Shell` | a fixture shell of a few hundred lines runs |

**Step 1 in detail.** To `poise-types`: `WindowId`, `OutputId`; `LayerEffects`, `GlassSurfaceKind`, `FillKey`, `parse_hex_rgb`, `WindowBlur`,
`WindowShadow`, `MAX_BLUR_PASSES`, `Wallpaper`; `OutputTransform`, `OutputModeInfo`, `OutputDirective`, `DisabledOutput` and their parsers; all of `layer.rs`;
and the `define_id!` macro, with which `poise-wm` declares the two ids it keeps.
Staying in `poise-wm`: `Output` (it holds a `WorkspaceId`), `WorkspaceId`, `NodeId`, `WindowShell`, `ConfigureTracker`.
`SceneNodeKind::TabSlot` carries `NodeId` today; it becomes an opaque number that `poise-input` converts back.

**Stop and keep what we have** if, at step 4, the look still needs a way around `Desktop`, or the 3.1 look needs more than two additions to what step 3 landed.

## Second opinion

A clean-room thread (Gemini Neon) got the problem and not this design. It arrived at the same skeleton: one synchronous loop, `dyn Shell`,
separate WM and look crates, a declarative scene, engine-owned lock, popups and scanout, and a Windows 3.1 look as the test.

| It said | Here |
| --- | --- |
| Device changes, input config, cursor and popup dismissal belong in the contract | taken |
| A minimising window must stay live; a mesh on the window node can do the genie effect | frame callbacks taken; the mesh waits until a look needs it |
| One WM/look vocabulary may become a kitchen sink | it is optional, and openly framed-window shaped |
| Look computes all animation per frame, no transition service | not taken; it conceded this after reading the draft |
| Tiled neighbours flip together, up to 60 ms | possible later for single changes, never for drags; it agrees |
| WM computes exclusive zones | not taken: the protocol decides them; it conceded |
| One scene per output, so a 60 Hz screen is not rebuilt for a 144 Hz one | **open**: windows and motion cross outputs, so this keeps one scene. Measure at step 4 |
| Queue events during dispatch and deliver them after | not taken: `World` would be ahead of the event. Inline delivery is safe because the shell cannot call back |

## Review log

1. **Case tracing.** 16 findings. Added spaces, style overrides, capture, socket events, shell-first input. Settle and draw were separated.
2. **Feasibility against Smithay and the code.** 12 findings. Two contracts instead of one, inline events, and rules for lock, ghosts, live switch, drags and commits.
3. **Cost and simplicity.** AI got a home, decoration clicks got a meaning, metrics became data, and the overlay crate, custom loops and most causes were cut. The migration was reordered so that the first half stands alone.
4. **Four other shells on paper:** Windows 3.1, Mac-like, scrolling, kiosk. 13 shape errors, so "i3 is only one application" was not yet true.
   Hits now name their item, minimised is a state, metrics are per output, client requests and decoration have a path, the WM says
   why something moves and the look how, causes are gone, and automation is optional.
5. **Hostile review by Gemini Neon** of draft 5. Password keys no longer reach the shell, popup grabs, stacking and scanout got exact rules,
   ghosts stay live, an overview does not rescale clients, and fields that only a Mac-like shell needs were removed.
6. **Cold read against the code.** 14 findings. Two dependency cycles removed (`poise-types`, and the reconciler moves before it changes),
   step 1 got an exact list, and what triggers a draw and what is allowed while locked were pinned down.
