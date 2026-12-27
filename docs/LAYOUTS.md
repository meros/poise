# Layouts

Layout is WM policy. It lives in `poise-wm` and reaches the look only as a `Desktop` (see
[ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md)).

## How a layout works

Each workspace has a layout (`Workspace::layout_engine`): sway's manual tree, or a *flat* one, which has
an order of its own. A flat layout is plain state and the eight methods of the trait `Layout`
(`crates/poise-wm/src/layout.rs`). None has a default, so a new layout has to say each thing:

| Method | Answers |
| --- | --- |
| `place` | Where everything is: a rect and a zoom for each window, how far a strip is scrolled, the edges that can be dragged, the sides to drop at, and where the next window opens |
| `order` | The windows, first to last |
| `put` | Puts windows at a `Spot`: `New`, `Beside` or `Instead` of another, `Entering` from a side, one step `Toward` a side. Says `Done`, `Same`, `Edge`, or `Refused` with the reason |
| `remove` | These went |
| `resize`, `even` | Moves an edge by pixels, or gives both sides the same length |
| `settle` | The focus, the area or the gap may be new: a strip shows the focused column, dwindle turns with the screen |
| `say` | Its own words, `poise_layout ...` |

It sees a `View`: its windows and how recently each had the focus, the area, the gap, and whether the
pointer holds an edge. It knows no screen, no container and no animation, and
`dev/check-crate-deps.py` checks that. So the same state gives the same places, whatever led to it.

What follows from the places is worked out once for all flat layouts (`layout/questions.rs`):

- `focus <dir>` goes to the nearest window across that edge; of several, to the one used last. Past the
  edge it goes to the next screen, to the window seen nearest to that side.
- `focus next|prev` goes through the order, and around at its end unless `focus_wrapping` is `no`.
- `move <dir>` trades places with the window that `focus` would go to. That one is then the last used
  before the moved one, so the step back finds it again.
- A dragged tile goes beside or in the place of the tile under the pointer. The preview does it to a
  copy.

Everything else asks `crates/poise-wm/src/arrangement.rs`, the only place that knows whether a workspace
has the tree or a flat layout. Above all layouts it keeps these rules:

- **The tree says which windows there are,** and in which groups. They stay leaves of it, so IPC, marks,
  criteria, kill and focus history work the same. The flat layout has their order, and the two are
  compared in tests and debug builds.
- **A group** (`focus parent`) goes as one where its windows lie together. Else the command fails and says so.
- **Tabs.** A flat layout gives each member of a group its own place, so all of them are shown.
- **Fullscreen.** In a fullscreen container the keys go by the tree in it, and nothing is reordered below it.
- **Floating windows** are in no layout.

The state is plain data on the workspace (`Workspace::engine_state`). Undo and the live switch carry it
with no extra code, and each layout keeps its own: switching to another one and back finds sizes as they
were. Windows that opened meanwhile come in the order that the last layout had them in, so a new layout
starts with the order you saw. A workspace that never left the manual tree serializes exactly as before.
`poisectl debug dump` names the layout of each workspace (`workspaces[].layout_engine`).

**To add a layout:** a file or folder in `layout/`, a kind with its words and a state field in
`layout.rs`, its own `poise_layout` words in `layout/words.rs` and `command/parse.rs`, and a row here. The
compiler or a test asks for each, and `ALL_LAYOUTS` puts it into every random test
(`crates/poise-wm/tests/layout_laws.rs`).

| Layout | `poise_engine` | State | Commands |
| --- | --- | --- | --- |
| Manual i3 tree | `manual` | the tree | all of sway's |
| Dwindle | `dwindle` | a binary tree of splits (orientation, ratio), the side chosen for the next window | `poise_layout preselect left\|right\|up\|down\|off`, `toggle_split`, `swap_split`, `balance`; `move` trades places, `resize` moves the nearest edge |
| Master-stack | `master-stack` | the order, master count, master ratio, zoom of the stack | `poise_layout master_count +1\|-1\|N`, `master_ratio +5\|-5\|P`, `stack_zoom toggle\|on\|off\|+10\|-10\|P`, `promote`; `resize width` moves the edge between the columns |
| Scrolling strip | `scrolling` | columns (windows, width), viewport | `poise_layout column_width cycle\|+N\|-N\|Nppt\|Npx`, `consume left\|right`, `expel`, `scroll <px>`, `scroll end`, `center`; `move` reorders columns, `resize width` changes the column |

### Trying another layout

`manual` is the default for every workspace, and a layout is chosen for the focused workspace only.
There is no default binding. From a terminal:

