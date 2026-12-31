# Overview and switchers

The overview shows every workspace of a screen at once, as live pictures. Use it to find a window,
move windows between workspaces, or see what is open. The workspace switcher is the quick way
between the few workspaces you used last, and the window switcher goes back to the last window.

![Swiping up shrinks the workspace into a grid of all workspaces](assets/overview.webp)

## Open and close it

| | |
| --- | --- |
| Touchpad | Three or four fingers up opens it, down closes it. It follows your fingers, so you can peek and go back |
| Keyboard | `Super+Tab` if you have no config. Otherwise bind `poise_overview` |
| Escape | Closes it, and you are back where you were |
| Commands | `poise_overview open`, `close`, or without a word to toggle |

To open and close it with a tap on Super alone, add this to a config that only Poise reads, as sway
does not know `--tap`:

```
bindsym --tap Super_L poise_overview
```

The tap counts only if nothing else happened while the key was down, so your other Super keys work
as before. [SETTINGS.md](SETTINGS.md#touchpad-gestures) shows how to change the gestures. If you use
a program such as `libinput-gestures`, remove its lines for the same swipes. It reads the touchpad
itself, so both would act.

## What it shows

Each picture is a workspace: its windows in their layout, with a small plate below that has the key
that goes there, the name, and the title of the marked window or the number of windows. The plate of
the workspace you came from has a filled key.

- **Order.** Workspaces are in the same order as in the bar, so each one stays where you expect it.
- **An empty place,** with a plus sign, is always last. Go there or drop a window on it to use an
  empty workspace with the lowest free number.
- **A scrolling workspace** is shown whole, with all its columns. A very long one gets a row to
  itself.
- **Panels** stay in place and keep working. The wallpaper does not move.
- **A screen with something fullscreen** is left alone unless it has the focus, so a film plays on.

Windows behind another tab and windows under a fullscreen one are not shown. Typing finds a window
behind a tab and marks its title.

Everything plays at full speed, and apps are not told that they are shown small.

### Windows that are put away

The windows in the [scratchpad](LAYOUTS.md#floating-windows) stand in a row of their own below the
pictures, live too, the first one put away first. Beside them is your own key for `scratchpad show`.
The row takes no room when nothing is put away. With several screens it is on the one that has the
focus.

- **Click** one, or press Enter on it, and it comes to the workspace you were on, floating. It is
  still a scratchpad window: `scratchpad show` puts it away again.
- **Drag** it onto a workspace, and it becomes a tile there and leaves the scratchpad. Drag a window
  onto the row to put it away.
- **The marked one** has a plate with its title and the words Tile and Close. Tile puts it on the
  workspace you were on, and you stay in the overview.
- **One that asks for attention** has a line around it and a dot.

A window that `scratchpad show` has brought out is in the picture of its workspace, and not in the
row. Windows that you put away together, as tabs or a split, have one place. You can click, tile and
close it; a drag takes only single windows.

## Go to a window

Click a window to go to it, or click beside the windows to go to the workspace.

| Keys | What they do |
| --- | --- |
| Arrows | Move the mark to the next window in that direction, also on another screen |
| Enter | Go to the marked window |
| Letters | [Filter](#type-to-filter) |
| Your workspace keys | Go to that workspace, as always |

`focus <direction>` on your own keys moves the mark, like the plain arrows. The focus itself stays
until you press Enter or click.

### Type to filter

Start typing, and windows that do not match fade. Poise looks for each word in the title and the
app, in any order. The mark goes to a match, the arrows go only between matches, and Enter goes to
the marked one. Escape clears the field first, then closes the overview.

The [windows that are put away](#windows-that-are-put-away) are filtered too. Enter on one of them
brings it to the workspace you were on, floating, as a click does.

**Every match has its name on its picture,** at the bottom or, where another window covers that,
higher. A name stays in its place while you type, is cut to the width of its picture, and never
covers another name. A match behind a tab has its name at the tab, and a picture that is too small
for a name has one only while it is marked. In the row, the plate of the marked window has its name.
The names look like the labels below the workspaces, also when a panel
[gives those a style](SETTINGS.md#the-parts-beside-the-windows). With
[reduced motion](SETTINGS.md#reduced-motion) they are there at once.

**While you share your screen,** people see neither the field nor the mark while you type. A
[private window](PRIVATE_WINDOWS.md) has no name there. It also never fades, on your own screen
neither, so that a share does not tell whether it matched.

The field takes plain characters only: input methods do not work in it.

## Move windows

**With the mouse,** drag a window to another workspace, to another place in its own, or to another
screen. A preview shows where it lands, with the same rules as when you [drag a
tile](LAYOUTS.md#dragging-a-tile). A floating window stays where you let it go. Escape, or a drop
beside the pictures, gives the window back. A window that you hold when the overview opens or closes
stays in your hand.

**With the keyboard,** your own keys act on the marked window:

- `move <direction>` moves it through its layout first. At the edge it goes on to the workspace
  shown on that side, and past the last one to the next screen. It never goes to the empty last
  place, unless the next screen has nothing else.
- `move container to workspace <name>` sends it there.
- `move scratchpad` puts it away. On a window that is put away, `scratchpad show` brings it to you and
  `floating toggle` makes it a tile. `move <direction>` does nothing there.
- `move workspace to output <direction>` takes the workspace of the marked window along.

You stay in the overview after a move, and the mark stays on the window, so Enter takes you to it.
In the overview a held key does not repeat `focus` or `move`. While something other than a window is
marked, keys that move or close a window do nothing.

## Several screens

Each screen shows its own workspaces. The arrows, a drag and `move` cross from one to the other.

## Swipe between workspaces

On the desktop, four fingers sideways move to the next workspace without the overview. The
workspaces follow your fingers, and a quick flick is enough.

## The workspace switcher

The switcher shows the workspaces of the focused screen in a row, the last used first. Bind it to a
key with a modifier:

```
bindsym $mod+Tab poise_workspace_switcher next
bindsym $mod+Shift+Tab poise_workspace_switcher prev
```

A tap goes back to the workspace you came from, and another tap returns. Hold the modifier and press
again to go further back, then let go to arrive. [SETTINGS.md](SETTINGS.md#the-workspace-switcher)
has the rest.

## The window switcher

`Alt+Tab` as on other desktops: a tap goes to the window you used before this one, and another tap
returns. It has no key until you bind it in your sway config, `~/.config/sway/config` or the one that
[Poise reads instead](SETTINGS.md#the-config-file):

```
bindsym Mod1+Tab poise_window_switcher next
bindsym Mod1+Shift+Tab poise_window_switcher prev
```

It finds windows on other workspaces and screens, behind tabs and below a fullscreen window.

Hold `Alt` for a moment, or press `Tab` again, and the windows appear in a row, the last used first. Their
pictures are live. The one in the middle is where you go when you let go of `Alt`: below it are its title,
the key of its workspace, its app and its place in the row, and whether it is behind a tab or on another
screen. A click on a picture goes there, and `Escape` takes you nowhere. A tap shows nothing.

With `workspace` after `next` the row has only the windows of this workspace. With `stay` it stays without a
held key: `Tab` moves, `Enter` goes, `Escape` cancels.

```
bindsym Mod1+grave poise_window_switcher next workspace
bindsym Mod4+w poise_window_switcher next stay
```

[SETTINGS.md](SETTINGS.md#the-window-switcher) has the rest.

## The same rules everywhere

The overview and the two switchers work alike:

- While you hold a key the order is by last use, and letting go takes you to the marked one.
- `Escape` takes you back to where you started.
- Letters filter in the overview. While a key is held they do not.
- The line around the marked one and the name below it look the same, and follow your
  [colours](SETTINGS.md#the-parts-beside-the-windows).

## For panels and scripts

`poise_workspace_title <workspace> <text>` sets the name that the overview and the switcher show for
a workspace. Without a text, the workspace has its own name again. When the last word of the text is
what the key beside it says, it is left out: with `$mod+m`, "Mail m" is shown as "Mail". Poise sends
the IPC event [`poise_overview`](SWAY_PARITY.md#poises-own-events) when the overview opens or
closes, so that a panel can make room.

A lock or a [live switch](LIVE_SWITCH.md) closes the overview.
[internals/ENGINE_AND_SHELL.md](internals/ENGINE_AND_SHELL.md) explains how it is built.
