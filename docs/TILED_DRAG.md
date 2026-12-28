# Dragging tiled windows with the mouse

## Use

Hold `floating_modifier` (Super by default) and press the left button on a tiled window. Move the
mouse, and the window comes along as a small copy. A preview shows exactly where it lands. Let go.

A title needs no modifier: drag a tab, or the title bar that a tile has in the look `retro`. The press
gives the window the focus, and it comes along when the pointer is 4 px further. So it is in sway with
`tiling_drag`.

| Pointer over | What a drop does |
| --- | --- |
| The outer 30 % of a tile, on any side | The window goes to that side of it |
| The centre of a tile | The two windows change places, as in sway |
| A title of tabs or stacked windows | It goes in among them, next to that title |
| The 30 px along the edge of a split | It goes beside the whole split |
| An empty workspace, also on another output | It goes there |
| Its own place, a panel, or nothing | Nothing changes |

Escape gives the window back. So do a lock and a live switch. A swipe between workspaces and the
overview do not: the window stays in the hand, and lands on the workspace below it. `poise_undo` takes a drop back in one
step.

## What the user sees

1. The window is a live copy at 0.55 of its size, held at the point where it was picked up. It has
   the shadow of what is carried, and the ring of the focus at its usual width.
2. Its old place is a dark well. The other tiles stay where they are for the whole drag.
3. The preview is glass, 24 % accent, with a 2 px accent line, as the snap preview has. It shows
   **the place the window gets**, worked out by doing the drop on a copy. That is half of
   the tile when the drop splits it, and a third of the row when the window becomes a third column.
4. At the drop the layout changes once, and the tiles move there with the usual springs. The copy grows
   into its place from where it is.

## Rules

- **The client is not told** from the press until the drop: no configure, no focus, no button. Then
  each window whose size changed gets it at once.
- **Content is never stretched**, also from the drop until the client answers
  (`never_stretch.rs`, `dragged_tiles_*`).
- **A step costs little.** It writes the view of one window: no layout and no new desktop. Only
  another target makes a new preview, which moves for about half a second. After that the look does
  not run at all until the next target.

  Instructions for one step at 60 Hz, without drawing (`just baseline`, 24 Dec 2026). The path
  crosses new targets so fast that with 10 and 40 windows the preview is always moving:

  | Windows | `tiled_drag` | `floating_drag` |
  | --- | --- | --- |
  | 1 | 133k | 119k |
  | 10 | 675k | 371k |
  | 40 | 2108k | 1298k |

- The window is picked up when the pointer is 4 px from the press. Let go before that, or where
  nothing changes, it has the focus, as after any click.
- A look draws what the desktop says: `Placement.view` and `Placement.carried` for the copy, and the
  previews `Well`, `Drop` and `DropTitle`. `retro` draws outlines.

## Where it is

| Part | Code |
| --- | --- |
| Point to target, and where that puts the window | `poise-wm/src/tiled_drop.rs` |
| What the pointer carries | `poise-wm/src/tiled_drag.rs` |
| What a drop does | `Drop`: `Tile` at a spot among tiles, `Tree` at a side of a container, `NewWorkspace` or `Float` |
| The drop, one command | `WmCommand::DropWindow`, `poise-wm/src/exec/drop.rs` |
| Button, motion | `poise-shell-i3/src/carry.rs` |
| Escape, lock, a swipe, the overview | `poise-shell-i3/src/hold.rs`, and [who has the pointer](ENGINE_AND_SHELL.md#who-has-the-pointer) |
| The copy: its offset follows, its scale is a spring | `SceneGraph::carry_view`, `SceneReconciler::move_held_window` |
| Well and preview | `draw_edge_previews` in `poise-look-edge/src/edge/panels.rs` |

Tests: `poise-wm/tests/tiled_drag.rs` (every point gives at most one target, a drop keeps every
window), `poise-harness/tests/tiled_drag.rs` (real clients), and those of the look. Pictures:
`a_tile_dragged_with_the_mouse` in `poise-harness/tests/edge_shot.rs`.

Beyond sway: a window can also go above or below a whole group of tabs, and the gaps belong to the
nearest tile. Not there: dropping on the title of a plain tile does not make tabs of the two.
