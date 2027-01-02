# Layout engine

This page explains how Poise decides where windows are, how a key or a drag changes that, and how windows
get to their new places. Read it before you add a layout, change what a command does to one, or touch
dragging. For how to use the layouts, see [LAYOUTS.md](../LAYOUTS.md).

- [1. Place](#1-place)
- [2. Put](#2-put)
- [3. Follow](#3-follow)
- [4. Title bars](#4-title-bars)
- [Laws](#laws)
- [To add a layout](#to-add-a-layout)

Every feature that moves a window goes through the same three steps:

```mermaid
flowchart LR
    in[Key, drag, script] --> put["<b>Put</b><br/>one edit"]
    put --> state[State]
    state --> place["<b>Place</b><br/>a pure function"]
    place --> goals[Goals]
    goals --> follow["<b>Follow</b><br/>a function of time"]
    follow --> scene[Scene]
```

**Put** changes the state, **place** turns the state into rectangles, and **follow** moves what is drawn
towards them. No step knows how the others work. A layout never animates, an animation never reads the
tree, and a key and a drag that mean the same thing are the same edit. A mode such as
the overview therefore adds an input and another view, and needs no second copy of the rules.

## 1. Place

Where a window is follows from the state alone:

1. The **layout** gives each window a rectangle in the workspace's own coordinates.
2. A **camera** maps the workspace to the screen. A swipe, the switcher and the overview are other
   cameras over the same workspace.
3. The **hand** overrides both: a window that the pointer carries is where the pointer has it.

The same state gives the same places, whatever led to it, so undo and the live switch need only the state.

### Tree and flat layouts

Each workspace has a layout (`Workspace::layout_engine`): sway's manual tree, or a *flat* layout with an
order of its own. The flat ones are master-stack, dwindle and the scrolling strip. A flat layout is plain
data and eight methods (`crates/poise-wm/src/layout.rs`):

```rust
trait Layout {
    fn place(&self, v: &View) -> Placed;
    fn order(&self) -> Vec<WindowId>;
    fn put(&mut self, v: &View, what: &[WindowId], to: Spot) -> Put;
    fn remove(&mut self, v: &View, gone: &[WindowId]);
    fn resize(&mut self, v: &View, id: WindowId, edge: ResizeEdge, px: f32) -> Put;
    fn even(&mut self, v: &View, id: WindowId, edge: ResizeEdge) -> Put;
    fn settle(&mut self, v: &View);
    fn say(&mut self, v: &View, word: &EngineCommand) -> Result<Outcome, Unsaid>;
}
```

| Method | Answers |
| --- | --- |
| `place` | Where everything is: a rectangle and a zoom for each window, how far a strip is scrolled, which edges can be dragged, at which sides a window can be dropped, where the next one opens |
| `order` | The windows, first to last |
| `put` | Puts windows at a `Spot`: `New`, `Beside` or `Instead` of another, `Entering` from a side, one step `Toward` a side. Returns `Done`, `Same`, `Edge`, or `Refused` with the reason |
| `remove` | These windows went |
| `resize`, `even` | Moves an edge by pixels, or gives both sides the same length |
| `settle` | The focus, the area, the gaps or the pin may have changed: a strip scrolls to the focused column, dwindle turns with the screen |
| `say` | The layout's own words, `poise_layout ...` |

None has a default, so a new layout has to answer each question. What a layout sees is its `View`: the
windows and how recently each had the focus, the area, the gap, and whether the pointer holds an edge. It
knows no screen, no container, no overview and no animation, and `dev/check-crate-deps.py` checks which
types these files use.

### What all flat layouts share

Much follows from the rectangles, and is worked out once in `crates/poise-wm/src/layout/questions.rs`:

- `focus <direction>` goes to the nearest window across that edge, and of several to the one used last.
  Past the edge of the workspace it goes to the next screen, to the window nearest to that side.
- `focus next|prev` follows `order`, and wraps around unless `focus_wrapping` is `no`.
- `move <direction>` trades places with the window that `focus` would pick. That window then counts as the
  one used last before the moved one, so the step back finds it again.
- A dragged tile goes beside or in the place of the tile under the pointer. The preview runs the same
  `put` on a copy, so it shows the result itself and not a guess.

### Above all layouts

`crates/poise-wm/src/arrangement.rs` is the only place that knows whether a workspace has the tree or a
flat layout. Everything else asks it. It keeps these rules:

- **The tree records which windows there are, and their groups.** On a flat workspace they are still leaves
  of the tree, so IPC, marks, criteria, `kill` and focus history work the same. The flat layout has their
  order. Tests and debug builds check that both have the same windows.
- **A command changes only what is seen.** `check_shown` asks whether the container that would change shows its
  tree, and `split` and `layout` ask it before they touch anything. So they work in a floating or fullscreen
  group on any workspace, and fail with `CommandError::NotShown` among the tiles of a flat one, which a
  panel hears as [news](../PANELS.md#news_event). What works on
  two tiles of a flat workspace, such as `swap` or `move container to mark`, changes its layout and not the
  tree. Only windows that open, close, or come from elsewhere change a tree that is not seen.
- **`focus parent` and `focus child`** skip containers with the same windows as the selection, since only the
  windows of a group are seen in a flat layout.
- **A group** (`focus parent`) moves as one where its windows lie together. Otherwise the command fails and
  says so. A flat layout gives each member of a tabbed group a place of its own.
- **Fullscreen.** Inside a fullscreen container, keys follow the tree in it, and nothing is reordered below
  it.
- **Floating windows** are in no layout.

Each layout keeps its own state on the workspace (`Workspace::engine_state`), so switching to another one
and back restores the sizes. A layout used for the first time starts with the order that the last one
showed.

### Strip coordinates

The scrolling strip can be much wider than its screen. Its rectangles are in strip coordinates, and the
viewport is a separate value.

- Scrolling changes no rectangle and sends no configure. A window that only shifts when a column opens
  beside it gets no configure either, because a configure carries a size and not a place.
- The viewport reaches the look as `Space.view.offset`, and the space is clipped to its output
  (`Space.clip`). The clip sits on a still parent, since one on the space itself would move with the
  viewport. Nothing of a hidden column is drawn or hit on a neighbouring screen.
- Columns out of sight stay in `Desktop.items` with their real rectangles, so the engine can derive output
  enter and frame callbacks from where a window is drawn.
- Floating and fullscreen windows of a strip workspace are in a second, still space on the same output. It
  has the workspace's transform but not its viewport.
- `scroll <px>` holds the viewport, and `scroll end` lets go. Held, the space has the motion `Follow`; let
  go, it settles on the nearest column with `Settle`. A swipe ends with a speed, and the strip goes to the
  column that this speed would reach.
- Sway IPC reports layout rectangles, not positions on the screen, so that a client reads the same geometry
  that `resize set` takes.

### Zoom and scale

A zoomed window keeps its frame. Its app is told a size of place divided by zoom, and draws at the scale it
is shown at. `poise_window_zoom` belongs to the window and overrides the zoom that a master-stack gives its
stack. `poise_window_scale` is different: the window is shown smaller or larger than its place
(`WindowMeta::view_scale`), and its app keeps its size.

### Floating desktop

`poise_engine floating` is a flag on the workspace (`Workspace::floats`), not a layout. Tiles stay in the
layout the workspace had, and new windows open above them.

A floating container knows why it floats. `FloatReason::Asked` means the user, a rule or a dialog, and it
floats wherever it goes. `FloatReason::Desktop` means only because of its workspace, so it becomes a tile on
a workspace with tiles.

**One way in.** Every window that comes to a workspace goes through `WmState::arrive`
(`crates/poise-wm/src/tree_ops/arrival.rs`): by key, by command, by rule, from the scratchpad, in the hand or
by undo. `place_for` decides whether it is a tile or floats, from the window and the workspace alone. How it
came (`Way`) says only where it lands: a direction means the side where it comes in, a point means the place
below it, and a name means after the tiles or a step beside what floats. The answer is a `Drop`, and `put_at`
carries it out. The preview of a drag is the answer for where the pointer is now. What is on a workspace
already stays the tile or the floating window that it is.

The functions that put a window in the list of what floats, or at the top of the tree, are private to that
module, so a new way of moving cannot pass it by. Law 12 in `layout_laws.rs` compares the ways.
`swap` is no arrival: two windows trade places, and with them what they are.

While the pointer holds a window over a workspace where it will be a tile, it floats all the same
(`is_in_hand`). `finish_changes` makes a tile of it once nothing holds it.

A floating window's size is that of its content (`Container::floating_rect`). Border and title bar go around
it (`crates/poise-wm/src/frames.rs`), so the content keeps its size and place when a title bar comes or goes.
At the top of the screen the window moves down to make room.

## 2. Put

A key gives a direction, and a drag gives a point. Both end as one edit of the state, carried out as one
step to undo. What a drop does is a `Drop` (`crates/poise-wm/src/tiled_drop.rs`):

```rust
enum Drop {
    Tile { ws: WorkspaceId, at: Spot },              // a spot among the tiles
    Tree { container: NodeId, side: Direction },     // a side of a container in sway's tree
    NewWorkspace(OutputId),
    After(NodeId),                                   // right after a container
    Into(NodeId),                                    // at the end of a container
    Float { ws: WorkspaceId, at: Point },            // the corner of its frame
}
```

A drop in the overview is the same `Drop` as one on the desktop.

The pointer and the touchpad each have [one owner at a time](ENGINE_AND_SHELL.md#who-has-the-pointer). One
function ends what the pointer holds, with a `match` that has no wildcard, so a new kind of hold does not
compile until somebody has decided how each interruption ends it.

### Dragging a tile

`floating_modifier` and the left button pick a tile up once the pointer has gone 4 px. A tab, or a title bar
that the look draws on a tile, needs no modifier. Let go before that, or where nothing changes, and the press
counts as a click. The window follows as a small live copy, its old place becomes a dark well, and a preview
shows the place it would get.

The zones are sway's: the outer 30 % of a tile means beside it, the centre means trade places, and the 30 px
along the edge of a split mean beside the whole split. Three things differ from sway. A gap belongs to the
nearest tile, the edge of a container counts only where the tile lies at it, and a window can go to all four
sides of a tabbed or stacked container.

- **The client is told nothing** between the press and the drop: no configure, no focus, no button. Then each
  window whose size changed gets it at once.
- **A step writes the view of one window.** It runs no layout and makes no new desktop. Only a new target
  makes a new preview, and once that rests the look does not run until the next target.
- **Content is never stretched,** also between the drop and the client's answer.
- **The look draws what the desktop says:** `Placement.view` and `Placement.carried` for the copy, and the
  previews `Well`, `Drop` and `DropTitle`.

**A window that an app drags,** such as a tab out of a browser, is the same drag with another start:
[`Request::Carry`](ENGINE_AND_SHELL.md#a-drag-of-an-app-that-has-a-window) instead of a press. It has no old
place, so there is no well. It floats in the hand, outside the layout and without the focus (`is_in_hand`).
`finish_changes` makes a tile of it once the hand is empty, whatever emptied it, so no end of a drag can leave
it in between. Landing is no step to undo.

| Part | Code |
| --- | --- |
| From a point to a target, and where that puts the window | `poise-wm/src/tiled_drop.rs` |
| What the pointer carries | `poise-wm/src/tiled_drag.rs` |
| The drop as a command, `WmCommand::DropWindow` | `poise-wm/src/exec/drop.rs` |
| Button and motion | `poise-shell-i3/src/carry.rs` |
| Escape, lock, a swipe, the overview | `poise-shell-i3/src/hold.rs` |
| The copy: its offset follows, its scale is a spring | `SceneGraph::carry_frame`, `SceneReconciler::move_held_window` |
| Well and preview | `poise-look-edge/src/edge/panels.rs` |

### Dragging an edge

Every layout reports its movable edges (`Placed::edges`), and its `resize` moves them. The edge is under the
pointer in every frame, with no spring, and stops where a tile would get smaller than 100x60. Each move is
worked out from where the pointer is, never from how far it went, so rounding does not add up. On a strip
the edge changes the column to its left, and the strip stands still until it is let go. The edges inside a
split floating container cannot be dragged. The code is `poise-wm/src/seams.rs` and
`poise-shell-i3/src/seam_drag.rs`.

### Snapping

While dropping a floating window would snap it, `Desktop.previews` holds a preview with the target rectangle,
and the look draws it. Edges shared with another output have no zone. The code is `poise-wm/src/snap.rs`.

## 3. Follow

What is drawn moves towards its goal on [a formula of time](ENGINE_AND_SHELL.md#motion-and-velocity). For
each window three things move apart from each other:

| Part of a window | What it holds | Starts |
| --- | --- | --- |
| Geometry | Outer rectangle, scale, title height, border, corners, and the workspace's scroll | Together, when [the settle rule](ENGINE_AND_SHELL.md#the-settle-rule) lets go |
| Emphasis | Colour, dimming, shadow | At once |
| Content | From the old picture to the new one | When the new picture is there |

A change of role, such as from tile to floating or from one layout to another, is only another set of goals.
There is no code for any single transition, so there is none to forget when a layout is added.

## 4. Title bars

Three facts decide whether a window has a title bar: what its app asked for, what the user's rule says, and
the window's role.

| The app | Poise answers | Tile | Floating | Fullscreen |
| --- | --- | --- | --- | --- |
| Asks for a bar from the server, or leaves it open; X11 | server | No bar | Poise's bar | None |
| Asks to draw its own | client | Its own | Its own | None |
| Never asks (GNOME apps) | – | Its own | Its own | None |

- The answer depends only on what was asked, never on the window's place, so nothing changes under a running
  app.
- `border normal`, or no rule, gives the table above. `border pixel` gives a border and no bar, and
  `border none` gives neither. `default_floating_border` does the same for floating windows.
- In a group, the tabs take the place of the bars. The look `retro` also draws title bars on tiles, but not
  over an app's own.
- An app may draw no bar at all, so every floating window can be moved, resized and closed without one.
- Maximising fills the work area and keeps the bar. An app or a taskbar minimises a
  floating window into the scratchpad.
- When a bar appears the content stays where it is and the frame grows upwards, inside the work area.

## Laws

Tests run random sequences of commands, keys and pointer moves on random desktops and check that these hold.
Every layout in `ALL_LAYOUTS` is included.

1. The layout has exactly the workspace's tiles.
2. The preview of a drop is the place the window gets.
3. A drop does the same from the desktop and from the overview, for a point that both accept.
4. After a move over the edge of a screen, the window is at the near edge of the next one, and moving the
   focus back and forth finds it again.
5. In a flat layout a step and the step back restore the order, if no edge was met.
6. The middle of a window that is drawn, uncovered and not cut hits that window.
7. Cancelling brings everything back. Undo brings the layout back, if no window opened and no screen changed
   since.
8. Nothing drawn ever jumps. From rest, in its own layer, every edge goes straight to its goal.
9. The pointer never holds something that is gone. A resize is one step to undo.
10. The same script gives the same scene, and the same goals at the same times give the same places at any
    frame rate, as long as no frame takes more than 50 ms.
11. A command that a flat layout refuses leaves everything equal, and makes no step to undo. Back in the manual
    tree, every window is where it was left.
12. Whether a window is a tile or floats after it came to a workspace depends on the window and on the
    workspace, and not on how it came.

| Laws | Test |
| --- | --- |
| 1, 4, 5, 7, 11, 12 | `poise-wm/tests/layout_laws.rs` |
| 2 | `poise-wm/tests/tiled_drag.rs` |
| 3, 6, 9 | `poise-shell-i3/src/laws.rs` |
| 8, 10 | `poise-look-edge/tests/follow.rs`; with the overview and swipes: `poise-shell-i3/tests/motion.rs` |

`PROPTEST_CASES` makes the runs longer. With real clients, `poise-harness/tests/tiled_drag.rs` and
`poise-harness/tests/seam_drag.rs` check the drags.

Known edges of these rules:

- When a screen leaves the overview because a window on it goes fullscreen, the other windows there jump to
  their places.
- A workspace that changes its screen in the middle of a swipe jumps, because a swipe keeps the workspaces it
  began with.
- A command given while an edge is being dragged shares one undo step with the drag.
- An app that destroys its decoration object while it runs is treated as it was before.

## To add a layout

1. Write a file or a folder in `crates/poise-wm/src/layout/` that implements `Layout`.
2. In `layout.rs`, add a `LayoutEngineKind` with its words and a field in `EngineState`, and put the kind in
   `ALL_LAYOUTS`.
3. Add its own `poise_layout` words, if it has any, in `layout/words.rs` and in
   `crates/poise-wm/src/command/parse.rs`.
4. Describe it in [LAYOUTS.md](../LAYOUTS.md).

The compiler or a test asks for each of these, and `ALL_LAYOUTS` puts the layout into every law above.
Focus, move, drag, preview, undo and the live switch come with the trait.

An older Poise does not know a new layout's name. A live switch back to one keeps the apps but lays every
workspace out anew, unless those workspaces are set to `manual` first.
