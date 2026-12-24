# Engine and shell: Poise as a stack, i3 as one application of it

Status: accepted by the owner 2026-12-20, steps 0 to 8. Reviewed in six rounds. Progress is in [ROADMAP.md](milestones.md). The Rust below is a sketch that shows who knows what, not a final API.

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
poise-look-win31   a Windows 3.1 look, the second look on contract 2 (step 4)
poise-ai           control plane; uses contract 1 and wm-i3
poise-presence     agents on windows (status, pulses, spotlight raise) as StyleOverrides; the shell's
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

The engine allocates `WindowId` and `OutputId` (since step 5).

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
    pub shown: Shown,                       // Normal, Minimised, Hidden, Covered (only by something fullscreen)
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
- `Desktop.items` is the one stacking order; the order of `Desktop.spaces` carries none. A space drawn as a group of its own (moved, scaled, faded, or clipped to part of the desktop) is stacked by the first of its items, so no WM may rely on the spaces list for stacking.
- `Desktop` is state only, never "what just happened". The look compares it with what it drew last, so several changes between two frames lose nothing.
- `Frame.parts` is what the WM supports for this item, so a look draws no dead minimise button on i3.
- `StyleOverrides` holds what rules, users and the shell set for one item: border width, hidden edges, blur, shadow, accent, halo, badge, raise. Layout and look read the same value; a look may clamp or ignore it.
- The look shows an item as active from `plan.states.activated`, not from `focus`: opening a menu must not grey the title.
- A menu from a title bar is a shell overlay. The look supplies its style.
- An overview is the shell changing `view` on placements before the look runs. Only the look draws windows.
- The shell turns things like agent status into `StyleOverrides`. Neither WM nor look knows the word "agent".

### Motion and velocity

- `Motion` says why something moved; the look turns it into a transition: `Follow` into one that jumps and is measured, `Settle` and `SettleFast` into springs, `Jump` into none.
- While something moves with `Follow`, the scene records where it is and when. A spring that comes next on the same node starts with the velocity of the last 100 ms, so a flick keeps its speed. Held still for 50 ms before release, it starts with none.
- A spring that is given a new target keeps the velocity it has; `Jump` drops it.
- WM and look never handle a velocity. `poise-scene` has this as `Transition` with `SceneGraph::move_rect` for rects and `SceneGraph::move_view` for offset, scale and opacity around a point.
- `Motion` belongs to the last change of a place and stays until the place changes again. Released from a drag where it was held, a floating window gets `Jump`: it has nowhere to settle to.

