# Pins

A pin keeps a workspace, or a part of a window, in sight as a small live picture while you work somewhere
else: a video, a build, a call.

```
bindsym $mod+p poise_pin
bindsym $mod+Shift+p poise_pin tuck
```

The first key pins the workspace you are on, and pressed again takes the pin away. The second hides all
pins and brings them back.

## What you see

- **Pins stand in one corner** of the screen that has the focus, the oldest nearest to the corner. One
  that you moved stays where you put it. If its screen is unplugged it joins the others, and it returns
  with the screen.
- **A pin hides while you can see its workspace anyway.** A new one shows for a moment even so, to tell
  you where it will be.
- **A pinned workspace** is shown whole, without the empty space around its windows.
- **A pinned part of a window** follows the window to any workspace.
- **A pin plays at full speed** at any size, and goes away with its workspace or window.

## With the pointer

| | |
| --- | --- |
| Click | Go to the workspace or the window |
| Drag | Move the pin, also to another screen. Escape puts it back |
| Right click, middle click, or × | Take the pin away |
| "Follow focus", on a pin that you moved | Let it stand with the others again |

A finger does the same as the left button.

## Commands

| Command | What it does |
| --- | --- |
| `poise_pin [on\|off\|toggle] [<workspace>]` | Pins a workspace, by default the one with the focus. Without a word: `toggle` |
| `poise_pin region <x> <y> <w> <h>` | Pins a part of the focused window, or of the one that criteria name. Each number is a fraction of the window: `0.5 0 0.5 1` is its right half |
| `poise_pin tuck [on\|off\|toggle]` | Hides all pins or brings them back |
| `poise_pin remove <key>`, `go <key>`, `follow <key>` | What the pointer does, for the pin with that key |

`poise_undo` does not affect pins. Bars and scripts get the keys, and a list of all pins, from the event
[`poise_pins`](PANELS.md#pins).

## Settings

| Setting | Values | Default |
| --- | --- | --- |
| `poise_pin_size` | `small`, `medium`, `large`: at most 320 x 200, 400 x 250 or 520 x 325 | `medium` |
| `poise_pin_corner` | `top_left`, `top_right`, `bottom_left`, `bottom_right` | `bottom_right` |

Both also work as commands. In TOML they are `size` and `corner` under `[pins]`.

## Where pins do not show

- **On the lock screen.** No pin is drawn, and pinned windows get no frames for it.
- **Over a fullscreen window,** which covers them as it covers a bar.
- **In the [overview](OVERVIEW.md) and the workspace switcher,** or while a panel shows other workspaces
  with `workspace_transform`.
- **In a picture of a single window** that has a pin over it.

A share of the whole screen includes your pins. A [private window](PRIVATE_WINDOWS.md) is covered in them
too, and so is the name of its app.

Pins survive a [live switch](LIVE_SWITCH.md) and a crash, in their place.
