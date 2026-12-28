# Pins

A pin is a small live picture of a workspace, or of a part of a window, that stays in sight while you
work somewhere else: a video, a build, a call.

```
bindsym $mod+p poise_pin
bindsym $mod+Shift+p poise_pin tuck
```

`poise_pin` pins the workspace you are on, and once more takes the pin away.

- [What you see](#what-you-see)
- [With the pointer](#with-the-pointer)
- [Commands](#commands)
- [Settings](#settings)
- [For a panel](#for-a-panel)
- [What pins stay out of](#what-pins-stay-out-of)
- [How it works](#how-it-works)

## What you see

- **Only what you do not see anyway.** A pin hides while its workspace is on a screen. A new one shows
  itself for 1.6 seconds even so, so that you see where it lives.
- **The pins are on the screen with the focus,** in one corner, the oldest nearest to it. One that you
  moved stays on its screen. While that screen is unplugged it goes with the others, and it is back in
  its place when the screen is.
- **A workspace** is shown whole, without the empty space around its windows.
- **A part of a window** goes with the window, whatever workspace it is on.
- A pin goes away with its workspace or its window.
- It plays at full speed, whatever its size.

## With the pointer

| | |
| --- | --- |
| Click | Goes to the workspace, or to the window |
| Drag | Moves the pin, also to another screen. Escape gives it back |
| Right or middle click, or × | Takes the pin away |
| "Follow focus", on a pin that you moved | It goes with the others again |

A finger does the same as the left button.

## Commands

| Command | What it does |
| --- | --- |
| `poise_pin [on\|off\|toggle] [<workspace>]` | Pins the workspace, or the one with the focus. Without a word: `toggle` |
| `poise_pin region <x> <y> <w> <h>` | Pins this part of the window with the focus, or of the one that criteria name. Each is a fraction of the window from `0` to `1`: `0.5 0 0.5 1` is its right half |
| `poise_pin tuck [on\|off\|toggle]` | Takes all pins out of sight and brings them back. None is unpinned |
| `poise_pin remove <key>`, `go <key>`, `follow <key>` | What the pointer does, for the pin with that key |

`poise_undo` leaves pins alone.

## Settings

| Setting | Values | Default |
| --- | --- | --- |
| `poise_pin_size` | `small`, `medium`, `large`: at most 320 x 200, 400 x 250 or 520 x 325 | `medium` |
| `poise_pin_corner` | `top_left`, `top_right`, `bottom_left`, `bottom_right` | `bottom_right` |

Both work as commands too. In TOML they are `size` and `corner` under `[pins]`.

## For a panel

The feature is `pins` in [`poise_features`](PANELS.md#pins). Send the commands above, and subscribe
to `poise_pins` for what there is.

## What pins stay out of

- **The lock:** no pin is drawn, and their windows get no frames for them.
- **Screen shares:** a [private window](PRIVATE_WINDOWS.md) in a pin is covered, and so is the name of
  its app. All else of a pin is on your screen, so it is in a share of the screen.
- **A picture of one window** never has a pin in it that is over the window.
- **A fullscreen window** covers them, as it covers a bar.
- **The overview, the [switcher](SETTINGS.md#the-workspace-switcher), and a panel that shows other
  workspaces** (`workspace_transform`): pins make room until the desktop is back.

They stay over a live switch and after a crash.

## How it works

`poise-wm/src/pins.rs` keeps which pins there are, and is the command. `poise-shell-i3/src/pins.rs`
says where they stand, draws the card and takes the pointer. The windows in a pin are
[views that the engine draws](ENGINE_AND_SHELL.md#windows-in-a-panel), as in a panel: nothing is
copied. A pin of windows that stand still costs nothing, and a new picture in one rebuilds nothing.
`pinned` and `pinned_ten` in the [baseline](PERFORMANCE.md) count what one costs.
