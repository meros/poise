# The look "Retro"

`poise_look retro` draws the desktop in the style of the early 1990s: grey frames, square corners, a menu
on every window. All of Poise works in it. Nothing moves on its own: every change jumps.

All shapes are drawn by the code. No pictures, fonts or names of old systems are in it.

## What you see

Sizes at scale 1.

| Part | Drawn as |
| --- | --- |
| Frame | 5 px: a line, light, the face, dark, a line. A thinner one loses the light first, then the lines |
| Title | 20 px, text of one weight, so that no title moves when the focus does. Not where the app draws its own |
| Focus | Blue and **pressed in**, so it shows without colour too. The face of the frame is blue as well |
| Focus of another screen | White and pressed in; the face of the frame is dark grey |
| `focus parent` | All its windows as with focus, and a double line around the container |
| Wants attention | Amber, with "!". Tabs too. Nothing blinks |
| Next window | The frame is white on the side where it opens |
| Tabs and stacks | Buttons, in place of the title bars. The shown one is pressed in: blue with the focus, white without |
| Signs in a title | A pin for sticky, a padlock for private, a tag for an agent, amber when it asks |
| Drag | Where it goes: white between black lines. The place it left: a thin line. Among tabs: filled blue |
| Resizing | A small box with the size, or the two shares, while the button is down. The edge under the pointer is marked |
| Zoomed window | Its frame and title keep their size |
| Overview | The mark has a white line around the blue one. Text under 7 px is left out |
| A client that has not drawn yet | An hourglass |
| No wallpaper | Dark grey-green. On an empty workspace: "No windows. Enjoy the fresh air." |

After a resize by key no box shows, as it would need a timer.

## What you do

| | |
| --- | --- |
| Drag a title | Moves the window. A tile too: it goes where the preview says ([TILED_DRAG.md](TILED_DRAG.md)) |
| Drag an edge or a corner | Resizes a floating window |
| Double click a title | A floating window fills the screen between the panels, or goes back |
| Click the box at the left | The menu. A double click closes the window |
| Right click a title or a tab, or `poise_window_menu` | The menu. The command has no default key: `bindsym $mod+space poise_window_menu` |
| Wheel over tabs, middle click on a tab | The next tab; closes it |

The menu has only what can be done to the window:

| Entry | For | What it does |
| --- | --- | --- |
| Restore | A fullscreen or maximised window | Back to its place |
| Move, Size | A floating window | It follows the pointer until the next click |
| Minimize | All but fullscreen | Sends it to the scratchpad. `scratchpad show` brings it back |
| Maximize | All but a dialog | A tile becomes fullscreen, a floating window fills the space between the panels |
| Close | All | Asks the app to close |

Mouse, finger and keys work in it: Up, Down, Return, Escape. It shows the key of your config for the
same thing.

## Settings

| Setting | In this look |
| --- | --- |
| `default_border normal <n>` | The width of the frame, once you set it. 5 before |
| `border normal\|pixel\|none` | For one window: with a title, without, and no frame |
| `font` | Size and family. Titles are always bold; the bar grows with the text |
| `title_align` | In the middle until you set it |
| `opacity`, `default_dim_inactive`, `dim_inactive` | As in Edge, but the shade is always black |

`client.*`, `corner_radius`, `blur`, `shadow_*`, `animation_*`, `titlebar_padding` and `poise_edge` are for
the other look.

## How it is made

- **A painter works in whole pixels of the screen,** `i32` (`paint.rs`). One place turns them to logical units, where a node is made.
  A line is `max(1, round(scale))` pixels: 1 at 1.25, 2 at 1.5.
- **Pixels count from the corner of the screen.** One that starts at half a pixel of its own scale gets whole lines too.
- **The nodes are a pure function** of the desktop, the sizes and the theme. `hold.rs` is the exception: the settle rule needs what
  was drawn last.
- **One node carries the place of a window, its pieces count from it.** A step of a drag writes three nodes.
- **A node says whose it is, the engine finds it.** `Look::part_at` is the one answer to what is at a point, and the shell asks nothing
  else, for tabs neither. A press on a frame or a title never reaches the window behind it.
- **The menu is the shell's** (`poise-shell-i3/src/system_menu.rs`). The look draws it.

Exact pixels hold where a window rests, also zoomed. In the pictures of the overview, and on the second screen of a window that lies
across two, lines are scaled and can be soft.

## Tests

- `tests/support/random.rs`: random windows, scales, zooms and screens. Every piece is on whole pixels; every point hits what a second,
  separate rule says stands there; no gaps; the picture does not depend on what was drawn before; a drag step writes three nodes.
- Golden pictures in `tests/goldens`, and whole-Poise tests in `crates/poise-harness/tests/look_retro.rs`.
- `look_shot.rs` in the harness takes pictures from a script, for a look by eye. It asserts nothing and does not run by itself.
