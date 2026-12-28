# Retro

Retro draws the desktop in the style of the early 1990s: grey frames, square corners, and a title
bar with a menu on every window. Nothing is animated; every change jumps. All of Poise works in it.

Turn it on with `poise_look retro`, in the config or as a command. `poise_look edge` goes back to
[Edge](LOOK_EDGE.md).

Everything is drawn by code. It uses no pictures, fonts or names of old systems.

![Four tiles with grey frames and title bars, the focused one blue](assets/look-retro.webp)

## Mouse

| Do this | To |
| --- | --- |
| Drag a title | Move the window. A tile goes where [the preview says](LAYOUTS.md#dragging-a-tile) |
| Drag an edge or a corner | Resize a floating window |
| Double click a title | Let a floating window fill the screen between the panels, or go back |
| Click the box at the left of a title | Open the menu. A double click closes the window |
| Right click a title or a tab | Open the menu |
| Turn the wheel over tabs | Go to the next tab |
| Middle click a tab | Close it |

## The window menu

`poise_window_menu` opens the menu of the focused window. It has no default key:

```
bindsym $mod+space poise_window_menu
```

The menu holds only what can be done to that window, and shows the keys your config has for the same
things. It works with mouse, finger, and Up, Down, Return and Escape.

| Entry | For | What it does |
| --- | --- | --- |
| Restore | A fullscreen or maximised window | Puts it back in its place |
| Move, Size | A floating window | It follows the pointer until the next click |
| Minimize | All but fullscreen windows | Sends it to the scratchpad. `scratchpad show` brings it back |
| Maximize | All but dialogs | Makes a tile fullscreen. A floating window fills the space between the panels |
| Close | All | Asks the app to close |

## How to read it

Sizes are at scale 1.

| Part | Drawn as |
| --- | --- |
| Frame | 5 px: a line, light, the face, dark, a line. A thinner frame loses the light first, then the lines |
| Title | 20 px, always bold, so that it does not shift with the focus. None where the app draws its own |
| Focus | Blue and **pressed in**, so it can be seen without colour too. The face of the frame is blue as well |
| Focus on another screen | White and pressed in, with a dark grey face |
| `focus parent` | All its windows as with focus, and a double line around the container |
| Wants attention | Amber, with "!", on tabs too. Nothing blinks |
| Next window | The frame is white on the side where it opens |
| Tabs and stacks | Buttons in place of the title bars. The shown one is pressed in: blue with the focus, white without |
| Signs in a title | A pin for sticky, a padlock for private, a tag for an AI agent, amber when it asks |
| Dragging | White between black lines where the window goes, a thin line where it came from, filled blue among tabs |
| Resizing with the mouse | A small box with the size, or with the share of each side. The edge under the pointer is marked |
| Zoomed window | Frame and title keep their size |
| Overview | The mark has a white line around the blue one. Text under 7 px is left out |
| An app that has not drawn | An hourglass |
| No wallpaper | Dark grey-green. An empty workspace says "No windows. Enjoy the fresh air." |

Lines are always whole pixels of the screen, so they are sharp at any scale. In the overview, and on
the second screen of a window that lies across two, they are scaled and can be soft.

## Settings

| Setting | In this look |
| --- | --- |
| `default_border normal <n>` | Width of the frame. 5 until you set it |
| `border normal\|pixel\|none` | For one window: with a title, without one, or without a frame |
| `font` | Size and family. The bar grows with the text |
| `title_align` | Centred until you set it |
| `opacity`, `default_dim_inactive`, `dim_inactive` | As in Edge, but the shade is always black |

`client.*`, `corner_radius`, `blur`, `shadow_*`, `animation_*`, `titlebar_padding` and `poise_edge`
have no effect here.

The look is the crate `crates/poise-look-retro`.