```sh
swaymsg poise_engine dwindle        # or master-stack, or scrolling
swaymsg poise_engine manual         # back to the i3 tree
```

A look at another layout changes nothing: back on `manual`, the splits, tabs, sizes and floating
windows are as they were. `move` in a flat layout changes only the order there. A window that opened or
closed meanwhile did so in the tree too, and `layout tabbed` and the other tree commands change the
tree below the layout, so they show when you go back (`crates/poise-wm/tests/tree_commands.rs`).

sway does not check the command of a `bindsym` until the key is pressed (`sway -C`, 1.12-based
SwayFX 0.6.2), so these lines can stand in a config that sway reads too:

```
bindsym Mod4+Ctrl+d poise_engine dwindle
bindsym Mod4+Ctrl+m poise_engine master-stack
bindsym Mod4+Ctrl+n poise_engine scrolling
bindsym Mod4+Ctrl+t poise_engine manual
bindsym Mod4+Ctrl+w poise_layout column_width cycle
```

### Dwindle

A new window takes half of the focused one, along its longer side: to the right in a wide place,
below in a tall one. You never have to say `split` first, and only the window that is split changes
size. Hyprland's default layout and bspwm work this way.

```
bindsym Mod4+Ctrl+Left poise_layout preselect left
bindsym Mod4+Ctrl+Up poise_layout preselect up
bindsym Mod4+t poise_layout toggle_split
bindsym Mod4+b poise_layout balance
```

- **The next window.** `preselect <side>` chooses where the next window opens beside the focused one,
  once. The look marks that side, as after a `split` in the manual tree. `off` takes it back.
- **The split.** `toggle_split` turns the split of the focused window between side by side and above
  each other, `swap_split` swaps its halves, and `balance` gives every window the same area.
- **Closing.** What was beside a closed window takes its place. Splits in there turn if that place is
  now wide instead of tall, or the other way round. So does everything when the screen turns.
- **Splits that stay.** A split that you chose (`preselect`, `toggle_split`, a dropped tile) never
  turns, and resizing turns none. In Hyprland a resize can, unless `preserve_split` is on.
- **Drag a tile.** Dropped on the edge of another window it splits that one, on the centre the two
  trade places ([TILED_DRAG.md](TILED_DRAG.md)).
- **Going back to an old build.** A Poise without this layout does not know the word. After
  `poise-host ctl back` to one, the apps stay but every workspace is laid out anew, so first put
  each dwindle workspace on `poise_engine manual`.

Where it comes from, and what was left out:

| Mechanism | Found in | Here |
| --- | --- | --- |
| Split the focused window | Hyprland dwindle, bspwm `longest_side` | `dwindle` |
| The new window goes where the pointer is | Hyprland `force_split 0`, `smart_split` | Left out: the same key would give different results. `preselect` says it instead |
| Splits follow the shape of their place at every change | Hyprland without `preserve_split` | Only when a neighbour closes or the screen turns |
| Always spiral, or always turn | bspwm `spiral`, `alternate` | Left out: they ignore the shape of the place |
| A master column | dwm, xmonad, rivertile, Hyprland master | `master-stack` |
| A strip that scrolls | niri, PaperWM | `scrolling` |

### Zoom out the stack, and promote

In master-stack, `poise_layout stack_zoom toggle` shows the windows outside of the master column
zoomed out: each keeps its place, and shows more of its content, smaller. `poise_layout promote`
makes the focused window the master; the old master takes its place in the stack.

```
bindsym Mod4+z poise_layout stack_zoom toggle
bindsym Mod4+Shift+z poise_layout promote
```

- The zoom starts at 50 percent. A number sets it (25 to 100, where 100 is off), `+10` and `-10`
  change it, and `toggle` goes back to the last one. Each workspace has its own, and undo and a live
  switch keep it.
- The app is told a size that is larger by as much as it is shown smaller, and draws at the scale it
  is shown at, so that text is sharp (X11 apps are not told the scale). Borders and corners are as
  on the other windows, and clicks and menus land where they should. Sway IPC reports the place on
  the screen.
- A promoted window is at full size, and the old master is zoomed out. A fullscreen or a floating
  window is never zoomed.
- Only the two windows trade places, and the focus stays with the promoted one. On the first master
  `promote` does nothing. It fails for a floating window, and while a window is fullscreen.

### The scrolling strip

Columns lie side by side on a strip that may be much wider than the output, as in niri and PaperWM.
A window keeps its own size: a new window becomes a column right of the focused one, and nobody else
is resized. A column is a part of the output's width (`1/3`, `1/2`, `2/3` by `cycle`) or a fixed
number of pixels.

