# The look "Retro"

`poise_look retro` draws the desktop in the style of the early 1990s. Every feature of Poise works in it.
This page says how it looks, how it is made, and what is left to do. Checked by an independent review on 27 December 2026.

## How it looks

Sizes at scale 1.

| Part | Drawn as |
| --- | --- |
| Frame | 5 px: a line, light, the face, dark, a line. A thinner `border` loses the light first, then the lines |
| Title | 20 px. Smooth text of one weight, so that no title moves when the focus does |
| Focus | Blue, and **pressed in**: seen without colour too. The face of the frame is blue as well |
| Focus of another screen | White and pressed in; the face of the frame is dark grey |
| `focus parent` | All its windows as with focus, and a double line around the container |
| Wants attention | Amber, with "!". Tabs too. Nothing blinks |
| Next window | The frame is white on the side where it opens |
| Tabs and stacks | Buttons. The shown one is pressed in: blue with the focus, white without |
| Signs in a title | A pin for sticky, a padlock for private, a tag for an agent, amber when it asks |
| Drag | Where it goes: white between black lines. The place it left: a thin line, below the windows. Among tabs: filled blue |
| Resizing | A small box with the size, or the two shares, while the button is down. The edge under the pointer is marked |
| Overview | The mark has a white line around the blue one. Text under 7 px is left out |
| A client that has not drawn yet | An hourglass |
| No wallpaper | Dark grey-green. On an empty workspace: "No windows. Enjoy the fresh air." |

Nothing moves on its own: every change jumps. After a resize by key no box shows, as it would need a timer.

## How it is made

- **A painter works in whole pixels of the screen,** `i32` (`paint.rs`). One place turns them to logical units, where a node is made.
  A line is `max(1, round(scale))` pixels: 1 at 1.25, 2 at 1.5.
- **Pixels count from the corner of the screen.** One that starts at half a pixel of its own scale gets whole lines too.
- **The nodes are a pure function** of the desktop, the sizes and the theme. `hold.rs` is the exception: the settle rule needs what was drawn last.
- **One node carries the place of a window, its pieces count from it.** A step of a drag writes three nodes. It wrote about 35.
- **A node says that it can be pressed, the engine finds it.** The look and the engine give the same answer. A press on a frame or a title
  never reaches the window behind it.

Exact pixels hold where a window rests, also zoomed. In the pictures of the overview, and on the second screen of a window that lies
across two, lines are scaled and can be soft.

## Left to do, after `feat/put-place-follow`

- Hover, modifier and seams ask the look whose frame is under the pointer. The wheel on tabs too.
- Tabs replace the title bars below them. Bars keep their size on a zoomed window.
- A resize cursor on the edges of a frame.
- A right click on a title or a tab, and `poise_window_menu`, open the menu. It shows only what can work.
- Settings: `default_border` when it is set, `opacity`, `dim_inactive`, the size in `font`, `title_align`.
- The prompt of an agent in the colours of the look.
- A drag of a tile's title moves the tile, without the modifier; the press focuses it (the owner, 27 December 2026). TILED_DRAG.md
  says the opposite now.
- "Minimize" in the menu sends the window to the scratchpad; `scratchpad show` brings it back. No button in the title (the same).

It does not follow `client.*`, `corner_radius`, `blur`, `shadow_*`, `animation_*` and `poise_edge`.

## Tests

- `tests/support/random.rs`: random windows, scales, zooms and screens. Every piece is on whole pixels; every point hits what a second,
  separate rule says stands there; no gaps; the picture does not depend on what was drawn before; a drag step writes three nodes.
- Golden pictures in `tests/goldens`, and whole-Poise tests in `crates/poise-harness/tests/look_retro.rs`.
- `look_shot.rs` in the harness takes pictures from a script, for a look by eye. It asserts nothing and does not run by itself.