**Never stretch (a look rule, the owner's).** A client buffer is only ever drawn at the size it was drawn for. This holds for every size change: a tiling move or swap, the reflow when a window opens or closes, a split change, a key resize, a floating resize, fullscreen and maximise, and output scale changes.
- The clip rect animates from the old rect to the new one. The border, the focus ring and the shadow follow the clip.
- The content cross-fades from a snapshot of the old buffer to the new buffer. Each is drawn 1:1 at its own size from the clip's top-left corner, and neither is ever drawn at an intermediate size. The old content's edge colour fills what neither covers, and fades into whichever one does. The edge colour has the alpha of the old content, and goes through the same conversion as the frames: a see-through window whose colour does not change looks the same in every pixel of every frame, as if drawn alone (`poise-render/tests/crossfade_alpha.rs`).
- A see-through tile shows the blurred desktop behind it (x-ray, cached) while no other window's content lies under it, and the blurred windows themselves while tiles move across each other. The scene decides it on every frame from the drawn rects and the paint order (`ResolvedNode::content_below`), and goes from one to the other over the first 48 px of overlap, without a jump (`poise-render/tests/tile_backdrop.rs`).
- Until the client has committed at its new size, the old snapshot shows unfaded and clipped. The fade starts when the new buffer arrives, or when the settle timeout (200 ms) passes for a client that is slow to draw. The cross-fade ends once the fade is done and the clip has arrived. While it waits for a buffer it counts as settling (`SceneReconciler::is_settling`), and while it runs it counts as moving.
- A frame is held together with how it was committed: its viewport, its buffer scale and its window geometry (`SurfaceSource::shown`). A client at 1.5 that has answered a layout change others still owe has a new viewport already, and its held old frame drawn with that one was squeezed into the new size until the last window answered. `never_stretch` checks every frame of opens, closes, moves and layout changes in both looks, with clients that answer as real ones do.
- A crop of a buffer is snapped with its quad: the renderer keeps the texels-per-pixel exact after snapping the quad to whole pixels (`poise_render::graph::snapped_src`). Without that, a clip that moves would stretch the content by a fraction of a pixel.
- Where: the look's `ResizeCrossfadeAnim` and `SceneNodeKind::CrossfadeSurface` in `poise-look-fx`, and the crossfade shaders in `poise-render`. The engine's only part is to keep the old buffer alive until the cross-fade ends (`SceneReconciler::retained_buffer_ids`).
- Deliberate exceptions, where scaling the whole window is the point: M3a's `poise_window_scale`, the overview, the open and close transitions, and swaypplet's `workspace_transform`. The Windows 3.1 look jumps instead of animating, so the rule never comes up there.

## The loop

- **Inline events.** A protocol handler applies its change to `World` and calls `shell.event` right there. `World` and shell are separate fields, so the borrow is legal. Effects are queued.
- **Settle**: run effects, take `plan`, send focus and configures. It happens before each key or button, after each socket message, and at the end of a dispatch, but never inside a Smithay focus callback. The number of rounds is bounded. Nothing is drawn.
- **Draw.** The shell requests a frame when its desktop or look state changed; only that leads to a `scene` call. Buffers, transitions and the cursor redraw without it. An IPC query or plain pointer motion draws nothing. Then: diff, damage per output, render. The differ writes only real changes.
- **Buffer commits** that change nothing in `World` go to the surface store and damage. The shell is called when size, limits or title change, or when it watches that window.
- **Shell first.** Keys, buttons, axis and enter go to the shell before the client. `Handled` means the client does not get them. The engine pairs releases with presses. One exception: while a popup has a grab, a button press belongs to the popup first, and one outside dismisses it and goes no further. Bindings still work, as in Sway, and a focus change dismisses the popup. A press on a part captures the pointer until the last release.
- **Hits** use the last drawn scene, because that is what the user saw. Keyboard focus uses the plan.
- **Drags:** a shell that has the pointer captured gets at most one motion event per frame. A drag's configures go through the transactions like any layout change (step 7c), but as a continuous change: each step applies with the next frame, so a drag never waits for a client and adds no latency.
  - *One place for cursor and window.* While the shell holds the pointer, motion only marks that it moved (`PoiseState::held_motion`). `sync_scene` tells the shell the newest place right before it draws, so the cursor and what it holds come from one reading and go out in one commit. Any other event for the shell is preceded by the motion before it.
  - *Late.* On DRM the frame after a refresh waits as long as the frames before it allow (`drm/late_draw.rs`): their CPU time, and a margin that shrinks while refreshes are met and doubles when one is missed. Not with variable refresh.
  - *A step writes one window.* `DesktopCache` moves the placement in the kept desktop (`DesktopCache::moved`), the plan gets the one new frame (`Plan::differs_in_frames_only`: no client is told anything), and the look writes that window's nodes (`Look::move_held_window`). A new size, a snap preview, another output, a tabbed or stacked group, or overlays take the full pass. A debug build compares the moved desktop with a full build at each step.
- With nothing animating, the loop sleeps.

**Settle, first cut (dogfood #2, `poise-look-fx/src/settle.rs`).** A window that opens is not drawn (content, border, focus ring, shadow and blur together) until its client has committed a first buffer, or until 200 ms have passed (sway's transaction timeout) for a client that never commits. Until then the tiled windows of its space keep the rect they last had, so the old layout stays on screen whole. When the new window commits or the timeout passes, the held windows take their new rects. The new window starts its open transition in the first frame that has its buffer. While a shown tiled window of its space that is held or moving covers its rect, it is drawn below all of them, so its ring is never over a window that has not moved yet; then it takes its normal height (springs settle, so that is bounded). A held window that commits during the hold leaves it, because its content then has its new size. The look reports `is_settling` while a window waits, and the loop wakes each frame for it even when nothing moves: it counts as moving for `reconcile_if_changed`. Step 7c replaced this cut with the full rule (see "Step 7c" below): the engine waits for **every** affected client to ack and commit, up to the 50 ms hold, and applies the whole layout change at once.

### Example: Mod+Enter until the terminal is on screen

1. Key → `shell.event(Key)`. The binding matches: `Handled`, effect `Spawn`.
2. The terminal makes its initial commit → `World` gets the window → `event(WindowOpened)`. The WM applies its rules and puts it in the tree.
3. The engine sends the unmapped toplevel its initial configure, with the rect a preview of the WM gives it. Nothing else moves.
4. The terminal commits its first buffer: it maps → `event(WindowOpened)`. The WM applies its rules and puts it in the tree. Settle → `plan`: the shrunken neighbour gets a configure, and focus moves. That configure and the new window form one transaction (step 7c).
5. Draw → the look holds the neighbour at its old rect and frozen frame, and draws the new window below it, in the first frame of its opening transition.
6. The neighbour acks and commits its new size (or the 50 ms hold passes) → the transaction applies. Draw → the neighbour moves to its new rect; it uncovers the new window, which fades and zooms in meanwhile, frame and ring with its content. Once nothing covers the new rect, the window takes its normal height. The engine runs both, and then sleeps.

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


## Step 3a: what landed, and what 3b must know

3a added `poise-shell` (the `Plan` types), `poise-desktop`, `poise_wm::desktop::DesktopCache` and the motion of `poise-scene`. Nothing uses them yet. The property test `crates/poise-look-fx/tests/desktop.rs` runs random command sequences, draws them with the reconciler and compares: outer and content rects, border widths, title slots, visibility, drawing order of windows and slots, focus, the configure size and states, and the cached against a fresh desktop.

**Caching.** `layout_rev` stands still when focus moves between tiles, a title changes or a floating window is dragged, and the fields of `WmState` are public. `DesktopCache` therefore keeps a copy of what the desktop is made from and compares it. While idle that allocates nothing; a change clones only the parts that changed.

**Shapes that differ from the sketch above.** `Space` has `pivot` (what `view.scale` scales around) and `enter_from` (where a workspace that was out of sight comes in from, for a stage and an entry between two frames). `Space.output` and `WindowPlan.output` are `Option`: agent workspaces and a desktop without outputs have none. `Placement` has `group` and `in_focus`, `Group` has `shown` and `motion`, `Slot` has `window`. `LookMetrics.frames` holds `FrameMetrics { border, inner }`, so that `StyleOverrides::border_width` knows what to replace. `StyleOverrides` has `min_border` and `pulse`. `FrameKind::Bare` is `border none`. `content` is `LookMetrics::content_rect`, the only place that computes it.

**Inputs of the reconciler that `Desktop` does not carry, with a proposal each:**

| Input | Proposal for 3b |
| --- | --- |
| `configures.should_hold_snapshot` (frozen frame while a resize is unanswered) | Engine state, not WM state. The backend passes the set of frozen windows to the look next to `Desktop` until step 7 moves configures into the engine. |
| `resize_command_seq`, `last_resized_windows` | Done: `Motion::SettleFast`. |
| `interactive_resize_window` | `Motion::Follow` for any floating drag, move or resize. The FX look places what is held 1:1, without a spring. `WindowStates::resizing` stays `false` until `begin_floating_drag` is told move or resize. |
| `layer_effects` (`scene.set_layer_effects`, and `tab-strip` glass for the titles) | Layer materials go from the shell's config straight to the scene, as the contract says. `tab-strip` is a setting of the look. Until step 6 the backend hands both over from `wm.layer_effects`. |
| `focused_output` and output rects (background, root rect) | The look needs the outputs. Until `World` (step 5) the backend passes output rects with the metrics. |
| Agent status, badge, provenance pulse, spotlight | The backend turns them into `StyleOverrides` each frame while one is animated: `min_border: 3`, `accent`, `halo` (with `rim`), `badge`, `pulse`, `raise`. `AgentStatus` and its colours move to the backend side. |
| `meta.blur`, `meta.shadows`, shadows only with gaps | Done: in `Frame.style`; tiles without gaps get `shadow: Some(false)`. |
| `is_floating` (x-ray blur, open by scaling) | `plan.states.tiled` and `FrameKind`. |
| in a tabbed or stacked container (fade only, one shadow for tabs and window) | `Placement.group` and that group's `outer`. |
| Border colour of windows inside a focused container | `Placement.in_focus`; `plan.states.activated` is only the focused window, as clients are told today. |
| Heights (`container_z`, tab bars +4/+8, spotlight +260) | The order of `items`. Every window is directly above the `bottom` layer, as today: fullscreen is at 500, below `top` at 600, and the backend hides `bottom` and `top` on covered outputs. |
| Workspace transform springs, `active_window_transform` for subsurfaces and popups | `Space.view`, `pivot`, `clip`, `enter_from`; the springs become `SceneGraph::move_view` on a group node per space. |
| Hovered tab and `TabSlot { container, child }` | `(GroupId, ItemKey)`. `poise-input` turns `ItemKey::Window` back into a node through the WM until step 6. |
| Tab bar height from the look | Layout still uses `wm.tab_bar_height`, one number. `LookMetrics.groups` is not read yet; the backend sets `tab_bar_height` from the look's metrics, the same for all outputs. `min_content` and `minimised` are not read yet. |
| Urgency | Poise keeps none; `Slot.urgent` is always `false`. |

**Where today's code disagrees with itself.** `Desktop` keeps what is drawn:

1. IPC `current_border_width` and `border` come from `effective_border_width`, which knows neither the reconciler's border setting nor the agent minimum of 3 px: an agent window with `border none` reports `none` and draws 3 px.
2. IPC `window_rect` is the whole container, not the content inside the border.
3. IPC `name` uses `title_format` even when it is blank; titles in slots skip a blank one. `title_format` is shown verbatim, without `%title`, in both.
4. `border pixel N` ignores `N`; `hide_edge_borders vertical|horizontal|both` is parsed and not drawn.
5. With more than 27 floating containers on a workspace, the title slots of one are drawn above the next container, and with more than 35 its title strip too, because heights in the floating band step by 5 or less (see 13).
6. In `MasterStack`, tabbed and stacked branches have no titles, but their windows still open by fading and cast the shadow of the branch's old rect. `Placement.group` and the group's stale `outer` keep that.
7. A hidden workspace whose transform goes back to the identity grows to full size behind the active one and vanishes when it gets there. `Desktop` says hidden at once; the look may fade it out. Only visible on an empty part of the active workspace.
8. The reconciler treats a transform within 0.5 px of the identity as none; the WM's test is 0.001 px. `Desktop` follows the WM.
9. While a workspace transform settles back to the identity, a fullscreen window is drawn among the tiles (height 10) and the space is clipped to its output; `Desktop` already says fullscreen and all outputs. The look keeps the old layer and clip until its view has settled.
10. `shadows enable` on a tile without gaps still draws no shadow.
11. A container fullscreen on all outputs is drawn at rest, but the titles of groups in it follow its workspace's transform: scaled and moved away from their windows, and not drawn at all while the transform fades out the workspace and it is the shown one of its output. Once that workspace is no longer shown, the look drops the settled transform and draws the titles again. `Desktop` keeps the space at rest and says such a group is hidden in exactly that case; otherwise it keeps the titles where their windows are.
12. A dialog of a container fullscreen on all outputs is drawn above it even when the dialog is on a workspace that is not shown, though that workspace is hidden. A transform of the dialog's own workspace still moves and fades it. `Desktop` puts such a dialog in the space of the fullscreen container while its own workspace is neither shown nor transformed.
13. Title slots are drawn one above their strip. Where floating containers of a peeking workspace are 5 apart, the strip lies below the next container and its slots above it. The order of `items` follows the slots.
14. Where title slots and a window are at the same height (see 13), the scene draws them in the order their nodes were made: titles are made anew when they change, windows when they open. So a window that opens or moves in while the titles stay the same is drawn above them, and the same desktop can be drawn either way. `Desktop` puts the titles above, as a fresh scene draws them, and the property test accepts either order only at such a tie. 3b should give titles their own heights so that the order is the same every time.

## Step 3b: what landed, and what comes next must know

`poise-look-fx` draws from `&Desktop` and no longer depends on `poise-wm`; the allowlist lost that edge. Beside the desktop it takes `Surroundings { outputs, focused_output, frozen, layer_effects }` until `World` (step 5). Golden frames, IPC tests and idle churn are unchanged.

- **API of the look.** `SceneReconciler::reconcile(&Desktop, &Surroundings, scene, now)`. `output_metrics(outputs)` gives the `LookMetrics` of each output (cached, no allocation while idle) and `metrics_of(output)` one of them. The tab bar height is `ReconcilerConfig::tab_bar_height` (26). The WM takes it through `WmState::take_look_metrics`, so layout gets the same number as before. `set_hovered_tab(Option<(GroupId, ItemKey)>)`, and `SceneReconciler::slot_of(container, child, is_leaf)` turns a `TabSlot` back into that key. In a `TabSlot`, `container` is the group, and `child` is the window when `is_leaf`, else the inner group.
- **Styles.** `poise_ai::presence::Presence` turns annotations, provenance pulses and the spotlight into `StyleOverrides`. It holds the pulses that the look held before. The backend builds the map each time it draws and passes it to `desktop()`. `AgentStatus` and its colours live in `poise-wm` (`tree.rs`) until step 6, because `poise-input`'s walkthrough HUD needs them and must not depend on `poise-ai`. The look never sees the word agent. The spotlight raises only windows of a shown workspace that are not inside something fullscreen, as before.
- **Configures.** `send_toplevel_configure` and the other configures take the size from `metrics_of(plan.output).content_rect(frame)`, rounded: the one content computation.
- **Spaces.** A space that shows moved, scaled or faded, or whose clip is narrower than all outputs (a strip whose viewport is at its start), gets a group node keyed by its `SpaceId` (z -80 to -11, above `bottom`, ordered by the first of its items). `move_view` moves it, and `only_output` clips it to `Space.clip`. When it is back at rest and settled, the group gives its windows back to the root. `space_group(id)` and `space_at_rest(id, scene)` (no view, or settled back; only clipped counts as at rest) let the backend ask, for example to hide layers under a fullscreen window.
- **Heights.** Items sit in three bands at the root: tiles 10 to 249, raised 270 to 389 (between the veil at 250 and the callouts at 390), and fullscreen and above 500 to 599, 4 apart. No item takes a lower band than one before it in `items`, so the drawing order is the order of `items`, as it was. Tiles next to each other share one height (10, as before, so a hidden tab's ghost at 8 stays under them), and what is not drawn takes no rank.
- **Motion.** `Follow` follows 1:1, a move as well as a pointer resize, without a crossfade (until 2026-12-23 a move sprang; the owner turned that down). The drag takes the place from the pointer, not from how far it went, and keeps the same number of output pixels between the window and the drawn cursor (`WmState::grab`, `held_at`; `CursorDescriptor::plane_position` rounds the same way). A window grabbed while it still moves is held where it is drawn. `SettleFast` uses the snappy spring and short crossfade of resize keys, and `Jump` places at once. `set_interactive_resize` is gone.
- **Tests.** The new crate `poise-testkit` (dev-dependencies only) holds `Fx`: a look plus `DesktopCache` plus `Presence`, wired as the backend wires them. `crates/poise-look-fx/tests/desktop.rs` compares the desktop with what the look drew before 3b (borders and content, worked out from the WM in the test) and with the scene (visibility, and drawing order with moved spaces first).

**3a case 14 is fixed.** Titles take a rank of their own (z to z+3) and the next item starts 4 above, so a title never shares a height with a window, and the order comes only from `Desktop.items`: a fresh scene and a long-lived one draw the same. The property test checks that exactly. This changes a drawn order in a rare case: a floating window moved onto a peeking workspace, over a floating tabbed group whose titles did not change, used to be drawn above those titles and is now below them, as `items` says. Only a band that overflows (more than 60 drawn floats and title bars, 30 raised, or 25 fullscreen items) still ties.

**IPC stays at today's values, on purpose.** These three cases differ between IPC and what is drawn. 3b keeps the IPC side as it is. Step 6's IPC branch makes IPC report what is drawn, as sway does, with tests against `swayipc-types` and sway's documented values:

- (a) An agent window with `border none` reports `border: none`, `current_border_width: 0` and draws a 3 px border.
- (b) An agent window with a 2 px border reports 2 and draws 3 (`min_border`).
- (c) `window_rect` is the whole container, not the content rect inside the border.

**Differences from before 3b that we accept.** All are small and need unusual states to see:

1. Heights are ranks within a band, not the old numbers. The order is the same. Opening or closing a visible float or title bar renumbers those above it.
2. Windows inside a fullscreen split container are not `FrameKind::Fullscreen` in `Desktop` (their own border stays). They are drawn in the right order, but in the tiles band, so a spotlight's veil and callouts are above them, where before they were below.
3. In a space that shows moved (a workspace switcher), the veil is at the root and above the space group. A raised window of that space is therefore dimmed too.
4. Titles in a scaled space are scaled by the group's matrix. Their text is laid out at full size and clamped, not laid out again at the smaller size.
5. Overlays (callout anchors) use the outer rect of each visible window without its space's view, also for a peeking space.
6. A hidden space that goes back to the identity fades out as it grows (case 7 of 3a), instead of vanishing at the end.
7. A space group starts its spring one frame after it is made: the scene steps it from the next tick, where the old look stepped in the same frame.
8. A space that was out of sight and is shown with a transform (a switch to a workspace that is still transformed) fades in at its place, where before it grew from the identity. A space new to the desktop takes its view at once (`Motion::Jump`).
9. `Motion::Follow` covers every window of a dragged floating container, not only the grabbed one.
10. When the last window of a moved space closes, its close animation goes back to the root and jumps by the space's view.

**What step 4 (the Windows 3.1 look) must know.** A look implements the same input: `&Desktop`, `&Surroundings` and the scene. Use `poise_testkit::Fx` as the model for the glue. A second look needs its own `LookMetrics` (frames, title height per group kind). Layout reads only `groups[Tabs].per_slot` today, through `take_look_metrics`. `Desktop` has no fullscreen signal for windows inside a fullscreen split, and no group item for split containers. Window 3.1 minimised icons need `Shown::Minimised`, which the i3 WM never sets.

**What step 7a (no rebuild for commits and pointer motion that change nothing) must know.** `sync_scene` calls `draw_desktop`. That calls `Presence::styles` (a `BTreeMap` per call, which allocates only when a window has a style), builds the frozen set (allocates only when a window is frozen), reads `output_metrics` (cached), then `desktop()` (a cache hit while idle), then `reconcile`. `reconcile` walks every item but touches no node while idle: zero damage and no new nodes, which the idle tests check. The configure path calls `desktop()` too, and that is a cache hit. To skip the walk, gate `draw_desktop` on the desktop cache's build count, the styles and the frozen set, not on WM events.

**What M3a must know.** `Placement.view` is only read for visibility. Its offset and scale are not applied inside the space yet: compose them with the open animation's transform of the window group when an overview needs them (done since; see M3b). Off-screen strip columns stay live scene nodes, clipped by the group's `only_output`.

**What step 5 (`World`) must know.** `Surroundings` is the stand-in: output rects, the focused output, the frozen set (`configures.should_hold_snapshot`) and layer materials (`wm.layer_effects`) belong in `World`. `output_metrics` is keyed by `OutputId`, and `SpaceId` is the workspace id until engine ids exist.

## Step 4: the Windows 3.1 look

`crates/poise-look-win31` depends on `poise-desktop`, `poise-scene`, `poise-types` and `poise-math`, and on no WM or other look. It makes `LookMetrics` for each scale (4 px resize border, 18 px title bar and a line, 19 px slots, a 72×52 minimised size, all rounded to whole physical pixels) and turns a `&Desktop` into keyed scene nodes: grey frames with resize borders and corner notches, a blue title bar from `plan.states.activated`, a system-menu box, minimise and maximise only when `Frame.parts` has them, a maximised window without side borders, minimised windows as labelled icons where the WM put them, tabs and stacks as rows of buttons, a plain desktop colour. `Motion` is ignored. An unchanged desktop writes no node. Every piece carries a tag, and `Win31Look::hit_at` turns a position on the last drawn scene into `Target::Part { item, part, rect }`, from which `Target::hit` makes the `Hit`.

The tests in `crates/poise-look-win31/tests/win31.rs` draw the i3 WM's `Desktop` (tiles, a tabbed group, a floating window) and that of a small test WM with minimise, restore, maximise, close and a system menu. They compare golden frames from the offscreen renderer and map a pixel in every part back to its `Hit`, and drive the test WM through those hits: menu, minimise, restore from the icon, maximise, restore, close.

**Additions to `poise-desktop`, `poise-scene` and `poise-render`: none.** No edit to the i3 WM either. Decisions the look made inside the contract:

- The system-menu box is `Part::Menu` when the WM has `Menu`, and `Part::Close` when it has only `Close`, as i3 does: a double click there closes in 3.1.
- Windows inside a tabbed group keep their own title bar below the row of slots, because `content` comes from the frame's metrics and the WM picks the frame kind. A look that wants another frame for grouped windows needs the WM to pick another `FrameKind`.
- The test WM places icons with `LookMetrics.minimised`. The i3 WM still takes the slot height from `tab_bar_height`; the test sets it from `LookMetrics.groups`, as 3b proposes for the backend.

**Findings: what the 3.1 look could not get, and what it would take.** None of these stopped it. The first three are done since.

| Wanted | Today | Would need |
| --- | --- | --- |
| Crisp one-pixel lines | Done (render capabilities, part 1): axis-aligned rects get exact coverage. The notch is 0 and the face 192; the goldens were re-recorded and the notch check asks for black | — |
| A bitmap system font, bold titles | Done (part 3): `TextLabel.font` with `TextRender::Pixel`. Titles, icon labels and menus use the sans-serif at weight 700 on whole pixels with hard edges (`Theme.font`), measured in the same font (`measure_text_width_in`). The weight works where a bold face exists: with the system fonts the compositor configures, a title measures 131.1 px at 400 and 136.2 px at 700. Tests and goldens use the embedded Inter Regular only (`FontSource::Embedded`, for determinism), which has no bold face, so the goldens show regular strokes | Bold in the goldens: an embedded bold face (Inter Bold, same licence) in `poise-render`. A real bitmap face would need a font file with a licence the repo can ship; any TTF registered with `register_font` can be named in `Theme.font` |
| `Space.clip` | Done (part 2): the space's group node carries `clip_rect`, so the scene cuts everything under it, text and clients too, and the look's hit test uses the same cut. The look no longer cuts rects itself | — |
| A hit tag on each node | Only `TabSlot` carries numbers | The look keeps its own node-to-tag table and hit-tests the paint order. When hits move to the engine (step 7), nodes need the opaque hit tag contract 1 describes |
| Measuring titles | No measure outside `poise-render` | The look takes a measure function from the caller until `World` (step 5) has one |
| Outputs and their scale | Not in `Desktop` | Passed next to it, as 3b proposes |

**Previews (M3a).** `Desktop.previews` are drawn as 3.1 shows a window being placed: an outline with no fill, a black line outside and a white one inside (there is no XOR in the scene, and two lines show on any background), above the items of their space and cut by its clip. They take no clicks and do not animate.

**The system menu moves later.** In the design it is a shell overlay (step 6). Until then the look draws a `SystemMenu { window, entries, highlighted }` that its caller passes, above everything, below the box or above the icon, and hits its entries as `Target::MenuEntry(i)`. In step 6 the menu's state, its entries and what each one does move to the shell; the look keeps only its style.

Not measured: whether one scene for all outputs costs too much (see Second opinion). This look writes nodes only when the desktop changes, so it gives no new evidence either way.

**Choosing the look in the compositor.** `poise --look win31`, or `poise_look win31` in a sway config (`[appearance] look = "win31"` in TOML), runs the i3 WM with the 3.1 look; `edge` ([LOOK_EDGE.md](../LOOK_EDGE.md)) is the default. It is a way for the FX look to draw, with the same motion and settle code. The backend holds the look as one `Box<dyn poise_desktop::Look>`, made in `make_look`, the only place that names a look, at start and when a reload or the command `poise_look` chooses another: the new look takes over the surfaces and the overlays, draws all windows once without motion, and then `Look::clear` takes the last look's nodes out of the scene. In step 6 that function and the trait object move to the shell as its look half. The trait:

- `output_metrics(scales)` and `metrics_of(output)`: layout, configures and `take_look_metrics` all read the chosen look's metrics, so a 3.1 tile is told its size inside the 18 px title bar and the 4 px border.
- `draw(&Desktop, &Surroundings, scene, now)`. `Surroundings` moved from `poise-look-fx` to `poise-desktop`; look-fx re-exports it.
- `bind_surface`, `surface_for_window`, `anchor_node` (where popups attach) and `retained_buffer_ids`: engine state that the looks keep until `World` (step 5).
- `part_at(scene, point) -> PartAt { item, part, rect }`. The backend turns a part into a WM command until the shell does (step 6): a press on a title focuses the window and moves it when it floats, a press on an edge resizes a floating window, a slot activates its tab, a middle click on a slot closes it, and a double click on the box closes the window. The FX look answers `None`; its tab slots still go through `poise-input`.
- `set_hovered_tab`, and `overlays` / `overlays_mut` for the spotlight, callouts and walkthrough, which only the FX look draws. With the 3.1 look the AI tools still change the overlay state, and nothing draws it.
- `draw_if_changed(desktop_rev, …) -> bool`, `invalidate` and `surface_facts` (step 7a's skip): the FX look draws only when its inputs changed; the 3.1 look takes the defaults and draws every time `sync_scene` runs, which 7a already limits to frames where something changed. Anything that changes what a look draws without changing the desktop must bump its own state or call `invalidate`.
- `as_any` for what only one look has: the backend's `fx()` gives the FX look's config on reload and its agent-visual diagnostics, and is `None` for the 3.1 look. A change of `appearance.look` takes effect at the next start, or with a live switch while the apps stay open ([LIVE_SWITCH.md](live-switch-design.md), "Another look").

`poise-input`'s modes took `&SceneReconciler` only to find surfaces; they now take a `Fn(WindowId) -> Option<SurfaceId>`, so `poise-input` uses `poise-look-fx` only for `badge_glass_material`.

**Additions for choosing the look:** one, in `poise-desktop`: the `Look` trait with `PartAt`, and with it a dependency of `poise-desktop` on `poise-scene` (allowed: below the line on above it). The backend gains `poise-desktop` and `poise-look-win31` as dependencies, an engine-on-look edge like the one to `poise-look-fx` that step 6 removes. `crates/poise-harness/tests/look_win31.rs` runs the compositor with the 3.1 look: the configure size, a title click that focuses, one click on the box that does nothing and a double click that closes, and the drawn title bars.

## Step 7a: what landed, and what the later rules of step 7 must know

The first loop rule: what changes nothing in the world draws nothing and rebuilds nothing.

- **Buffer commits.** The commit handler records a buffer only when the commit attaches one (`BufferAssignment::NewBuffer`). A commit that only asks for a frame callback, or sets nothing at all, uploads nothing and damages nothing; before, it was taken for a new buffer with empty damage, and empty damage counted as the whole surface. A new buffer of the same size and opacity, with no change of attributes, role, title, configure ack, popup or subsurface node, goes to the surface store and damage only: the handler no longer runs `sync_scene`. Anything else takes the full pass as before (`world_changed` in `CompositorHandler::commit`, plus any change of the scene graph's generation during the commit). A surface whose node exists but is not in the paint order (a window on a hidden workspace, a panel under a fullscreen window) damages nothing; before, a hidden window's commit damaged its layout rect on the visible workspace. A layer surface is arranged again only when its state changed, its buffer came or went, or it was never configured; a panel that draws a new frame (a clock) no longer re-runs the exclusive-zone solver and a full pass.
- **Pointer motion and IPC.** `dispatch_input_event` no longer settles the scene for a pointer motion; hits use the scene as last drawn. Keys and buttons still settle first.
- **Draw gating.** `SceneReconciler::reconcile_if_changed(desktop_rev, …)` runs `reconcile` only when the desktop's build count (`DesktopCache::desktop_with_builds`), the surroundings (outputs, focused output, frozen set, layer materials), the config, the look's own state (`revision`: hover, overlays, bound surfaces) or the windows' surface facts (`surface_facts`: buffer, mapped, subsurfaces) changed, or while something moves (scene springs, open/close/crossfade, callouts, overlays), plus one pass after it stops. `invalidate()` forces the next one; `reload_config` calls it. The list for foreign-toplevel clients is rebuilt on the same key. `SCENE_SYNCS` now counts real reconciles, not `sync_scene` calls.
- **Frame callbacks.** On DRM, an output that draws nothing answers frame callbacks from a timer, one refresh period after its last flip or last such answer (`KmsOutputPresenter::idle_callback_slot`, `DrmRuntime::pace_idle_frame_callbacks`), only for surfaces drawn on it. A callback of a surface no output draws stops the timer and waits for a frame that shows it. Headless answers callbacks without a pass over the scene when nothing else is pending. Presentation feedback for a commit that damaged nothing waits for the next presented frame, as in wlroots.

**What later rules must know.**

1. `sync_scene` still runs once per DRM dispatch and walks `DesktopCache`'s inputs (a compare of all containers), the frozen set, `Presence::styles`, `has_active_animations` (all nodes) and `surface_facts` (all windows). It allocates nothing while idle, but it is O(windows). A dirty flag set by the WM, the commit handler and the look would make it O(1); the gate above is the safe fallback.
2. A tiled resize still rebuilds once per answering window (15 per step with 10 windows, 45 with 40): each configure ack is a world change. Batching acks of one layout change into one settle is the next rule.
3. On vkms the remaining cost of `blink` is llvmpipe: each composite wakes its 8 rasterizer threads about 5 times (one per flush inside `poise-render`'s GLES frame) and the main thread about 10 times, about 43 wakeups per frame, against about 2 for sway's pixman. Fewer flushes per frame (no offscreen pass when nothing needs one) belong to the render work, not the loop. On a real GPU these threads do not exist.
4. Damage of a client buffer is still projected through the paint order (`collect_paint_order`, cached by scene and surface generation). A buffer commit bumps the surface generation, so `mark_surface_damage` rebuilds the paint order on every commit (O(nodes)), and the next `commit_damage_diff` diffs it. Keying that cache on the graph alone, with buffers looked up when drawing, would make a commit O(its own nodes).

## Step 7b: what landed, and what the later rules of step 7 must know

The second loop rule: a frame costs the nodes that changed, and a dispatch costs one pass however many commits it carried. Part 1 is described below; part 2 is in point 1 of the list after it.

- **Batched acks.** `CompositorHandler::commit` no longer runs `sync_scene`. A commit that changed the world (step 7a's `world_changed`, or the scene graph's generation) sets `PoiseState::scene_sync_pending`. The loop calls `flush_scene_sync` right after `dispatch_clients`, so the 40 acks of one tiled resize cost one full pass, not 40. Every `sync_scene` clears the flag. Code inside a dispatch that reads the scene sees it as it was before that dispatch's commits.
- **Windows at rest.** `reconcile_if_changed` tells apart "the inputs changed" (`inputs_same`) and "something moves". When only the clock moved, `reconcile_nodes` skips each window for which `at_rest` holds. Such a window was drawn before. No open or show animation, resize crossfade, WM view node or hiding ghost of it runs, and it is not waiting to be revealed. Its visibility (`placement_visible`) is also what it was last drawn with, because a space's fade is a spring in the scene and can hide or show a window with no input change. Its own springs run in the scene by themselves. A settle that ends on its timeout runs every window.
- **Paint order and damage.** `SceneGraph::paint_order_and_damage` builds the paint order incrementally. Each mutation path touches its node's revision (`touch`, in `node_revs`): `add_node`, `reparent`, `remove_node`, `get_mut`, `animate_rect_to` and `tick`. Surface changes bump a per-surface revision (`SurfaceStore::rev`). A node whose revisions and inherited transform, opacity, clips and output are unchanged reuses its resolved entry. Clip stacks are `Arc<[ResolvedClip]>`, shared per clipped group. The damage keys come out of the same walk. `commit_damage_diff` runs once per frame, in `sync_scene`; `reconcile` (the full pass, for tests and `invalidate`) still diffs by itself. **A debug build rebuilds the paint order in full on every frame and asserts equality**: a new mutation path that does not `touch` its node fails there ("the paint order reused a node that changed"), never silently in release.
- **Hashing.** `poise_scene::Fingerprint` replaces SipHash for the paint-cache key, damage fingerprints, `surface_facts`, and `SurfaceSet` / `SurfaceMap`, the backend's and renderer's per-frame surface collections. It mixes fully: a bijection per word plus murmur3's finaliser. It is for ids and values Poise makes, never for keys from outside.

**What later rules must know.**

1. **Part 2** chose its items from a profile of the GLES path. It added:
   - a GL state cache in the GLES renderer (`gles/state_cache.rs`). Every entry into Poise's GL code makes a `CachedGl`; code that draws must take one, never the raw `Gles2`, or the cache goes stale. A debug build compares it with `glGet` each frame.
   - a damage diff that pairs nodes by position.
   - kept answers for `has_active_animations` (generation plus tick count) and `has_pending_frame_callbacks` (cleared by a commit, a callback sent or a surface gone).
   A spring changed without a generation bump or a tick now fails a debug assert. It dropped `update_heights`, `prune_unused_textures` and the hit-test cache: too small in the profile. Step 8 owns `last_hit`. `sync_scene` itself is not O(1) yet; at 40 windows it no longer shows in the profiles.
2. What is left per frame is O(nodes): `expand_damage_for_region`, quadratic per blurred window (one rectangle per region was tried and drew more at 10 windows), the paint order walked again on a buffer commit, the damage diff over all nodes, the render graph built again, and one draw per node with its program and uniforms. That is landing F in [EFFICIENCY.md](efficiency.md).
3. The full settle rule (every affected client acks and commits before the layout applies) is still step 7c. Batching only made the acks cheap; it does not wait for them.

## Step 7c: what landed, and what step 8 must know

The third loop rule, sway's transactions: one layout change sends configures to every window it affects, and applies on screen at once, when every one of them has acked and committed, or at its deadline for the slow ones. A discrete change (a key binding, a command, a window that opens or closes) waits at most 50 ms (`HOLD_MS`, config `layout.settle_hold_ms`, sway-style `settle_hold_ms <ms>`; `0` shows every change at once). A continuous change (a pointer drag, or a change to a window that still owes an answer, such as a held key) applies with the next frame. Past its deadline a slow client gets what it got before 7c: its old frame clipped, never stretched, and crossfaded 1:1 when its new frame comes.

- **The tracker is the engine's.** `poise-backend/src/transaction.rs`, `PoiseState::transactions`. poise-wm's `ConfigureTracker`, with its own counter and its 150 ms, is gone, and so is the serial in `WmEvent::ConfigureRequested`. The tracker keys on the real xdg serial `send_configure` returns. `XdgShellHandler::ack_configure` records acks. A commit answers only after an ack of a serial at least as new as the one its transaction sent (smithay's `Serial` order, which wraps). Any commit counts, with or without a new buffer, as in sway. A commit of a frame drawn for an older configure does not.
- **Transactions.** A plan build, `begin()` to `finish(now)`, forms one transaction of the configures sent inside it. Builds nest, and only the outermost `finish` forms the transaction. Transactions with no window in common run side by side, each with its own deadline. So a slow client holds only the change it is part of; another workspace, another output or a drag of another window goes on (`transaction_settle::a_frozen_client_never_holds_another_workspace`). A build that touches a window of a transaction in flight joins it as its next one, where a newer serial for a window replaces its older one. A build that touches several merges them first. Such a build is continuous, so the one in flight and its next are both due in the next pass, and every member goes to the newest layout in that frame.
- **Discrete and continuous.** `finish` decides: a build is continuous when a pointer drags a window (`set_dragging`, from `PoiseState::floating_drag`: floating moves and resizes, the only pointer drags Poise has), or when it sends a configure to a window that still owes an answer or is in a transaction in flight. A continuous transaction is due when it forms. The scene pass that follows applies it, and each output draws that scene with its next frame: 120 Hz on a laptop panel, 60 Hz on an external screen, and for a window on both, the first of them to draw. So the tracker needs no output and no refresh rate. A discrete one is due after `hold_ms`. Measured on the headless backend with the output and the loop at 120 Hz, a client that answers D ms late beside a fast one (medians of three runs, interleaved with main): press-to-move 1.7 / 31.8 / 50.6 / 50.6 ms at D = 0 / 30 / 50 / 80 (main 1.5 to 3.0 at every D), a 120 Hz pointer resize of the slow window 120 to 121 moves/s with a longest gap of 9 to 16 ms at every D (main 120 to 121, 9 to 15 ms), and a hung client 51 ms on the first press, then 1 to 3 ms. **On DRM this is reasoned, not measured:** there the pass that applies a continuous change runs before the next vblank, so a drag should keep main's rate and latency. A check for the owner after landing: drag a floating window's corner beside Chrome on the laptop's 120 Hz screen, and resize a tiled split with Chrome in it by key, held.
- **Behind.** A client that has owed an answer for 200 ms (`BEHIND_MS`) with no answer at all is behind; any answer restarts the clock. A client behind is not waited for until it has answered the latest configure sent to it: it stays a member, so the layout around it still applies at once. So a hung app costs one 50 ms hold, not one per action (`transaction_settle::a_hung_client_costs_one_hold_not_one_per_action`), and rejoins by itself once it catches up (`a_client_that_recovers_is_waited_for_again`). The 200 ms stays apart from the hold: it also remains the look's wait for a new window's first buffer (`open_settle`, never-stretch).
- **What counts as a configure to wait for.** As sway's `should_configure`: a configure that repeats what the client was last told (smithay's `has_pending_changes`) is sent but waited for by nothing. A window that maps already drew at the size its initial configure gave (the ghost-window fix, 831ec91). So its own map waits for nothing, only the neighbours it shrinks.
- **The loop holds, the look shows.** `sync_scene` calls `tick(now)` before the look draws. The look gets `held()` as `Surroundings::held` (where `frozen` was). `poise-look-fx/src/settle.rs` keeps only how the wait looks:
  - A held window keeps its last drawn rect and its frozen frame. So does every tiled window of its space, so the old layout stays whole.
  - A new window shows as soon as it has content, also while it is a member. Until nothing held or moving covers its rect it is drawn below the other tiles (`Settle::height_below`).
  - On apply, the cross-fade starts from the frame the window kept. A frame pinned for a configure is what `capture_resize_snapshot` takes, and the engine unpins released windows only after that frame is drawn.
  - The Windows 3.1 look (`poise-look-win31/src/hold.rs`) holds the same windows and jumps when the transaction applies.
- **Wakeups.** `look_settling()` is also true while a transaction is in flight, so every loop (headless, nested, DRM) wakes each frame until it applies at its deadline. A change of the held set changes the look's inputs, so `reconcile_if_changed` runs the full pass (no window "at rest" is skipped). The scene's mutation paths still touch their nodes: the 7b debug asserts (paint order, springs) held on the whole suite.
- **Outside every transaction:** popups, layer surfaces, lock surfaces and the initial configure of an unmapped toplevel. A transaction in flight never delays a lock: the lock surface is configured and the session confirmed while a frozen client still holds the layout behind it (`transaction_settle::a_held_layout_never_delays_the_lock`).
- **Workspaces and fullscreen.** A window going fullscreen is a member like any other: it keeps its old rect and frozen frame until it commits its fullscreen size. The hold covers the held windows' spaces. In a workspace switch where the space being hidden and the space being shown both hold windows, each space keeps its own windows at their old rects while the spaces fade or slide as they would. The two holds are one transaction if one build made them, and otherwise two that apply independently. Neither space's hold delays the switch itself. Within one space a held window still holds the space's other tiles, so that space's layout is never drawn half old and half new.
- **Live switch.** After a restore, the first settle sends configures to the returned windows, and they form one transaction like any other. A returning window that never answers holds that layout only for the hold (`live_switch::a_returning_window_that_never_answers_holds_the_layout_only_until_the_timeout`). A window that comes back without a buffer is unmapped by `host_settled`, and `forget` takes it out of every transaction.
- **Tests.** Tracker unit tests are in `transaction.rs`. `poise-harness/tests/transaction_settle.rs` has eleven cases: a slow client (the layout applies when it commits), a frozen client (applies at 50 ms), a commit for an old configure (still held), a new window (shows with the layout it maps into), a frozen client and another workspace, the lock, the 3.1 look, a hung client (one hold, not one per action), a client that recovers, a second press before the client answered (shows at once), and a pointer drag of a window that never answers (follows the pointer each frame). The look-fx test `a_held_layout_applies_in_one_frame_and_damages_old_and_new_rects` checks that the apply frame damages both the old and the new rects and that every frame matches a full pass. The harness client's `pump` and `pump_until` now commit after they ack, as real clients do. Tests that captured right after a layout change without letting the clients answer now let them answer (`wayland_core`, `look_win31`).

**API for step 8.** Step 8 drives it from its `Plan` diff at settle, exactly as `process_wm_events` and `open_toplevel` do today:

```rust
pub const SETTLE_TIMEOUT_MS: u64 = 200;                   // = BEHIND_MS
pub const BEHIND_MS: u64 = 200;                           // no answer this long: behind
pub const HOLD_MS: u64 = 50;                              // default hold of a discrete change
impl Transactions {
    pub fn new(hold_ms: u64) -> Self;                     // Default: HOLD_MS
    pub fn set_hold_ms(&mut self, hold_ms: u64);          // layout.settle_hold_ms, on reload
    pub fn set_dragging(&mut self, dragging: bool);       // before finish: a pointer drag is continuous
    pub fn begin(&mut self);                              // a plan build starts (nests)
    pub fn building(&self) -> bool;                       // inside a build: defer the pass
    pub fn send(&mut self, w: WindowId, serial: Serial);  // a configure sent in this build
    pub fn join(&mut self, w: WindowId);                  // in this build, nothing to answer (a window that maps)
    pub fn finish(&mut self, now_ms: u64);                // the build's configures form one transaction
    pub fn ack(&mut self, w: WindowId, serial: Serial);   // xdg_surface.ack_configure
    pub fn commit(&mut self, w: WindowId) -> bool;        // true: a member of the one in flight is done
    pub fn forget(&mut self, w: WindowId);                // unmapped or gone
    pub fn tick(&mut self, now_ms: u64) -> Vec<WindowId>; // apply; the windows that applied
    pub fn held(&self) -> &BTreeSet<WindowId>;            // Surroundings::held
    pub fn waits_for(&self, w: WindowId) -> bool;         // keep its frozen frame
    pub fn deadline(&self) -> Option<u64>;                // the earliest in flight
    pub fn is_settling(&self) -> bool;
    pub fn is_behind(&self, w: WindowId) -> bool;
}
```

`PoiseState::configure_toplevel` returns `Option<Serial>`: `Some` when the configure changes what the client was told, which is what to pass to `send`. `send_toplevel_configure` does both. A `process_wm_events` inside an open build (a window that maps) leaves its pass to `scene_sync_pending`, so no frame shows the build's layout unheld.

**What later rules must know.**

1. The unmapped preview (`configure_unmapped_toplevel`) still clones `WmState` and `World` once per open, and the baseline has no open scenario. A pure "where does it go" step in the rules and the WM would replace the clone. The tracker gives the WM no notion of a pending leaf: a toplevel is outside the layout until it maps.
2. The tracker does not hold focus or `Activated`. A configure that changes only states is waited for like a resize. Focus changes send none today, so nothing waits on a click.
3. `tiled_resize` in the baseline answers each configure at once, so it pays at most one extra round trip per step. `window_open` and `window_close` draw about three more frames while the neighbours answer (docs/PERFORMANCE.md).
4. Unlike sway, a drag never waits: each step is continuous and applies with the next frame, so a slow or hung window in it is drawn clipped until it catches up. A tiled border drag by pointer, when step 8 adds one, must call `set_dragging(true)` for its builds as the floating drag does.

## Step 5: what landed, and what step 6 must know

`poise_shell::World` exists and the backend owns it (`PoiseState::world`, changed only in `crates/poise-backend/src/world.rs` and the handlers that call it). Everybody else gets `&World`. Golden frames and IPC output are unchanged.

- **What `World` holds.** Per window (`WindowInfo`): title, app id, `x11` (only `class`, because satellite passes only `WM_CLASS`), pid, `parent` (a window) and `has_parent` (any parent, also one that is not a window yet), `modal` (always `false`: Wayland has no hint and satellite passes none), `min_size` and `max_size` as the client sent them (0 is no limit), `wished_decoration` (from `xdg-decoration`, before or after the first commit), `urgent` (always `false`: Poise keeps no urgency), the committed geometry `size`, and `has_content`. Outputs (`OutputInfo`: name, make, model, serial, rect, scale, refresh). Input devices: libinput devices on DRM (two lines in `drm/mod.rs`), and on the nested, offscreen and headless backends one virtual keyboard and one virtual pointer (`virtual_device: true`). `Seat`: `locked` (locked or a lock being confirmed), `focused_output`, `pointer`. `now_ms`. Seat and time are written before each event and each draw; `focused_output` is the WM's after the last settle.
- **Ids.** `World::open_window` gives a `WindowId` at the initial commit, `World::add_output` an `OutputId` when the backend adds an output. Neither is given twice in one process. The WM's `open_window_with_options` takes the id; `open_window` and `open_window_on_workspace`, which take the next id themselves, exist only with the feature `test-support` (dev-dependencies). `cargo build -p poise-compositor` has no such method.
- **Over a live switch.** `WmSession.next_window_id` is now the engine's counter: the backend writes `max(WM, World)` into the snapshot, and on restore raises `World` from it before the tree is restored, also when the tree cannot be read. A returned window takes its old id back through `World::return_window`, which raises the counter past it. The host's `(app, surface) → WindowId` map is unchanged. Output ids are not kept: the session matches outputs by connector name (`take_session`), nothing in the snapshot stores an `OutputId` that is used after a restore, and a new Poise numbers its outputs from 1 in the order the backend adds them, as before. IPC `get_outputs` ids are the same as before because of that. Test: `live_switch::window_ids_survive_a_crash_and_are_never_given_twice`.
- **The WM's stand-in output.** When a window opens while there is no output, the WM still makes `headless-0` with an id of its own. The WM raises its counter above every id it is given, and the backend adopts the stand-in into `World` (`World::adopt_output`), which raises the engine's counter past it. So the ids never collide.
- **Events.** `poise_shell::Event`: `WindowOpened`, `WindowChanged { changes }` (title, app id, parent, size limits, size, content, wished decoration), `WindowClosed { last }`, `Request` (fullscreen with `before_open` for a request before the first commit, unfullscreen, maximise, unmaximise, minimise; `Move`, `Resize`, `Activate` and `WindowMenu` exist but are not sent yet), `OutputAdded`, `OutputChanged`, `OutputRemoved { last }`. The backend changes `World`, then calls `PoiseState::deliver` inline, which hands the event to `AiRuntimeBridge::event` (the stand-in for the shell until step 6: semantic rules on open and on title or app id changes) and that to `WmState::event`. A window's commit sends `WindowChanged` only when something in `World` changed; before this, every commit called the rules' metadata update.
- **Old calls removed.** `ai.open_window`, `ai.update_window_metadata`, `ai.on_window_closed` from the backend, `wm.close_window` for a closed toplevel, `place_new_toplevel` and the backend's placement hints (the WM's `window_opened` reads them from `World` now), `wm.set_window_pid`, `wm.add_output_detailed`, `wm.configure_output`, `wm.remove_output` from the backend, and the backend's fullscreen calls. **Kept beside the new path:** interactive move and resize (`begin_floating_drag` and the engine's drag, until the shell captures the pointer in step 8), `wm.return_window` for a window coming back after a switch (restore is not an event, as the contract says), and `wm.close_window` for windows of the snapshot whose app never came back (they were never in `World`).
- **The look reads `World`.** `Look::draw(&Desktop, &World, &Surroundings, scene, now)` (and `SceneReconciler::reconcile` the same). `Look::draw_if_changed` takes `&World` too: since step 5 the fx look's key holds the outputs (id, rect, scale) and focused output of `World` instead of the surroundings' outputs, and the backend's commit handler counts a commit as a world change when `toplevel_committed` changed `World`, a foreign handle or sent the initial configure. Output rects and the focused output come from `World`, for both looks; the backend's `look_scales` (the scales `output_metrics` takes) come from `World` too. `Surroundings` (in `poise-desktop` since step 4) keeps only `frozen` and `layer_effects`, until step 7 and step 6 move them. The looks still keep the window-to-surface map (`bind_surface`): a surface is engine state that `World` does not show, as the contract says. `poise_testkit::world_of(&wm)` builds the `World` an engine would have, for tests that drive the WM alone.

**Differences we accept.** The WM gets the title and app id of a commit only when they changed, so rules that run on a metadata change run as before, but the WM is not called on every commit. A parent named before the parent window opened counts as a parent for placement, as before (`has_parent`), but `transient_for` stays empty until the next `set_parent`, as before.

**What step 6 must know.** `AiRuntimeBridge::event` is the seam: `ShellI3::event` takes its place, with the semantic rules and the WM behind it. The WM still keeps its own copy of title, app id and pid in `WindowMeta` (IPC and criteria read it); reading them from `World` instead is step 6's choice. `WmState::window_opened` and `place_opened_window` are the WM's half of opening; the rules' half is `SemanticRuleEngine::window_opened`. `World` has no `Effect` yet, and keys, pointer, devices, timers and frames are not events yet (step 8). `SpaceId` is still the workspace id.

## Step 6: the i3 shell, and what each branch moves

**Step 6.0 (landed first).** `crates/poise-shell-i3`, below the line. `ShellI3` has two halves so far:

- `ShellI3::event(&mut self, &mut WmState, &World, &Event) -> Vec<WmEvent>` replaces `AiRuntimeBridge::event`: the semantic rules on an opened window and on a title or app id change, then `WmState::event`, exactly as before. `semantic_rules: SemanticRuleEngine` moved from `AiRuntimeBridge` to the shell; the AI tools reach it as `state.shell.semantic_rules`. The shell has an `ai` feature (the backend's `ai` turns it on); without it `event` is `wm.event` alone. `PoiseState::deliver` still tells the AI bridge to forget a closed window's captures (`ai.on_window_closed`) before it hands the event over.
- The look half: `ShellI3::look: Box<dyn Look>`, made by `make_look` in the shell (the only place that names a look), and `ShellI3::fx()` / `fx_mut()`. The backend's `PoiseState::fx()` delegates; `self.look` is now `self.shell.look`.

**Not like the signature in the plan.** The WM stays in `PoiseState::wm` and is passed to `event` as `&mut WmState`. Moving it into the shell would touch every `self.wm` in the backend (several hundred lines across state.rs) while steps 5 and 7a work there; a branch that moves it, or step 8, can do it in one sed. **New allowlist edge:** `poise-backend -> poise-shell-i3`, because the backend holds a concrete `ShellI3` until `trait Shell` (step 8) lets the compositor hand it in. So the allowlist is not empty at the end of step 6; see the table below for the three edges that step 8 removes.

**Edges after 6.0.** `poise-backend -> poise-look-win31` is gone. `poise-backend -> poise-look-fx` stays: `fx()` returns `&SceneReconciler`, and its callers belong to several branches (below); `SceneReconciler::slot_of` is in the tab-hover path (d). The last branch to move an `fx()` caller makes `PoiseState::fx()` go and removes the edge. `poise-input -> poise-look-fx` is `badge_glass_material` (agent HUD card, `crates/poise-input/src/mode.rs`), which (d) moves.

Three edges are not removed by moving one area out of the backend. Each still has an owner:

| Edge | What uses it | Removed by | How |
| --- | --- | --- | --- |
| `poise-input -> poise-wm` | The keymap actions (`InputAction` carries `WmCommand`, `Direction`, `LayoutMode`) and the modes (`WmState`, `NodeId`) | **6a and 6d**: the later of the two | Row 6 moves the keymap actions and the modes into the shell. What stays in `poise-input` (key state, matching, gestures, hit-testing) uses no WM type. 6a moves `InputAction`'s WM arms, 6d the modes; the later branch drops the dependency |
| `poise-backend -> poise-wm` | Ids and output vocabulary (`WindowId`, `OutputId`, `OutputTransform`, `OutputModeInfo`), which the backend takes through `poise-wm`'s re-exports of `poise-types`; and the WM interface (`WmState`, `WmEvent`, `WmCommand`, `TransactionOutcome`, `InputDeviceInfo`, `CursorWarp`, `BindingEventInfo`, `NodeId`, `desktop`) | **Step 8** | The ids and output types are imported from `poise-types` instead. That is mechanical, and any step 6 branch may do it for the files it touches. The WM interface goes when the WM moves into the shell and the backend talks to it only through `trait Shell` (World and events in; plan, scene and effects out) |
| `poise-backend -> poise-config` | The engine reads `PoiseConfig` for outputs, DRM, input devices, XWayland, the host and the protocols; 6a takes the shell's part (bindings, keymap, reload) | **Step 8**, narrowed by 6a | An engine config type in `poise-shell` (contract 1): output directives, input device settings, XWayland, sockets. The shell builds it from `PoiseConfig` and hands it to the engine at start and on reload. `PoiseConfig` stays below the line |

So after step 6 the allowlist holds `backend -> wm`, `backend -> config` and `backend -> shell-i3`, and all three go in step 8.

Line numbers below are from the 6.0 head and move with every merge; the function names are what counts. "state.rs" is `crates/poise-backend/src/state.rs`.

**(a) Bindings, keymap and config.**
- Files: `keys.rs` (`resolve_keymap`, `route_key`, `dispatch_key`; its virtual-keyboard `Dispatch` is protocol code and stays). In `input_protocols.rs`: `route_key_through_inhibitor` (the keymap part), `apply_input_config`, `handle_input_ipc_command`.
- Fields: `config_path`, `config`, `config_raw`, `keymap`, `keys` (mixed: key state is engine).
- state.rs: startup commands and `spawn_command` (~1004-1045); `build_wm_input_devices`; `reload_config` (with its `fx_mut()` call); the `Wm`, `WmSequence`, `Spawn`, `SwitchVt`, `ReloadConfig` and `Quit` arms of `execute_input_action`; `handle_switch_trigger`; the `ReloadRequested` arm of `process_wm_events`.
- Edges: narrows `backend -> poise-config` (step 8 removes it). Moves `InputAction`'s WM arms out of `poise-input`; with (d), removes `poise-input -> poise-wm` and the backend's use of `poise-input`.

**(a) what landed.** 6a is the top of step 6, on 6d's head (with 6c and 6b), and step 6 lands as one: the coordinator put 6a last because 6b, 6c and 6d had already changed the key path. Edges removed: `poise-input -> poise-wm` and `poise-backend -> poise-look-fx`.

- **`poise-input` names no WM type.** It keeps key readings (`KeyReading`, `Modifiers`, `keycode_key`), matching (`Keymap<A, C>`, `Keybinding<A>`, `SwitchBinding<C>`), gestures (`GestureBinding<A>`, `GestureOutcome<A>`, `GestureTracker`) and the inhibitor route, all generic over the action. `BindingAction::switch_vt` is all matching needs to know about an action (Ctrl+Alt+F*n* in every mode, and past an inhibitor). `GestureTracker::update` returns whether to forward. The i3 shell's types live in `poise-config`, which parses them: `InputAction`, `AgentPeekStyle` (was `poise-input`'s `peek.rs`), `default_keymap` (was `Keymap::default_sway_like`), and `Keymap`, `Keybinding`, `SwitchBinding`, `GestureBinding`, `GestureOutcome` as aliases (`poise_config::bindings`). The backend keeps `poise-input` for what is the engine's: hit testing, key readings, gestures, inhibitor state, regions.
- **The shell holds the config.** `ShellI3::config`, `config_path`, `config_raw`, `keymap` (resolved) and the key router replace the `PoiseState` fields. `ShellI3::new(config, config_path, animate_layout)`. `ShellI3::configure_wm` sets the WM up at start (it was inline in `new_bare_metal`); `wm_input_devices` builds the IPC input devices. The engine still reads its own settings through `self.shell.config` (outputs, XWayland, the host's focus-follows-mouse and layer effects) until step 8 gives it a config type of its own. Its input settings are the ones it last applied (`input_protocols.applied_input`): libinput devices, touchpad scroll factor and the inhibitor policy read those, not the shell's config.
- **Keys: the engine reads, the shell decides** (`poise_shell_i3::bindings`). The engine reads a press through the keyboard's XKB state into `KeyReadings` (`keys.rs` `read_key`, unchanged) and calls `ShellI3::route_key(KeyId, &KeyReadings, pressed, &KeyContext)`. `KeyContext` is the WM, the last drawn scene, the lock and the focused surface's `InhibitorState`. The `KeyDecision` says whether to forward, the action, the IPC binding trigger, whether to toggle the inhibitor (the engine does, `toggle_focused_inhibitor`), and the `ShellAction`s to run now (the system menu's, mode notices). `KeyId` is a source number and an XKB keycode: the seat keyboard is `KeyId::SEAT`, and the engine numbers its virtual keyboards. Release bindings, intercepted keys, repeat (`next_key_repeat_deadline`, `tick_key_repeat`), `release_held_keys` and `forget_key_source` are the shell's. `resolve_keymap` moved with it, so the shell depends on `xkbcommon` (no Wayland features) for keysym names and `--to-code`.
- **What a binding does.** `ShellI3::binding_actions` turns the shell's arms of `InputAction` into `ShellAction`s: `WmList { commands, stop_at_list_end }` (a single command, or a sequence that stops where sway stops a command list), `Spawn`, `SwitchVt`, `ReloadConfig`, `Quit`. `execute_input_action` runs those first and keeps the arms 6c and 6d left (transactions, the timeline, the palette, approvals, the modes). `bindswitch` is `ShellI3::switch_actions`; the lid state stays the engine's. `floating_modifier` is `ShellI3::floating_modifier_drag(button, modifiers)`; the drag stays the engine's, as in 6d.
- **Reload.** `ShellI3::reload_config(&mut WmState, primary_output)` reads the file, applies the diff to the WM, the keymap and the FX look (so the reload's `fx_mut()` is the shell's own), sets the font, and returns what the engine does: `DamageAll`, `SetWallpaper`, `ApplyInput(InputConfig)` (`apply_input_config` takes the settings now), `WmEvents` (the gaps), `ReloadOutputs` and `Spawn` for `exec_always`, in the order they ran before. `PoiseState::reload_config` and the `ReloadRequested` arm are one call each. Startup commands are `ShellI3::startup_commands`; whether this is the first start, and spawning with the session's environment, stay the engine's (`spawn_command`).
- **Kept in the engine, against the list above.** `handle_input_ipc_command` (`poise_motion_*`, `poise_key`, `poise_gesture`) injects input for the harness, like 6c's `inject_input`: it stays with the protocol code. `apply_input_config` acts on the seat and libinput, so it is the engine's half of an input reload; the shell's half is `ApplyInput`.
- **With step 5 and 7a (through 6.0's 07bc17b).** `sync_scene` draws through `ShellI3::draw_if_changed(builds, …)`, which hands the 3.1 look its system menu and then asks the look's `draw_if_changed`; `counters::SCENE_SYNCS` counts only passes that drew, as 7a has it. The key hold of a session that went away (`input_held`) is `KeyContext::input_held`: only a VT switch runs, and a key that went down during the hold stays hidden from clients. `xkb_numlock` on reload reads the engine's applied input settings. `wm.snap.enabled` (`floating_snap`) is set by the shell's `configure_wm` and on reload. The debug dump's `keyboard_leds`, `keyboard_focus`, `keyboard_grab` and `idle_inhibit` are in the engine's part (`ipc_host.rs`).
- **With main at 78c0799 and the title bars (76510ef).** The title bars follow the font and the sway config in the shell: `make_look` gives the FX reconciler `titles`, `font` and a `RendererTextMeasure`, and `ShellI3::reload_config` sets them and the font description again. The xcursor theme is set where the engine applies input (`ApplyInput` calls `xcursor::configure_theme` before `apply_input_config`). The verbatim config text (`config_text`, what `GET_CONFIG` returns) is built by the shell into `config_raw`. `poise_tick` moves the manual clock, then draws, then rebases the pointer, in `ipc_host.rs`. KMS's busy-commit wait and the host's slow-client rule touch only engine files and came over as they were.
- **`backend -> poise-look-fx` is gone.** Reload was 6a's `fx()` caller, and 6b moved `poise_inspect_visuals` into the shell, so `PoiseState::fx()` went and the backend no longer depends on `poise-look-fx`. The allowlist holds the three edges step 8 removes: `backend -> wm`, `backend -> config` and `backend -> shell-i3`.

**(b) Sway IPC.**
- Files: `ipc.rs`; in `headless.rs`, `poll_ipc_with_state_and_gles`, `debug_dump_json`, `poll_ipc_full`; `runtime.rs` `poll_ipc` and the `queued_ipc_events` broadcast. Helpers it calls: `desktop_compat.rs` `xkb_layout_names`, `xwayland.rs` `xwayland_ipc_status`.
- Fields: `ipc_socket_path`, `queued_ipc_events`.
- state.rs: `handle_custom_ipc_command` (~3062-3455), including `poise_inspect_visuals` (`fx()` calls, `mode_stack`); the `queued_ipc_events` pushes in `process_wm_events`.
- Edges: removes `backend -> poise-ipc`.

**(b) What landed.** `crates/poise-shell-i3/src/ipc/`: the socket server (`IpcServer<D>`, generic over the engine loop's data because it registers its fds on the engine's `calloop` loop; the backend's `SharedRuntime` holds an `IpcServer<PoiseState>`), `ipc::poll`, which routes every request, `debug_dump`, and `ShellI3::inspect_visuals`. `ShellI3::ipc: ShellIpc` holds `socket_path` (was `ipc_socket_path`; spawned programs get it as `SWAYSOCK`) and `events` (was `queued_ipc_events`). The backend has no `poise-ipc` and no Sway wire format left; its side is `ipc_host.rs`, which implements `ipc::IpcHost`.

- **Not all of `handle_custom_ipc_command` moved.** The shell answers the Sway messages, `poise_debug_dump` and `poise_inspect_visuals`, and hands every other `RUN_COMMAND` to `IpcHost::engine_command` before the WM sees it, as before. The rest (`poise_tick`, `poise_capture_png`, `poise_click`, `poise_screenshot`, `poise_inspect_layers`/`_glass`/`_v2`/`_color`, HDR, virtual outputs, `poise_set_scale`, `poise_switch`, `poise_xwayland`, the input commands) reads seats, layer surfaces, scene surfaces, output heads and the GL renderer: engine state that the shell must not see. It stays in the backend as `PoiseState::handle_engine_command`, which returns a reply string and no WM events (no arm ever returned any). The input commands in it are 6a's; `poise_switch` calls 6a's `handle_switch_trigger`.
- **`IpcHost`** is what IPC asks of the engine and of the parts of the shell still in the backend: `wm()`, `session_facts()` (mode name, config text, XKB layouts: 6d's and 6a's fields), `drawn()`, `engine_command()`, `engine_debug()` (the dump's engine keys: `xdg_ping`, `wayland_display`, `session_locked`, `backend`), `inspect_visuals()` (the backend passes the scene, `presence` and the mode facts to `ShellI3::inspect_visuals`) and `process_wm_events()`. When 6c and 6d move presence and the modes, those methods get shorter, not different.
- **IPC reports what is drawn, as sway does** (the deliberate change, cases (a) to (c) of 3b). `ipc::drawn_frames(look, desktop)` takes, for every placement, `metrics_of(output).border_width(kind, style)` and the content rect relative to `outer`, with the same rounding as the configure size. `poise_ipc::apply_drawn` puts that into window nodes: `border` `pixel` with `current_border_width` the drawn width, or `none` when nothing is drawn (with the thickness after `border none`, else 0); `window_rect` is the content rect. `GET_TREE`, `poise_debug_dump` and window and workspace events use it. A closed window reports what was drawn for it last (`ShellIpc::remember_drawn`). The map is built only for `GET_TREE` and for a batch that a subscriber gets and that carries a node (`IpcServer::needs_drawn`), from the desktop cache (a hit when idle).
  - Checked against a real headless swayfx 0.6.1 (sway 1.12; `default_border pixel 2`, two tiles on 1280×720): `pixel`, 2, `rect` 640×720 and `window_rect` `{2, 2, 636, 716}`; `border pixel 5` gives `{5, 5, 630, 710}`. `crates/poise-shell-i3/tests/ipc_drawn.rs` decodes with `swayipc-types` and checks the same shapes: a plain window, (a) an agent with `border none` now says `pixel` 3, (b) an agent on the 2 px theme says 3, (c) `window_rect` inside the frame, a plain and a floating `border none` with their thickness, and a close event of an agent.
  - **`border none` keeps the thickness, as in sway.** Sway reports `border: none` with `current_border_width` still at the thickness (2 with `default_border pixel 2`). So does Poise now, with or without what is drawn: `ContainerContext::border_thickness` (from `WmState::border_thickness`: the floating border for a floating container, else the theme's) is a value derived from settings the WM already had, not new WM state. The WM has no `border pixel N` and no per-container thickness, so the thickness is always the theme's or the floating one; a container with an agent status still reports the 3 px it draws. Before this, Poise reported 0.
  - `dev/run-sway-parity.sh` compares `rect` only, with `default_border none`, so it does not see this change.

**(c) AI.**
- Files: `ai_bridge.rs` up to the timeline-restore block (`TelemetryBridge`, `AiRuntimeBridge`, `push_*_ai_event`), `ai_ipc.rs` (all, with `poll_ai_ipc`), `virtual_input.rs`, the no-ai stub in `lib.rs`.
- Fields: `ai_socket_path`, `presence`, `ai`, `telemetry` (the frame counters in `drm`, `headless`, `nested` stay engine).
- state.rs: provenance pulses (`trigger_provenance_pulse`, `trigger_arrange_provenance`); the `ai` calls in `process_wm_events`; `presence.styles` in `draw_desktop` and `configure_sizes`; `record_human_input` in the pointer paths; `ai.on_window_closed` in `world.rs` `deliver`.
- Inside other steps' code: `ai.mark_window_visually_dirty` in the commit handler (7a); telemetry and `presence.styles` in `sync_scene`/`draw_desktop` (7a's draw gating); `presence.styles` in `configure_sizes`. Leave a one-line call there.
- Shared with (d): `ai_ipc.rs`'s overlay and mode tools call `look_overlays()` / `_mut()` and the mode stack; `sync_agent_hud_state`. Agree the API in (d) first or keep the calls as they are.
- Edges: removes `backend -> poise-ai`.

**What 6c landed.** `poise-backend` no longer depends on `poise-ai`, and `cargo tree -p poise-compositor --no-default-features` has no `poise-ai`: in `poise-shell-i3` it is an optional dependency behind the `ai` feature.

- **`poise_shell_i3::ai`** (feature `ai`; without it `ai_stub.rs`, zero-sized stand-ins with the same names): `AiRuntimeBridge` and `TelemetryBridge` (`bridge.rs`), the socket server, `PoiseAiAdapter` and `poll_ai_ipc` (`ipc.rs`, all of the old `ai_ipc.rs`), the AI half of virtual input (`virtual_input.rs`), and the AI halves of the timeline and the palette (`modes.rs`: `restore_timeline_keyframe_live`, `toggle_timeline_scrub`, `toggle_command_palette`, `palette_spatial_preview`). `ShellI3` holds `ai`, `telemetry`, `presence` and `ai_socket_path`; the backend reaches them as `self.shell.ai` and so on. `AiIpcServer<D>` is generic over the loop's data, so the runtime keeps an `AiIpcServer<PoiseState>`.
- **`trait AiEngine`** (`ai/mod.rs`) is what the tools need from the engine, implemented for `PoiseState` in `crates/poise-backend/src/ai_engine.rs`: the WM and the shell (`shell_and_wm` for both at once), `now_ms`, `sync_scene`, `process_wm_events`, the lock, capture, buffer sizes, layer surfaces as `LayerSurfaceInfo`, `inject_input`, and the modes and overlays (`mode_stack`, `overlays`, `overlay_node_count`, `sync_agent_hud_state`, the layout and timeline previews, `set_command_palette_mode`). Its default methods push events and pulses. It goes when the WM moves into the shell and the engine talks through `trait Shell` (step 8).
- **Contract 1 gained `poise_shell::Injection`** (`inject.rs`): pointer (move, press, release, click, double click, scroll) or keys (evdev code, depressed xkb mask, press/release/tap), `Delivered { events, resources }` and `InjectRefused`. The shell turns an agent's `VirtualInputCommand` into one; the engine's `PoiseState::inject_input` (`virtual_input.rs`, now always compiled: it is protocol code) delivers it with the same serials, times and frames as before, and the shell adds the pulse, the scene sync and the `input.injected` event. Agents see the same results and payloads.
- **Lock.** Capture and injection are refused by the engine's one check, `PoiseState::refuse_while_locked`: the tools call it through `AiEngine::refuse_while_locked` before anything else (so a locked session answers `SessionLocked` before `NotFound`, as before), and `inject_input` calls it again itself, so no shell can inject behind the lock. `From<SessionLocked> for AiBackendError` is gone; the shell maps the text.
- **Presence** moved out of `poise-ai` into its own crate, `poise-presence` (below the line, the shell's; `poise_shell_i3::presence` re-exports it), compiled with or without `ai` because annotations also come over sway IPC. The testkit and the look tests use it instead of `poise-ai`.
- **Telemetry and counters.** The engine counts frames and scene syncs itself (`PoiseState::record_frame` in `drm`, `headless` and `nested`, and one `SCENE_SYNCS` line in `sync_scene`) and hands each frame's time to `shell.telemetry`.
- **The calls left in other steps' code are single lines:** `self.shell.ai.mark_window_visually_dirty` in the commit handler (7a), `self.shell.presence` in `draw_desktop` and `configure_sizes`, `self.shell.ai.record_human_input` in the pointer and key paths, `self.shell.ai.on_window_closed` in `world.rs`.
- **What stays in the backend for 6d.** `ai_bridge.rs` keeps the engine's half of the palette and the timeline keys (`build_palette_suggestions`, `refresh_command_palette_preview`, `set_command_palette_mode`, the `*_action` wrappers), calling the shell for the AI parts, and `PoiseState::push_ai_event` and `trigger_arrange_provenance` stay as one-line wrappers for the mode code. The overlay and mode tools moved with the adapter, because they are methods of the same `AiControlBackend` impl and use `poise-ai` result types; they reach the modes through `AiEngine`. When 6d moves the modes into the shell, it replaces those trait methods with the shell's own state and deletes them from `AiEngine`.
- **`AgentStatus` stays in `poise-wm`** (`tree.rs`): `poise-input`'s agent HUD and walkthrough (`mode.rs`) use it and its colours, and `poise-input` is above the line, so it cannot take them from the shell. It moves when 6d moves those modes into the shell.

**(d) Modes, overlays and the system menu.**
- Files: `ai_bridge.rs` from timeline restore on (timeline scrub, command palette suggestions and preview, palette toggles).
- Fields: `no_overlays`, `mode_stack`, `tab_scroll_accum`, `look_press`, `last_part_press`.
- state.rs: `look_overlays()` / `look_overlays_mut()`; the mode toggles in `process_wm_events`; layout preview (`enter_`, `commit_`, `cancel_layout_preview`); `dispatch_input_event`; the mode arms of `execute_input_action` (palette, timeline, overview, HUD, peek, clone); tab hover in `forward_pointer_motion_unconstrained` (`SceneReconciler::slot_of`, `set_hovered_tab`); `press_look_part` and `part_at`; `look_press` in `forward_pointer_button`; mode routing and tab scroll in `forward_pointer_axis`; `mode_stack` reads in `keys.rs` and `headless.rs`.
- Inside other steps' code: `mode_stack` in `sync_scene` (7a).
- The system menu is new work: the backend has none; the 3.1 look draws a `SystemMenu` its caller passes (`crates/poise-look-win31/src/lib.rs`). Its state, entries and actions go into the shell.
- Edges: `backend -> poise-desktop` (`ItemKey`, `Part` in `press_look_part`; `Surroundings` goes with the draw call), `poise-input -> poise-look-fx`, and with (a) `poise-input -> poise-wm` and the backend's `poise-input`.

**(d) what landed.** Edges removed: `poise-input -> poise-look-fx` and `poise-backend -> poise-desktop`.

- **Modes.** `mode.rs` moved whole from `poise-input` to `poise-shell-i3` (`poise_shell_i3::mode`, the same names re-exported at the crate root), with its `badge_glass_material` call and its tests. `ShellI3::mode_stack` replaces `PoiseState::mode_stack`. `AgentPeekStyle` stays in `poise-input` (`peek.rs`), because `InputAction::PeekWorkspace` names it. `TabHit` carries `container: u64`, an opaque number; `poise_shell_i3::tab_child_node` turns a slot back into a WM node. So `hit_test.rs` uses no WM type. What still ties `poise-input` to `poise-wm` is only `keymap.rs` (6a) and one `WmCommand` in an `inhibit.rs` test.
- **The shell decides, the engine acts.** The shell's pointer and mode methods return `Vec<ShellAction>`: `Wm(command)`, `FocusAndDrag { window, edge }` (the engine still owns drags), `Redraw` (`sync_scene`) and `Notify(Notice)` (a `mode.changed` event). `PoiseState::run_shell_actions` runs them in order. That is a stand-in for contract 1's effects (step 8).
- **Shell first, on the last drawn scene.** `forward_pointer_button` asks `ShellI3::pointer_button` before layer surfaces, the modes and the client. That covers presses on parts (title, edge, slot, box), double clicks, the system menu and the capture until release. `pointer_motion` handles tab hover (`slot_of`) and the menu's highlight. `pointer_axis` cycles tabs with the wheel. `route_input` sends keys and pointer events through the menu and the mode stack, and reports a layout preview that closed. `dispatch_input_event` and the key path in `keys.rs` both call it, and still push their own `mode.changed`, as before. The engine keeps the floating-modifier drag (a binding: 6a), focus on press and layer focus, in the same order as before. A press while a drag holds no button is eaten, and its release ends the drag. That is how Move and Size from the menu end.
- **Modes and overlays.** `ShellI3::overlays()` / `overlays_mut()` replace `look_overlays()`. `overlay_node_count()` replaces `fx_overlay_node_count`. These are shell methods: `mode_action` (overview, HUD, peek, clone preview), `wm_event` (the WM's overview, HUD and peek requests, and a peeked workspace that is destroyed), `enter_layout_preview` / `cancel_layout_preview` and `sync_agent_hud`. Commit stays in the backend, because it applies a WM transaction or a timeline restore.
- **With 6c's seam.** 6c moved all of `ai_ipc.rs` (the overlay and mode tools too) and the AI halves of the palette and the timeline into `poise_shell_i3::ai`, behind `trait AiEngine`. 6d merged it and then removed `AiEngine::{mode_stack, mode_stack_mut, overlays, overlays_mut, overlay_node_count, sync_agent_hud_state, enter_layout_preview, enter_timeline_restore_preview, cancel_layout_preview, set_command_palette_mode}`. The tools read `shell()` / `shell_mut()` instead. They hand what the shell returns to the one new method, `AiEngine::run_shell_actions`. `commit_layout_preview` stays on `AiEngine`, because it applies a WM transaction. The palette (`poise_shell_i3::palette`: suggestions, preview, open and close) is the shell's and calls `ai::palette_spatial_preview` itself. `AgentStatus` and its colours moved from `poise-wm` (`tree.rs`) to `poise-presence` (`status.rs`). The WM keeps only `AgentAnnotation`. The HUD (`mode.rs`) and the presence styles read the status from there.
- **With 6b's IPC.** 6d merged 6b (75db584 directly, then again through 6c's 04f13d4). 6b's `ipc_host.rs` read the moved fields, so it now goes through the shell: `state.shell.mode_stack`, `state.shell.presence`, `state.shell.telemetry` and `self.shell.overlays()`. `IpcHost::inspect_visuals` still passes the mode facts and `presence` that the shell now holds itself. It can shrink to a call with no arguments once the engine no longer has to sync the scene first. That is left out here so the trait stays as 6b wrote it.
- **What is left.** The overlay tools still need the engine to draw in the middle of a tool: each reply counts the nodes drawn after the change. So they call `AiEngine::sync_scene` between the change and the reply. 6d moved two `fx()` callers that no branch owned behind the shell: the live switch in `host.rs` (`ShellI3::animates_layout`, `set_animate_layout`) and `is_layer_under_fullscreen` (`ShellI3::space_at_rest`). The callers left are reload (6a) and `poise_inspect_visuals` (6b, which moves it into the shell). So `backend -> poise-look-fx` goes with whichever of 6a and 6b lands later, together with `PoiseState::fx()`. `mode_stack` in `sync_scene` (7a) is one call, now through `self.shell`.
- **The draw call.** `ShellI3::draw(desktop, world, frozen, layer_effects, scene, now)` builds `Surroundings` and passes the system menu to the 3.1 look. The backend no longer names `poise-desktop`. It calls `Look` methods through `shell.look` (a `dyn Look` needs no import).
- **The system menu (new).** `poise_shell_i3::system_menu`. A single click on a window's box opens it and focuses the window. A double click closes the window, also while the menu is open. An entry acts when the button comes up on the entry it went down on. A click anywhere else closes the menu and does nothing more. Up, Down, Return and Escape work the menu while it is open; other keys go on to the bindings. It closes when its window goes or stops being activated. Entries, as far as the i3 WM supports them: Restore (when fullscreen), Move and Size (floating only: the window follows the pointer until the next click; Size moves the bottom-right corner), Minimize (always greyed: i3 has no minimised windows), Maximize (fullscreen), Close. The 3.1 look gained `Input::shell_menu` / `Win31Look::shell_menu`. When the caller has a menu, the box of a window that closes is `Part::Menu`, not `Part::Close`. The look's own tests and goldens do not set it and are unchanged. The shell sets `Win31Look::menu` before each draw. The look keeps the style and the `Target::MenuEntry(i)` hits. Tests: `crates/poise-harness/tests/look_win31.rs` (opens from the box, a greyed entry does nothing, Close closes, a click outside closes the menu, Maximize makes the window fullscreen) and `system_menu::tests`.

## Step 8: `trait Shell`

Status: design approved by the v0.8 coordinator 2026-12-22; phases A and B are on `feat/v0.8-s8-trait-shell`. The design below is what was agreed; "What landed (phase B)" says where the code differs.

**The trait** (`poise-shell`):

```rust
pub trait Shell {
    fn engine_config(&self) -> &EngineConfig;
    fn start(&mut self, eng: &mut dyn Engine, fx: &mut Effects);            // startup commands, first plan
    fn event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled;
    fn plan(&mut self, world: &World) -> &Plan;                              // cached while nothing changed
    fn draw(&mut self, eng: &dyn Engine, scene: &mut SceneGraph, now_ms: u64) -> bool; // true: it drew
    fn drawn(&self) -> Drawn<'_>;     // popup anchors, retained cross-fade buffers, settling, animating
    fn poll(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {}            // the shell's own sockets
    fn snapshot(&self) -> Vec<u8>;
    fn restore(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects);
}
```

- The engine holds a `Box<dyn Shell>` that `poise-compositor` (or the harness) makes. For each call the engine swaps in a zero-sized `NoShell` (no allocation) and passes itself as `&mut dyn Engine`. So the shell gets the engine's services and the borrow is legal, and the shell cannot call back into itself through the engine: "the shell cannot call back" from the Loop section, enforced by the types.
- **`trait Engine`** is the optional services of contract 1. A minimal shell needs only `world()` and `scene()`; the rest are for automation and IPC: `now_ms`, `frozen(window)` (from the configure tracker), `refuse_while_locked`, `capture_window_rgba`, `window_buffer_sizes`, `layer_surfaces`, `inject(Injection)`, `engine_command(&str)` (the engine's half of IPC: `poise_tick`, captures, virtual outputs and the rest of `handle_engine_command`), `engine_debug`, and `watch_fd` (the engine wakes the loop and calls `poll` when a socket of the shell is readable). `AiEngine` and `IpcHost` go: what they gave is in `Engine` or in the shell's own state.
- **The last picture of a window that went.** However a window goes (null buffer, destroyed, client gone), the engine first copies what is drawn of it and its subsurfaces to surface ids of its own (`state/leaving.rs`) and points the scene's nodes there, inert to input. A look that fades windows out draws those; one that does not takes the nodes away at its next draw. Once the nodes are gone, so are the copies, their buffers and textures (GLES and Vulkan), at the latest after 10 s when no frame comes. Under a lock nothing is kept.
- **Fullscreen in and out.** The desktop says at once what is fullscreen, and `Shown::Covered` for what that covers. Input follows this at once; the scene keeps the final place of a window on its way there for hits (`SceneGraph::set_hit_place`). The look fades covered windows and titles out in 120 ms from the start of the motion, below the fullscreen window, which is drawn above everything it covers. The panels stay until it is in its place (`Look::panels`). A window that opens fullscreen fades in over what it covers, so that goes only when the window is drawn whole. On the way out all of it is there again from the first frame if the window was opaque and hid it, and fades in as quickly if not. A fade that turns round goes on from its present opacity. `Plan.panels_under` holds the height and opacity of the panels meanwhile; `Plan.hidden_panels` names the output only at rest, so scanout and `adaptive_sync fullscreen` start then. Through a translucent window the panels fade out in 120 ms once the window is there. Windows 3.1 has no motion: all of it changes in one frame.
- **Plan**, besides the sketch: `WindowPlan.serial` (the shell bumps it to send a configure at an unchanged size, as the i3 WM does today), `Plan.hidden_panels` (outputs that a fullscreen window fills at rest: their `bottom` and `top` layers hide, and `adaptive_sync fullscreen` varies the refresh rate), `Plan.layer_materials` (materials by layer namespace, was `wm.layer_effects`). At settle the engine compares the plan with what it last sent and sends configures, fullscreen states and keyboard focus.
- **Handled.** Keys, buttons, axis and a gesture's begin go to the shell first; `Handled::Yes` keeps them from the client. The engine pairs releases with presses and a gesture's updates and end with its begin. A gesture may also be answered `Handled::Pending` at its begin and updates (M3b: the overview and strip swipes decide after 12 px): the engine holds those phases back, drops them if the shell then takes the gesture, and replays them to the client in order if it does not. An end is never pending, and a held gesture cancelled by a lock or VT switch never reaches the client. `bindgesture` still claims at the begin, as in sway. Phase B step 7 implements the hold in the engine (M3b's `GestureOwner::Held` in `input_protocols.rs`).

**Events added to `poise_shell::Event`:** `Key { key, readings, pressed, time_ms, inhibited }`, `PointerMotion { at, hit, time_ms }`, `PointerButton { button, pressed, hit, modifiers, time_ms }`, `PointerAxis { axis, hit }`, `Gesture(Gesture)` (M3b's types, `poise_shell::gesture`), `Switch { switch, on }`, `DeviceAdded` / `DeviceRemoved`, `Timer(token)`, `Frame { output }`, `LockChanged`, `LockedBinding { binding, pressed }`, and a `surface` change in `WindowChanged` (the looks bind a window's surface from it, so `bind_surface` leaves the backend). `hit` is a `HitTarget`: `Window(WindowId)`, `Layer` or `Shell(u64)`, from the one hit test per motion (`PoiseState::pointer_hit`, which step 8 adds: 7b dropped its cache). The key reading types (`KeyId`, `KeyReadings`, `KeyReading`, `Modifiers`) move to `poise-shell`; `poise-input` and `poise-shell-i3` re-export them.

**Effects** (`poise_shell::Effect`; they replace `ShellAction` for what crosses to the engine):

| Effect | Engine does |
| --- | --- |
| `Redraw` | requests a frame; only this leads to `draw` |
| `Close(window)` | `xdg_toplevel.close` and a ping |
| `Spawn(cmd)` | starts it with the session's environment |
| `SwitchVt(n)`, `Quit` | as named |
| `Configure(EngineConfig)` | applies engine settings (a reload); replaces `ApplyInput` and `ReloadOutputs` |
| `OutputDirectives { target, directives }` | a runtime `output` command |
| `Wallpaper(..)`, `DamageAll` | as named |
| `WarpPointer(Absolute or Relative)` | moves the pointer |
| `OutputPower { output, on }` | DPMS |
| `CapturePointer`, `ReleasePointer` | the shell gets every motion (at most one per frame) until it releases or the last button goes up; interactive move and resize become the shell's |
| `Timer { token, after_ms }` | sends `Event::Timer(token)` |
| `ToggleShortcutsInhibitor` | suspends or resumes the focused surface's inhibitor |
| `CursorShape(..)` | the cursor over the shell's parts |

Focus is not an effect: it is `Plan.focus`, applied at settle. WM commands and AI notices stay inside the shell, because the WM and the AI clients are the shell's.

**Lock (hard rule).** While the session is locked (or a lock is being confirmed), no `Key` event reaches the shell, so a password cannot reach the shell or an agent. Pointer events on the lock surface do not reach it either, and a claimed gesture ends with `End { cancelled: true }` when the lock comes. The engine matches the locked bindings itself: `EngineConfig.locked_bindings` (key reading, release, repeat), which the shell builds from its config (`bindsym --locked`, `bindswitch --locked`), and it sends only `Event::LockedBinding { binding, pressed }`. Ctrl+Alt+F*n* switches the VT in the engine. While locked the engine acts only on timers, output power, VT switches and a spawn caused by a locked binding. On unlock it calls `draw` once.

**Engine config** (`poise_shell::EngineConfig`): outputs (`OutputConfig`), input (`InputConfig`: pointer, touchpad, inhibitor policy, xcursor theme), XWayland mode, locked bindings. The data types move from `poise-config` to `poise-shell`, and `poise-config` re-exports them (step 1's trick). `PoiseConfig::engine_config()` builds it; the shell hands it over at start and through `Effect::Configure` on reload. `focus_follows_mouse` and `focus_on_window_activation` are shell policy: the shell decides on `PointerMotion` and `Request::Activate`.

**Hit tags** (`poise-scene`): `SceneNode.hit: HitTag`, carried into `ResolvedNode`. `Auto` (the default) is today's rule by kind: surface, cross-fade, clone and layer nodes are client content, everything else is inert. `Client`, `Shell(u64)` and `Inert` override it: a window drawn in an overview is `Shell(n)`, so the client gets no click, and a ghost is `Inert`. `poise_input::hit_test_scene` is still the one walk over the paint order; `SceneHit::Tab` becomes `SceneHit::Shell { node_id, tag, local }`, and the FX look decodes its tab-slot tags itself.

**Configure tracker into the engine (first sketch; 7c's transactions replace it, see phase B step 5).** `poise_wm::ConfigureTracker` becomes engine state:
`send(window, size, states, change: ChangeId) -> serial` where a configure really goes out (at settle, from the plan; `change` names the layout change it belongs to), `ack(window, serial)` on `ack_configure`, `commit(window)` when a buffer arrives (it settles every pending serial up to the acked one; 7b keeps calling today's `ack_commit` under that name), `frozen(window, now)` (was `should_hold_snapshot`), `expire(now) -> Vec<WindowId>` (the 200 ms timeout), and `settled(change) -> bool` for 7c's full settle: every window of one change has acked and committed. The WM stops issuing serials. Agreed with 7b, which batches acks without reshaping the tracker.

**The fixture shell** (`poise-shell-float`, below the line, no `poise-wm`, `poise-desktop` or look): a floating WM with cascade placement, click to focus and raise, a title bar that drags, a close box, `Super+Return` spawn, `Super+Q` close, `Super+Shift+E` quit, and `Alt+Tab` to cycle. Its look draws a background, title bars, close boxes, a one-pixel border and the window. Snapshot and restore are JSON. `poise --shell float` runs it. It proves the v0.8 exit criterion: a second shell runs on the engine.

**Edges.** `backend -> poise-wm`, `backend -> poise-config` and `backend -> poise-shell-i3` go; `dev/crate-deps-allowlist.txt` ends empty.

### Phase A (on the branch, head 26c9c88 and the doc commit after it)

- `poise-shell`: `shell.rs` (`Shell`, `Engine` with default methods, `NoShell`, `Effect`, `Effects`, `Handled`, `Drawn`, `PointerWarp`, `CursorShape`, `LayerSurfaceInfo`, `RgbaImage`), `input.rs` (`Modifiers`, `KeyReading`, `KeyReadings`, `KeyId`, `KeySource`, `HitTarget`, `Axis`, `Switch`), `config.rs` (`EngineConfig`, `LockedBinding`, `merged_output_config`, and the output, input and XWayland types moved from `poise-config`), `gesture.rs` (M3b's file, byte for byte), the new `Event` variants, `Plan.hidden_panels`, `Plan.layer_materials`, `WindowPlan.serial`.
- `poise-config` re-exports the moved types; `PoiseConfig::engine_config()`. `poise-input` re-exports `Modifiers`, `KeyReading`, `ShortcutsInhibitorPolicy`.
- `poise-scene`: `HitTag` on `SceneNode` and `ResolvedNode`. `poise-input`: `SceneHit::Shell`, tags honoured in `hit_test_scene`.
- `poise-shell-i3`: `ShellI3::engine_config()` with the locked bindings of every mode (`bindings::locked_bindings`, index map in `locked_binding_index`), rebuilt on reload. `WmState::event` ignores the input events (`_ => Vec::new()`). A `SceneHit::Shell` in the normal mode is consumed.
- `poise-shell-float`: the fixture shell and its look, 6 unit tests against a fake `Engine` (`src/tests.rs`).

### What landed (phase B)

The engine (`poise-backend`) knows only contract 1: it depends on `poise-shell`, `poise-types`, `poise-scene`, `poise-input`, `poise-render` and `poise-host`, and `dev/crate-deps-allowlist.txt` is empty. `poise-wm`, `poise-config` and `poise-shell-i3` are dev-dependencies for the backend's own tests. The defaults do not change: the i3 shell, manual tiling and the FX look. `poise-shell-float` is opt-in only: `poise --shell float`, the harness and tests; no config default, no session change, nothing in the flake's default.

**The call.** `PoiseState::call_shell(f)` syncs the seat into `World`, takes the shell out (`with_shell`: `NoShell` in its place), runs `f(shell, engine, fx)`, then `finish_shell_call`: when `fx` is not empty, one 7c transaction around `refresh_plan`, the scales, `run_effects` (in order; an effect that gives the shell an event appends that call's effects) and `apply_plan`, then the draw (or `scene_sync_pending` inside a forming build). A call that asks for nothing changes nothing the engine shows. `after_shell_call` runs what needs the shell back in its box: pointer warps and lid triggers. `Engine::settle(shell, fx)` runs the finish early for a handler that reads its result back (an IPC reply, a capture); it does nothing inside the keyboard's filter, where the effects wait in `keys.pending_fx` until the filter returns.

**The trait as it landed.** `start` (the i3 shell records the AI timeline and returns its `exec` lines as `Spawn`, which the engine keeps until `run_startup_commands`), `event`, `plan(world, now)`, `draw(frame, scene)`, `drawn(scene, now)`, `anchor`, `retained_buffers`, `overrides`, `preview_open(world, window, fullscreen, now)` (the first configure of a toplevel that has not mapped, worked out on copies), `poll`, `snapshot`, `restore`. `Engine`: `world`, `scene`, `now_ms`, `window_surface`, `held`, `refuse_while_locked`, `capture_window`, `window_buffer_sizes`, `layer_surfaces`, `inject`, `settle`, `fd_watch`, `keyboard_layouts`, `ipc_relayed`.

**Events beyond the sketch:** `WindowReturned` (live switch: a window of the last session came back; a shell that lost it opens it), `Restored` (the apps are back: what did not come back goes, the look animates again, the next pointer motion moves no focus), `OutputPowered` (the hardware took or refused a power change), `LayerOpened` / `LayerClosed`, `ContentChanged(windows)` (before each `poll`, for agents that wait for a visual change), `Presented { frame_us, direct_scanout }` (telemetry), `EngineReply`. `Request::Focus` (foreign-toplevel activate). `Key` carries `inhibitor` and `held`; `LockedBinding` carries `held`. `World` gained `names_rev`, `Seat.layer_focus`, `OutputInfo.usable` (what layer surfaces leave; the engine arranges them, the WM takes it from `OutputChanged`) and `WindowChanges.modal` (the WM floats a focused modal dialog).

**Effects beyond the sketch:** `ReloadOutputs`, `DismissPopups`, `EngineCommand(String)`. `Configure` applies the input settings when they changed, and the 7c hold (`EngineConfig.settle_hold_ms`, `None` for `HOLD_MS`).

**7c through the plan.** `Plan.dragging` says a pointer drags a window; the engine passes it to `Transactions::set_dragging` before `finish`, so a drag is continuous whichever shell runs it (both set it from their drag). A tiled border drag added later sets it the same way.

**The shell's sockets.** ShellI3 binds Sway IPC and the agents' socket in `start` (`ShellI3::bind_sockets`) and registers them with `Engine::fd_watch` (an `FdWatcher`: level-triggered calloop sources that only wake the loop). The loop calls `poll` after the Wayland dispatch and again after the backend's `post_dispatch`; `poll` answers requests, broadcasts WM events and serves the agents (`poll_ai_ipc` on a `ShellCall`, which implements `AiEngine` and `IpcHost`). An engine command (any other `poise_*`: `poise_tick`, captures, `poise_key`, inspections) is `Effect::EngineCommand`: the client waits (`IpcServer::park`), the engine answers after the call with the shell back in place (`answer_engine_commands`, through the backend hook so the GLES capture and the DRM debug snapshot stay lazy) and sends `Event::EngineReply`; a command the engine does not know goes to the WM then. The engine's replies no longer carry the shell's fields: the shell adds `mode` (and `layer_effects` to `poise_inspect_glass`); `poise_inspect_overview` and the debug dump's tree are the shell's own. An agent's wait deadline is an `Effect::Timer`. `lock_fade` (swayfx's) is an engine command too. Under `poise-host` with `relays_ipc` the engine starts the shell once the host's welcome is in, the shell listens at `poise_shell::ipc_relay_socket(SWAYSOCK)` (`Engine::ipc_relayed`), and the engine then sends the host `FromPoise::IpcSocket`; `SWAYSOCK` in the environment stays the host's path.

**Live switch.** The host's snapshot keeps its JSON shape: the engine's keys (`windows`, `next_window_id`, `xkb_layout`, `pointer`, `outputs_off`) beside the shell's (`Shell::snapshot`, a JSON object: `wm` and `layer_effects` for the i3 shell, `float` for the fixture), so a switch to and from an older Poise keeps the session. The snapshot format the host matches is `EngineConfig.snapshot_format` (`poise_wm::SESSION_FORMAT` for the i3 shell). `restore` runs when Poise joins the host, before the windows return.

**Lock.** Behind the lock no `Key` event reaches the shell: the engine matches `EngineConfig.locked_bindings` (which now also has the VT switches) and sends `LockedBinding`. `keys_to_shell` and `locked_bindings_matched` in the engine's part of the debug dump, and `counters::SHELL_KEYS`, let tests check it (`session_lock.rs`, `shell_float.rs`).

**Behaviour that changed on purpose:** a press the shell takes does not give a layer surface the keyboard; a release goes to the client that got its press; locked bindings in other modes are matched by the engine first; the stand-in output (`headless-0`) is the engine's; while the shell holds the pointer, axis events do not reach clients; one configure per window per call; reload's wallpaper fallback uses the first output of `World`; a window whose place the restored session lost keeps its id.

**Tests:** `crates/poise-harness/tests/shell_float.rs` (open, focus, `Alt+Tab`, `Super+Q`, a title drag, the lock with zero keys to the shell, a live switch keeps the window's place); `session_lock.rs::behind_the_lock_the_shell_gets_no_key_and_locked_bindings_run`.


## M3b: the live overview, and what comes next must know

The overview is the shell changing `view` on placements before the look runs, as contract 2 says. Real touchpad swipes drive it, with begin, update and end.

- **Gestures in contract 1.** `poise_shell::Gesture { kind, phase, time_ms }` (`crates/poise-shell/src/gesture.rs`), with `GesturePhase::Begin { fingers }`, `Update { delta, scale, rotation }` and `End { cancelled }`. The engine hands every phase to the shell (`ShellI3::gesture`), which returns a `GestureRoute { forward, pending, binding, actions }`. Taken at its begin, a gesture is the shell's and no client sees it; forwarded at its begin, it is the client's (`zwp_pointer_gestures_v1`) without asking again. `pending` means the shell has not decided: the engine holds the phase back (`GestureOwner::Held`). The first answer that is not pending decides: taken, the held phases are dropped; forwarded, the engine replays the begin and the held updates to the client under the pointer, in order, then the current phase, so no swipe is lost. An end while pending is always decided. The engine ends a taken or held gesture with `End { cancelled: true }` when the session locks or the VT is switched away (`cancel_shell_gesture`); a held one never reaches the client. The shell gets nothing while locked. Step 8 adopts this as `Event::Gesture(Gesture)`, with a third answer besides `Handled::Yes` and `No` for pending (agreed with that thread); the actions become effects.
- **Routing is the shell's** (`crates/poise-shell-i3/src/gesture.rs`). The `GestureTracker` and `bindgesture` matching moved from the backend into `ShellI3`. In order: a `bindgesture` binding that accepts the kind and the finger count takes the gesture at its begin and fires at its end, as in sway, so it wins over everything below. A swipe with `overview_swipe_fingers` fingers (`poise_overview_gesture 2..5|off`, four by default) is the shell's; so is one with `strip_swipe_fingers` (`poise_strip_gesture 2..5|off`, three by default) while the focused workspace's engine scrolls a strip. Anything else goes to the client. For those swipes the shell answers the begin with `pending` and decides at the first updates, after 12 px of travel: with the overview's fingers, vertical is the overview and horizontal switches workspace (while the overview is up, horizontal is let go); with the strip's, horizontal scrolls the strip and vertical is let go. A swipe let go, or one that ends before 12 px, reaches the client whole.
- **Workspace swipes** (`crates/poise-shell-i3/src/swipe.rs`). The shown workspace of the focused output follows the fingers sideways, with its neighbours in sway's order (`prev_on_output`, `next_on_output`, without going round) beside it, live: the shell sets `Space.view` of their spaces (`Follow`), cut to the output. Past the first or last workspace the fingers pull a rubber band (`poise_math::rubber_band_clamp`). On release the speed decides, as for the overview: the workspace nearest to `shift + speed * 0.2 s` is switched to with one ordinary `workspace` command, and every space settles from the fingers' speed (`Settle`). The shell keeps its views until the look has those spaces at rest (`SceneReconciler::space_settled`), and the loop keeps drawing until then (`ShellI3::swipe_active`), so nothing jumps when the WM's desktop takes over.
- **Strip swipes.** Each update is `ScrollCommand::By(-dx)` to the WM, as `poise_layout scroll <px>` is; the strip follows 1:1 with a rubber band past its ends (the engine keeps the fingers' raw position, `ScrollingLayout::drag`). The release sends the new `ScrollCommand::Fling(speed)` (`poise_layout scroll end <px/s>`): the strip settles on the column nearest to where the speed would carry it, `viewport + speed / 5.5`, the stop of `ScrollInertia`'s friction.
- **Overview state.** `OverviewMode` (`crates/poise-shell-i3/src/overview.rs`) is a composition mode: `progress` (0 closed, 1 open) and `motion`. While the fingers hold it, `progress` is the start plus the upward travel over 300 px and `motion` is `Follow`; the look turns that into jumps that the scene measures. On release the shell measures the fingers' speed over the last 100 ms (none when held still for 50 ms) and opens when `progress + speed * 0.2 s` is at least one half; `progress` becomes 1 or 0 and `motion` `Settle`, so the windows keep the fingers' speed into their place (Motion and velocity). A cancelled swipe goes back to where it began. Closing removes the mode; the placements lose their view and the look settles them back. The key binding (`Super+Tab`, the `overview` command) opens it settled and closes it.
- **Layout.** `overview::apply` copies the WM's desktop and sets `Placement.view` of every window that is on screen, or would be when its strip scrolls to it, of the spaces shown on an output: a grid per output with a 48 px margin, the column count that shows the windows largest, cells in reading order of the windows as they were, never larger than a window is. The view is computed inside the window's space, so a scrolled strip's view is undone (its off-screen columns come into the grid). The shell keeps the copy (`ShownDesktop`) and gives the look its own build count, so the look runs only when the WM's desktop or the overview's `key()` changes. Nothing the engine reads changes: `outer`, `content`, the plan and Sway IPC stay the WM's, so no client is configured or told a new scale while the overview is up (`crates/poise-harness/tests/overview.rs`). Both looks already applied `Placement.view` (FX as a view node above the window group, which the open scale composes with; 3.1 as a transform), so "What M3a must know" is done.
- **Input.** Keys go to the mode: arrows and `hjkl` and Tab step through the grid, Return picks, Escape or the binding closes. Pointer motion highlights the window under it (an accent and a halo on that placement's style). A press goes to the shell before every part of the look and the floating modifier (`ShellI3::pointer_button`): the left button on a window focuses it and closes the overview, elsewhere it closes it. The shell captures the press, so no client gets a button. Hits go through `overview_hit`, the one function that step 8 turns into `HitTag::Shell(n)`.
- **Popups.** Popups that hold a grab are dismissed when the overview opens (`ShellAction::DismissPopups`), as a click outside them would. A popup that opens in the overview follows its parent's world transform, as before.
- **Looks.** FX animates: Follow jumps and is measured, Settle springs. The Windows 3.1 look jumps straight into the grid and back; it has no motion.

Limits, on purpose for this cut: pinch has no use yet (a `bindgesture` can still bind it). A client gets a swipe the shell let go up to 12 px late, all at once. Windows behind a tab or covered by something fullscreen get no tile, and the titles of a tabbed or stacked group are hidden while the overview is up, because they cannot follow single windows. Windows of hidden workspaces and the scratchpad are not shown. The overview is not in the live-switch snapshot: after a switch it is closed. The overview uses no z-order of its own; tiles never overlap once open, and in flight the WM's stacking holds.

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