A column that is alone fills the output. When a second one opens it goes to its own width (half, for
a new column), and when it is alone again it fills again. A width set by hand (`column_width`,
`resize`) is kept, alone or not; `cycle`, `+N` and `-N` start from the width that is shown.

- Container rects are in strip coordinates. Scrolling changes no rect and sends no configure. A
  window that only moves along when a column opens next to it gets no configure either: a configure
  carries a size, not a place.
- The viewport reaches the look as `Space.view.offset` of the workspace, and the space is clipped to
  its output (`Space.clip`). `poise-look-edge` cuts it with `clip_rect` on a still parent of the
  space group, since a clip on the group itself would move with the viewport; nothing of a column
  off screen is drawn or hit on a neighbouring output. Columns off screen stay in `Desktop.items`
  with their real rects, and stay live, so the engine works out output enter and frame callbacks
  from where a window is drawn.
- Floating and fullscreen windows of a strip workspace are in a second, still space on the same
  output, which carries the workspace transform but not the viewport.
- The column that had the focus last is kept in view, scrolling as little as it takes. A key that holds
  the strip holds it only while its workspace is in front.
- `scroll <px>` holds the viewport: `Space.view.motion` is `Follow`. `scroll end` lets go: the strip
  settles on the nearest column with `Settle`, and that column gets the focus if the focused one
  scrolled out of view. Bind them with `bindsym` and `bindsym --release`.
- Sway IPC reports layout rects, not screen positions. That differs from niri on purpose.

### Swipes that follow the fingers

