# Dragging tiled windows with the mouse

Status: built on the branch `feat/tiled-drag`. The two smaller pieces of the look at the end are for
after 0.9.

## Use

Hold `floating_modifier` (Super by default) and press the left button on a tiled window. Move the
mouse, and the window comes along as a small copy. A preview shows exactly where it lands. Let go.

| Pointer over | What a drop does |
| --- | --- |
| The outer 30 % of a tile, on any side | The window goes to that side of it |
| The centre of a tile | The two windows change places, as in sway |
| A title of tabs or stacked windows | It goes in among them, next to that title |
| The 30 px along the edge of a split | It goes beside the whole split |
| An empty workspace, also on another output | It goes there |
| Its own place, a panel, or nothing | Nothing changes |

Escape gives the window back. So do a lock and a live switch. `poise_undo` takes a drop back in one
step.

## What the user sees

1. The window is a live copy at 0.55 of its size, held at the point where it was picked up. It has
   the shadow of what is carried, and the ring of the focus at its usual width.
2. Its old place is a dark well. The other tiles stay where they are for the whole drag.
3. The preview is glass, 24 % accent, with a 2 px accent line, as the snap preview has. It shows
   **the place the window gets**, worked out by doing the drop on a copy of the tree. That is half of
   the tile when the drop splits it, and a third of the row when the window becomes a third column.
4. At the drop the tree changes once, and the tiles move there with the usual springs. The copy grows
   into its place from where it is.

## Rules

- **The client is not told** from the press until the drop: no configure, no focus, no button. Then
  each window whose size changed gets it at once.
- **Content is never stretched**, also from the drop until the client answers
  (`never_stretch.rs`, `dragged_tiles_*`).
- **A step costs little.** It writes the view of one window: no layout and no new desktop. Only
  another target makes a new preview. The scenes `tiled_drag` and `tiled_drag_1000hz` of
  `just baseline` measure it beside `floating_drag`.
- A press without motion changes nothing.
- A look draws what the desktop says: `Placement.view` and `Placement.carried` for the copy, and the
  previews `Well`, `Drop` and `DropTitle`. `win31` draws outlines.

## Where it is

| Part | Code |
| --- | --- |
| Point to target, and where that puts the window | `poise-wm/src/tiled_drop.rs` |
| What the pointer carries | `poise-wm/src/tiled_drag.rs` |
| The drop, one command | `WmCommand::DropWindow`, `poise-wm/src/exec/drop.rs` |
| Button, motion, Escape, lock | `poise-shell-i3/src/tile_drag.rs` |
| The copy: its offset follows, its scale is a spring | `SceneGraph::carry_view`, `SceneReconciler::move_held_window` |
| Well and preview | `draw_edge_previews` in `poise-look-fx/src/edge.rs` |

Tests: `poise-wm/tests/tiled_drag.rs` (every point gives at most one target, a drop keeps every
window), `poise-harness/tests/tiled_drag.rs` (real clients), and those of the look. Pictures:
`a_tile_dragged_with_the_mouse` in `poise-harness/tests/edge_shot.rs`.

Beyond sway: a window can also go above or below a whole group of tabs, and the gaps belong to the
nearest tile. Not there: dropping on the title of a plain tile does not make tabs of the two.

## The two smaller pieces, after 0.9

**`client.*` at run time.** `client.focused` and the others are read from the config only. As a
command they are accepted and do nothing (`poise-wm/src/command.rs`, `WmCommand::Nop`). swaypplet
sends them when it turns light or dark, so the rings do not follow. Apply them to the title colours
that the look reads (`ReconcilerConfig::titles`; `Palette::of` makes edge's colours from it in each
pass), keep them over a live switch as `poise_look` is kept, and let a config reload put the
config's own back. Then correct the row in [LIVE_SWITCH.md](LIVE_SWITCH.md).

**Brighter borders from swaypplet.** That is the repository `swaypplet`, not this one:
`client_colors` in `crates/ui/src/theme/sway.rs` gives `client.focused` the accent's background
colour as its child_border, which is step 9. The look wants step 11, which stands out better as a
2 px ring. Only child_border changes. sway's own borders get it too, so show the owner both. It has
an effect in Poise only once the piece above is done.
