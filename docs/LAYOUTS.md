# Layouts

Each workspace has a layout that decides where its windows go. This page helps you choose one, and
covers what works in all of them: floating windows, snapping, moving and resizing with the mouse,
and zooming a window.

| Layout | Choose it if you want | Turn it on |
| --- | --- | --- |
| [Manual](#manual) | Sway's tree of splits, tabs and stacks, under your control. The default | `poise_engine manual` |
| [Dwindle](#dwindle) | New windows to split the focused one by themselves, as in Hyprland and bspwm | `poise_engine dwindle` |
| [Master-stack](#master-stack) | One main window, with the others in a column beside it, as in dwm and xmonad | `poise_engine master-stack` |
| [Scrolling](#scrolling) | Columns on a strip wider than the screen, where opening a window resizes no other, as in niri and PaperWM | `poise_engine scrolling` |
| [Floating desktop](#floating-desktop) | Windows that open floating, with title bars | `poise_engine floating` |

- [Change the layout](#change-the-layout)
- [Floating windows](#floating-windows)
- [Dragging a tile](#dragging-a-tile)
- [Resizing tiles with the mouse](#resizing-tiles-with-the-mouse)
- [Zoom any window](#zoom-any-window)
- [Scale a window](#scale-a-window)

## Change the layout

`poise_engine` changes the focused workspace only. Try it from a terminal:

```sh
swaymsg poise_engine dwindle
swaymsg poise_engine manual     # back
```

You can switch back at any time. Each layout keeps its own sizes, so back on `manual` your
splits, tabs and floating windows are as you left them, apart from windows that opened or closed
meanwhile. A layout you use for the first time starts with the order you saw.

There are no default keys. Sway checks a binding's command only when the key is pressed, so these
lines can stand in a config that sway reads too:

```
bindsym Mod4+Ctrl+d poise_engine dwindle
bindsym Mod4+Ctrl+m poise_engine master-stack
bindsym Mod4+Ctrl+n poise_engine scrolling
bindsym Mod4+Ctrl+t poise_engine manual
```

`focus`, `move` and `resize` work in every layout. In all but the manual one:

- `focus <direction>` goes to the nearest window on that side, and past the edge to the next screen.
  Among several it picks the one you used last. `focus next|prev` goes through the order.
- `move <direction>` trades places with that window.
- `split` and `layout tabbed` do nothing, because these layouts show no splits, tabs or stacks. All
  members of a tab group are shown side by side.
- `focus parent` selects the next larger group of windows. The group moves as one if its windows lie
  together. Otherwise the command fails and says so.

A command only changes what you can see now. Where it would change something hidden it does nothing at
all. `swaymsg` prints the reason, such as "tabs are not shown in dwindle; poise_engine manual shows
them". After a key a panel can [say it for a moment](PANELS.md#news_event). Tabs in a floating or fullscreen group are seen in every layout, so
there `layout tabbed` works.

`poise_layout` holds the commands that only one layout understands. In another layout, or behind a
fullscreen window, they fail and change nothing.

## Manual

The default, and the same as in sway: you split, tab and stack containers yourself.
[SWAY_PARITY.md](SWAY_PARITY.md#commands) lists the commands.

## Dwindle

A new window takes half of the focused one, along its longer side: to the right in a wide place,
below in a tall one. You never have to split first, and only the window that is split changes size.

```
bindsym Mod4+Ctrl+Left poise_layout preselect left
bindsym Mod4+Ctrl+Up poise_layout preselect up
bindsym Mod4+t poise_layout toggle_split
bindsym Mod4+b poise_layout balance
```

| `poise_layout` | What it does |
| --- | --- |
| `preselect left\|right\|up\|down\|off` | Chooses the side where the next window opens, once. The look marks that side |
| `toggle_split` | Turns the focused window's split between side by side and one above the other |
| `swap_split` | Swaps the two halves |
| `balance` | Gives every window the same area |

When a window closes, its neighbour takes the place. Splits inside turn if that place is now wide
instead of tall, or the other way round, and so does everything when the screen is rotated. A split
that you chose yourself, with `preselect`, `toggle_split` or a dropped tile, never turns. Resizing
turns none.

New windows do not follow the pointer, as they can in Hyprland: the same key should give the same
result every time. `preselect` is the way to choose another side.

## Master-stack

The master window has the left column, and the others, the stack, share the right one.

| `poise_layout` | What it does |
| --- | --- |
| `promote` | Makes the focused window the master. The old master takes its place in the stack |
| `master_ratio +5\|-5\|<percent>` | The width of the master column. `resize width` moves the same edge |
| `master_count +1\|-1\|<n>` | How many windows are in the master column |
| `stack_zoom toggle\|on\|off\|+10\|-10\|<percent>` | Shows the stack zoomed out |

### Zoom out the stack, and promote

With `stack_zoom`, windows in the stack keep their places but show more of their content, smaller.
You can follow several of them at a glance and promote the one you want to work in:

```
bindsym Mod4+z poise_layout stack_zoom toggle
bindsym Mod4+Shift+z poise_layout promote
```

The zoom starts at 50 percent and goes from 25 to 100, where 100 is off. `toggle` returns to the
last value. Each workspace has its own. A promoted window is at full size, and fullscreen or
floating windows are never zoomed. Text stays sharp for the same reason as when you [zoom any
window](#zoom-any-window).

## Scrolling

Columns lie side by side on a strip that can be much wider than the screen. A new window opens as a
column to the right of the focused one, and no other window changes size. The strip scrolls as
little as it takes to keep the focused column in view.

| `poise_layout` | What it does |
| --- | --- |
| `column_width cycle` | Goes through a third, half and two thirds of the screen |
| `column_width +<n>\|-<n>\|<n>ppt\|<n>px` | Changes the width, or sets it in percent or pixels. `resize width` works too |
| `consume left\|right` | Moves the focused window into the column on that side |
| `expel` | Moves the focused window out of a shared column into its own, to the right |
| `center` | Puts the focused column in the middle |
| `scroll <px>`, `scroll end` | Holds the strip at another place, and lets it go again. It settles on the nearest column |

A column that is alone fills the screen, and takes its own width when a second one opens. A width
that you set yourself is kept, alone or not.

On the touchpad, three fingers sideways scroll the strip. It follows your fingers, and a flick
carries on to a column further away. [SETTINGS.md](SETTINGS.md#touchpad-gestures) shows how to
change the gesture. Floating and fullscreen windows do not scroll along.

Sway IPC reports where a window is on the strip, not on the screen.

## Floating desktop

On a floating desktop, windows open floating, in the size their app asks for, a step beside each
other. Any other `poise_engine` command ends it.

```sh
swaymsg poise_engine floating
```

- Tiles that are already there stay tiled, below the floating windows. `floating disable` makes a
  tile of any window.
- `focus <direction>` goes by where the windows are, floating or tiled.
- **A tile that comes here floats,** whether you drag it, move it with a key or send it by name. With
  the pointer it lands where you let it go, with a key at the side where it comes in, and by name a
  step beside the others. It has the size it had when it last floated, or the one its app asks for.
- **A window that leaves for a workspace with tiles is a tile there,** and floats again when it comes
  back. Dialogs, scratchpad windows and those you floated with `floating enable` float everywhere.
- `swap` and a drop on the centre of a tile let two windows trade places, so each is then what the
  other one was.

## Floating windows

These work on every workspace:

| To | Do |
| --- | --- |
| Move | Drag the title bar, or hold `floating_modifier` and drag with the left button |
| Resize | Drag an edge, or hold `floating_modifier` and drag with the right button |
| Maximise | Double click the title bar, click its button, or run `poise_maximize`. The same again goes back |
| Minimise | Click the button that the app draws, or minimise it from a taskbar |
| Close | Click the button in the title bar, or run `kill` |

A window that you move or resize comes to the front and stays there.

A maximised window fills the space that the panels leave, without gaps. Drag it away and it has its
old size again, under the pointer. Dialogs cannot be maximised.

The buttons that an app draws itself work too, also those of X11 apps such as Steam. A minimised
window goes to the scratchpad. It comes back with `scratchpad show`, with a click on it in a
taskbar, or from the [overview](OVERVIEW.md#windows-that-are-put-away). For a tile and a fullscreen window these buttons do nothing, and apps are told so. Steam's
close button minimises too: Steam keeps running, and its own menu ends it.

A size that you set is that of the window's content. The border and title bar go around it.

### Snapping

Drag a floating window to an edge of the screen, and it takes that half when you let go. A corner
gives a quarter, and the top edge the whole space between the panels. A preview shows the place
first. Drag the window away again to get its old size back.

An edge shared with another screen does not snap, so windows can cross it. `floating_snap off` turns
snapping off, in the config or as a command. Sway does not know that line and refuses it, so keep it
out of a config that sway reads too.

## Dragging a tile

Hold `floating_modifier` (Super by default) and press the left button on a tile. The window comes
along as a small live copy, and a preview shows exactly where it lands. The other tiles stand still
until you let go.

| Drop it on | Result |
| --- | --- |
| The outer 30 percent of a tile, on any side | The window goes to that side |
| The centre of a tile | The two trade places, as in sway |
| A title in a group of tabs or a stack | It joins the group, next to that title |
| The outermost 30 pixels of a split | It goes beside the whole split |
| An empty workspace, also on another screen | It goes there |
| Its own place, a panel, or nothing | Nothing changes |

A tab needs no modifier, nor does the title bar that a tile has in the look `retro`: drag it. Escape
gives the window back, and `poise_undo` takes back a drop. You can swipe to another workspace or
open the [overview](OVERVIEW.md) while you hold the window, and drop it there.

Dropping a window on the title of a plain tile does not make tabs of the two.

### A tab dragged out of an app

Pull a tab out of the window of a browser that can do this, such as Chrome, and it is a window in your
hand from there on. It behaves as any tile you drag: the same small copy, the same preview, the same
places to drop it. Four things are its own:

- **Dropped on a row of tabs of the same app,** it is a tab there again. The app decides that.
- **Dropped where a tile would not change its place,** it becomes a tile of the workspace you see.
- **Escape** gives the drag up, and the app decides what happens to the tab. Chrome puts it back.
- **`poise_undo`** does not put the tab back: only the app could.

If the window floats, by a rule or because its workspace does, it follows in its full size and stays
where you let go.

## Resizing tiles with the mouse

- **On an edge between tiles,** the cursor changes. Press the left button and drag. Where two edges
  meet, one drag moves both.
- **From inside a tile,** hold `floating_modifier` and drag with the right button. This takes the
  nearest edge on each axis. With `floating_modifier <keys> inverse` it is the left button.
- **Double click** an edge to give both sides the same size.

Escape gives an edge back, and `poise_undo` takes back a whole drag. A tile never gets smaller than
100x60. While an app holds the pointer, as when you select text, edges do not react. The edges
inside a floating container that is split cannot be dragged.

In master-stack you can drag the edge between the two columns. In the scrolling layout, an edge
changes the column to its left.

## Zoom any window

Zooming out gives an app more room and draws it smaller. Zooming in gives it less room and draws it
larger. The window keeps its place either way. Hold `floating_modifier` and Ctrl (Super+Ctrl by
default) and turn the wheel over the window. A middle click with the same keys resets it.

There are no keyboard shortcuts until you bind them:

```
bindsym Mod4+Ctrl+plus poise_window_zoom +10
bindsym Mod4+Ctrl+minus poise_window_zoom -10
bindsym Mod4+Ctrl+0 poise_window_zoom reset
```

- The zoom goes from 25 to 300 percent. A step that would pass 100 stops there.
- It works in every layout, and on floating and fullscreen windows. Not in the overview.
- It belongs to the window and goes with it to other workspaces and layouts. A rule can set it:
  `for_window [app_id="foot"] poise_window_zoom 120`.
- It wins over the zoom of the [stack](#zoom-out-the-stack-and-promote).
- The app draws at the scale it is shown at, so text is sharp. X11 apps are not told this
  scale and can look soft.
- Borders and title bars keep their size.

[`poise_zoom_modifier`](SETTINGS.md#sways-settings) changes the keys or turns the wheel off.

## Scale a window

`poise_window_scale <factor>|+<d>|-<d>|reset` shows the window itself smaller or larger than its
place in the layout, from 0.1 to 4 times. The app is not given another size:
`[app_id="mpv"] poise_window_scale 0.4`.

Clicks reach the right place. Undo and a [live switch](LIVE_SWITCH.md) keep the scale. IPC reports
the place in the layout.

## When the layout changes

After a key or a command, Poise waits up to 50 ms for the windows to draw at their new sizes, then
moves everything together. You never see a change half done. A window that needs longer shows its
old picture, cut and never stretched, until it catches up. Drags, resize keys and held keys do not
wait. `settle_hold_ms` sets the time.

[internals/LAYOUT_ENGINE.md](internals/LAYOUT_ENGINE.md) explains how layouts work inside, and how
to add one.
