# Dragging tiled windows with the mouse: a brief

Status: queued behind the performance round (goal lead, 24 Dec 2026). Nothing is built. Two smaller
pieces of the look [Edge, lift, glass](LOOK_EDGE.md) are at the end; each is a branch of its own.

## Goal

`floating_modifier` and the left button pick up a tiled window and put it down in another place, as
sway does. Today that drag moves floating windows only.

## What the user sees

1. The window becomes a small live copy at 0.55 of its size under the pointer, carried: the deep
   shadow, and the ring of the focus.
2. Its old place is a dark well. The other tiles stay where they are for the whole drag.
3. Over another tile the preview shows where the window will be: glass, 24 % accent, a 2 px accent
   line, as the snap preview has. Over an edge, that is the half a split would give.
4. The centre of a tile is another zone than its edges. **Open:** follow sway there, and show it to
   the owner before it is called done.
5. Let go: the tree changes once and the tiles move there with the usual springs.
6. Escape cancels. So does letting go where there is no target. The tree is then as it was, focus
   and undo history included.

The look's mockup shows the same drag; the owner has it, and it stays out of the repository.

## Rules

- **The client is not told.** No configure from the press until the drop; then one for each window
  whose size changed. The copy is the window's view scale, as `poise_window_scale` has it.
- **Content is never stretched**, also from the drop until the client answers. Put the drag into
  the harness test `never_stretch`.
- **A step costs little.** It moves one window and maybe the preview; no layout and no new desktop.
  The floating drag has the numbers to hold it against (`floating_drag`, `floating_drag_1000hz` and
  their `edge_` twins in `just baseline`). Add a tiled drag beside them, and measure with
  `--renderer gles` too: the recording renderer does not see what a frame costs to draw.
- A press without motion changes nothing, and never reaches the client.
- Other looks work too: `fx` and `win31` draw what the desktop says.

## Where it goes

| Part | Now | Needed |
| --- | --- | --- |
| Press | `poise-shell-i3/src/pointer_events.rs`: `floating_modifier_drag` says move or resize, `begin_drag` starts it | Start one for a tile too |
| State | `Drag` in the same file: "a floating window that follows the pointer" | A tiled kind, with the target under the pointer |
| Escape | Not part of a drag | The key ends it and is not passed on |
| Target | – | A pure function in `poise-wm`: tree and point to target. Test it with `proptest`: every point gives one target, and a drop keeps every window |
| Drop | `poise-wm/src/exec/` | One command, so that undo takes one step back |
| Following | `follow_drag` in `poise-wm/src/desktop/mod.rs`, `move_held_window` in `poise-look-fx` | The same shortcut for a scaled tile |
| Preview | `poise_desktop::PreviewKind` has only `Snap` | The drop target, and the well |
| Drawing | `poise-look-fx/src/edge.rs` (`draw_edge_window`, `Panel`) | The well; the rest is there |

## Cases to test

A lone window; the window's own place as the target; tabs and stacks, onto the strip and onto the
window; a scrolling or master-stack workspace; another output with another scale; a sticky or a
fullscreen window; the dragged window or the target closing during the drag; a workspace switch, a
lock and a live switch during the drag.

## The two smaller pieces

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