More in [ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md#the-overview-and-swipes):

1. The backend hands touchpad gestures to the shell as begin, update (dx, dy) and end (or cancel),
   `poise_shell::Gesture`, and the shell routes them (`ShellI3::gesture`). The config
   [chooses](SETTINGS.md#touchpad-gestures) what follows which fingers.
2. On a strip workspace, a horizontal three-finger swipe sends
   `ScrollCommand::By(-dx)` per update; the strip follows 1:1, with a rubber band past its ends.
3. Its release sends `ScrollCommand::Fling(speed)` (`poise_layout scroll end <px/s>`): a flick goes
   to the column that `viewport + speed / 5.5` points at, instead of the nearest one.
4. The scene measures what moves with `Follow` and starts the next spring at that speed.
5. A horizontal four-finger swipe moves between workspaces the same way, following the fingers.

## Floating desktop

```sh
swaymsg poise_engine floating       # any other word of poise_engine ends it
swaymsg poise_maximize              # and again to go back
```

On such a workspace windows open floating, each in the size that its app asks for, a step beside the
others and in view. It is a setting of the workspace (`Workspace::floats`) and not a layout of its own:

- **What is there stays.** Tiles go on in the layout that the workspace had, below the floating windows.
  `floating disable` makes a tile of any window.
- **`focus <dir>`** goes by where windows are, over floating windows and tiles, and then to the next
  screen.
- **A window that is sent away** is a tile on a workspace with tiles, and floats again when it comes back.
  One that floats because you asked (`floating enable`), a dialog and the scratchpad float everywhere.
  `WmState::floats_at` is the only place that decides this.
- **Maximise** fills the space that the panels leave, without gaps and with the title bar. It works for
  every floating window but a dialog, by `poise_maximize`, a double click on the title bar or its
  button. Dragged away, the window has its own size again, under the pointer. An app may
  maximise its own window on such a workspace only: elsewhere its request changes nothing, as in sway.
- **Minimise** is not there, and apps are told so.

Without a title bar too, a floating window can be moved with `floating_modifier` and the left button,
resized by its edges or with the right button, and closed with `kill`.

The size of a floating window is that of its content (`Container::floating_rect`). The border and the
title bar go around it (`crates/poise-wm/src/frames.rs`), so the content keeps its size and place when a
title bar comes or goes. At the top of the screen the window moves down to make room.

Set the workspace back before `ctl back` to an older build: that one does not know the setting, and
new windows open as tiles there.

## Snap-to-edge

A floating window dragged with the pointer to an output edge snaps to that half on release, to a
quarter at a corner (within 15% of the output from it), and to the whole usable area at the top.
Edges shared with another output have no zone. Gaps are kept. Dragged away again, the window gets
back the size it had, under the pointer. Only moves snap.

While a drag would snap, `Desktop.previews` holds a `Preview { kind: Snap }` with the target rect.
The look draws it. Released over a zone, the window settles into place.

On by default (i3 and sway have no snapping). It touches only floating windows that are dragged with
the pointer. Turn it off with `floating_snap off` (also `on` and `toggle`; sway config and command),
or `layout.floating_snap = false` in TOML. sway refuses the line, so keep it out of a config that
sway reads too; `swaymsg floating_snap off` lasts until you log out, or until a reload after a
change to a layout setting in the file.

## Resizing tiles with the mouse

- **On an edge.** Between two tiles the cursor changes, and a small mark shows once the pointer rests
  there. Press the left button and drag. The area is 10 px wide, or the gap and 2 px on each side of
  it when that is more. The edges of the screen, and what is between titles and their window, are
  not edges to move.
- **Where two edges meet** one drag moves both.
- **From inside a tile:** `floating_modifier` and the right button (the left one with `inverse`) take
  the edges nearest to the pointer, one on each axis.
- **A double click** on an edge gives both sides the same size.
- Escape gives an edge back. `poise_undo` takes a drag back in one step, also one that ended because
  a swipe began or the overview opened.

The edge is under the pointer in every frame, with no spring, and stops where a tile would be smaller
than 100x60. The focus stays where it is, and the clients beside the edge do not hear of the
pointer. While a client holds the pointer (text is selected, a menu is open) there are no edges.

Every layout says where its edges are (`Placed::edges`), and its `resize` moves them. In
master-stack that is the one between the columns. In the scrolling strip an edge changes the column
left of it, and the strip stands still until it is let go. The code is in `poise-wm/src/seams.rs` and
`poise-shell-i3/src/seam_drag.rs`; the tests are `seams.rs` and `seam_drag.rs`. Not there: the edges
inside a floating container that is split.

## Dragging a tile

`floating_modifier` and the left button pick up a tiled window. It lands beside another, in its
place, among tabs, or on an empty workspace: see [TILED_DRAG.md](TILED_DRAG.md).

## Settle hold

A layout change from a key binding or a command waits until every window it resizes has drawn at its
new size, so the screen never shows the change half done, but at most 50 ms: past that, a slow
window shows its old frame clipped, never stretched, until it catches up. Drags, resize keys and held
keys never wait. `settle_hold_ms <ms>` in a sway config, or `layout.settle_hold_ms = 50` in TOML; `0` shows
every change at once. The whole rule: [ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md#the-settle-rule).

## Zoom any window

A window can be zoomed in its place, in every layout, also when it floats or is fullscreen. The
frame stays where it is, and the app gets more room and is drawn smaller, or less room and is drawn
larger. It draws at the scale it is shown at, so text is sharp (X11 apps are not told the scale).

Hold the keys of `floating_modifier` and Ctrl (`Mod4+Ctrl` if you changed nothing) and turn the
wheel: the window below the pointer zooms by 10 percent for each click. A middle click with the same
keys takes the zoom back. [`poise_zoom_modifier`](SETTINGS.md) changes the keys or turns this off.
There are no keys for it until you bind them:

```
bindsym Mod4+Ctrl+plus poise_window_zoom +10
bindsym Mod4+Ctrl+minus poise_window_zoom -10
bindsym Mod4+Ctrl+0 poise_window_zoom reset
```

- From 25 to 300 percent. A number sets it, and a step that would pass 100 stops there.
- The zoom belongs to the window: it goes with it to other workspaces and layouts, and undo and a
  live switch keep it. It works with criteria: `for_window [app_id="foot"] poise_window_zoom 120`.
- It goes before the zoom of the [stack](#zoom-out-the-stack-and-promote). `reset` gives the window
  back to its layout.
- Borders, corners and title bars keep their size on the screen. IPC reports the place on it.
- In the overview the wheel does not zoom.

`poise_window_scale` is another thing: the window itself is shown smaller or larger than its place,
and its app does not get another size.

## Scaled windows

`poise_window_scale <factor>|+<d>|-<d>|reset` shows a window smaller or larger than its place in the
layout, between 0.1 and 4. The content stays live. The app keeps its size and draws once more, at
the scale it is shown at, so that it is sharp (at most twice the scale of the screen; X11 apps,
which share one scale, are not told). Clicks still reach the right place. It works with criteria
too: `[app_id="mpv"] poise_window_scale 0.4`.

The scale belongs to the window (`WindowMeta::view_scale`): undo and a live switch keep it, and
there is no setting for it. IPC reports the place in the layout. A scaled window never goes straight
to the screen as a fullscreen one can. It reaches the look as `Placement.view`, which the
[overview](ENGINE_AND_SHELL.md#the-overview-and-swipes) uses too.
