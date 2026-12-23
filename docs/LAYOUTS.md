# Layouts (v0.7 M3a)

Layout is WM policy. It lives in `poise-wm` and reaches the look only as a `Desktop`
(see [ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md)).

## Layout engines

Each workspace has an engine (`Workspace::layout_engine`) and the state of every engine
(`Workspace::engine_state`). An engine implements `LayoutEngine` (`crates/poise-wm/src/layout.rs`):

- `arrange` sets the rects of the tiled windows and may update the engine's state. Groups in the tree of
  an automatic engine get the rect around their windows (`arrange_workspace`);
- `focus`, `move_window` and `resize` answer `focus <dir>`, `move <dir>` and `resize` for a tiled
  window (`FocusStep`, `MoveStep`, `ResizeStep`; `Tree` means "do what i3 does");
- `focus_changed` hears which window got the focus;
- `command` takes `poise_layout ...`;
- `viewport` says how far a strip is scrolled.

`poisectl debug dump` names the engine of each workspace (`workspaces[].layout_engine`).

Windows always stay leaves of the workspace's tree, so IPC, marks, criteria, kill and focus history
work the same for every engine. Floating windows are never an engine's.

The state is plain data on the workspace. Undo snapshots and the live-switch session carry it with no
extra code, and each engine keeps its own: switching to another engine and back finds things as they
were. A workspace that never left the manual tree serializes exactly as before.

| Engine | `poise_engine` | State | Commands |
| --- | --- | --- | --- |
| Manual i3 tree | `manual` | the tree | all of sway's |
| Master-stack | `master-stack` | master count, master ratio | `poise_layout master_count +1\|-1\|N`, `master_ratio +5\|-5\|P`; `resize width` moves the edge between the columns |
| Scrolling strip | `scrolling` | columns (windows, width, active row), viewport, held | `poise_layout column_width cycle\|+N\|-N\|Nppt\|Npx`, `consume left\|right`, `expel`, `scroll <px>`, `scroll end`, `center`; `move` reorders columns, `resize width` changes the column |

### Trying another engine

`manual` is the default for every workspace, and an engine is chosen for the focused workspace only.
There is no default binding, and the command palette does not know the engines. From a terminal:

```sh
swaymsg poise_engine scrolling      # or master-stack
swaymsg poise_engine manual         # back to the i3 tree
```

A look at another engine changes nothing: back on `manual`, the splits, tabs, sizes and floating
windows are as they were. What you do meanwhile stays: in master-stack `move` trades places in the
tree, and a window that opened or closed did so in the tree too. `layout tabbed` and the other tree
commands change the tree below the engine, so they show when you go back
(`crates/poise-wm/tests/tree_commands.rs`).

sway does not check the command of a `bindsym` until the key is pressed (`sway -C`, 1.12-based
SwayFX 0.6.2), so these lines can stand in a config that sway reads too:

```
bindsym Mod4+Ctrl+m poise_engine master-stack
bindsym Mod4+Ctrl+n poise_engine scrolling
bindsym Mod4+Ctrl+t poise_engine manual
bindsym Mod4+Ctrl+w poise_layout column_width cycle
```

### The scrolling strip

Columns lie side by side on a strip that may be much wider than the output, as in niri and PaperWM.
A window keeps its own size: a new window becomes a column right of the focused one, and nobody
else is resized. A column is a part of the output's width (`1/3`, `1/2`, `2/3` by `cycle`) or a
fixed number of pixels.

A column that is alone fills the output. When a second one opens it goes to its own width (half, for
a new column), and when it is alone again it fills again. A width set by hand (`column_width`,
`resize`) is kept, alone or not; `cycle`, `+N` and `-N` start from the width that is shown.

- Container rects are in strip coordinates. Scrolling changes no rect and sends no configure.
  A window that only moves along when a column opens next to it gets no configure either: a
  configure carries a size, not a place.
- The viewport reaches the look as `Space.view.offset` of the workspace, and the space is clipped
  to its output (`Space.clip`). poise-look-fx cuts it with `clip_rect` on a still parent of the
  space group, since a clip on the group itself would move with the viewport; nothing of a column
  off screen is drawn or hit on a neighbouring output. Columns off screen stay in `Desktop.items` with their real rects, and stay live, so
  the engine works out output enter and frame callbacks from where a window is drawn.
- Floating and fullscreen windows of a strip workspace are in a second, still space on the same
  output, which carries the workspace transform but not the viewport.
- Focus keeps the focused column in view, scrolling as little as it takes.
- `scroll <px>` holds the viewport: `Space.view.motion` is `Follow`. `scroll end` lets go: the strip
  settles on the nearest column with `Settle`, and that column gets the focus if the focused one
  scrolled out of view. Bind them with `bindsym` and `bindsym --release`.
- Sway IPC reports layout rects, not screen positions. That differs from niri on purpose.

### Swipes that follow the fingers

Built in M3b (ENGINE_AND_SHELL.md, "M3b"):

1. The backend hands touchpad gestures to the shell as begin, update (dx, dy) and end (or cancel),
   `poise_shell::Gesture`, and the shell routes them (`ShellI3::gesture`). A `bindgesture` binding
   still takes a gesture first.
2. On a strip workspace, a horizontal three-finger swipe (`poise_strip_gesture`) sends
   `ScrollCommand::By(-dx)` per update; the strip follows 1:1, with a rubber band past its ends.
3. Its release sends `ScrollCommand::Fling(speed)` (`poise_layout scroll end <px/s>`): a flick goes
   to the column that `viewport + speed / 5.5` points at, instead of the nearest one.
4. The scene measures what moves with `Follow` and starts the next spring at that speed.
5. A horizontal four-finger swipe moves between workspaces the same way, following the fingers.

## Snap-to-edge

A floating window dragged with the pointer to an output edge snaps to that half on release, to a
quarter at a corner (within 15% of the output from it), and to the whole usable area at the top.
Edges shared with another output have no zone. Gaps are kept. Dragged away again, the window gets
back the size it had, under the pointer. Only moves snap.

While a drag would snap, `Desktop.previews` holds a `Preview { kind: Snap }` with the target
rect. The look draws it. Released over a zone, the window settles into place.

On by default since 2026-12-23 (the owner's choice; i3 and sway have no snapping). It touches only
floating windows that are dragged with the pointer. Turn it off with `floating_snap off` (also `on` and
`toggle`; sway config and command), or `layout.floating_snap = false` in TOML. sway refuses the line,
so keep it out of a config that sway reads too; `swaymsg floating_snap off` lasts until a reload.

## Settle hold

A layout change from a key binding or a command waits until every window it resizes has drawn at
its new size, so the screen never shows the change half done, but at most 50 ms: past that, a slow
window shows its old frame clipped, never stretched, until it catches up. Drags and held keys never
wait. `settle_hold_ms <ms>` in a sway config, or `layout.settle_hold_ms = 50` in TOML; `0` shows
every change at once. The rule is in `docs/ENGINE_AND_SHELL.md`, "Step 7c".

## Live scaled windows: what the roadmap meant

The roadmap says "live dynamically scaled windows", next to stateful layouts and snap-to-edge, and
before the mode stack and the overview. Nothing else in the repository defines it. Readings:

1. **SwayFX `scale`.** SwayFX has no per-window scale command. Its scaling is the open and close
   animation, which Poise already has (`a47246e`, SwayFX parity).
2. **Output scale per window** (fractional scale, HiDPI). That is the client's buffer scale, and
   `fix/per-output-scale` handles it. It is not layout.
3. **Windows drawn at another size than their layout size, with live content and no configure.**
   This is what an overview, a zoomed-out strip, a picture-in-picture window and a minimise
   animation are made of. The client keeps its size and its output scale, so it does not redraw.
   Frame callbacks keep coming, because the window is drawn, so the content stays live. Clicks reach
   it through the inverse transform (M2a). The contract already has room for it: `Placement.view`
   (offset, scale, opacity) for single windows and `Space.view` for a whole space.

Reading 3 is the one taken, confirmed by the coordinator: the WM can show a window smaller or larger
than its layout rect, live, without telling the client. It is the base that M3b's overview builds on.

- **WM (built):** `WindowMeta::view_scale`, around the center of the layout rect, between 0.1 and
  4. It is part of snapshots, undo and the live-switch session. `poise_window_scale <factor>|+d|-d|reset`
  sets it, also with criteria (`[app_id="mpv"] poise_window_scale 0.4`). It reaches the look as
  `Placement.view.scale`, with `Settle` when it changes; back at 1 the view says so once, then is
  `None`. There is no TOML default: a scale belongs to a window, not to a config.
- **Rules:** the scale told to the client stays its output's; Sway IPC reports the layout rect; no
  configure is sent, and the frozen-frame and resize paths ignore the scale; the window stays
  `plan.live`; a window at a scale other than 1 is never direct scanout.
- **Look:** `Placement.view` offset and scale as a `move_view` on a view node above the window's
  group, with the open scale composed on top.
- **M3b's overview** builds on this: the shell sets `Placement.view` of every shown window into an
  Exposé grid, following a four-finger swipe (see ENGINE_AND_SHELL.md, "M3b").
- **Engine:** nothing new. Hits go through the drawn scene (M2a's inverse transform).
