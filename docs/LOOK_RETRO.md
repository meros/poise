# The look "Retro": design

A proposal, 27 December 2026. Audited on 4cc8ef61 in a headless Poise at scale 1, 1.25, 1.5 and 2, one and two screens.
Goal: every feature of Poise works and is readable in it, it looks good on purpose, and it keeps its humour.

## What the audit found

| | Finding |
| --- | --- |
| **Broken** | At scale 1.5 frames are solid black and the box glyph sticks to its edge: lengths are compared as fractions |
| | Hits fall through titles and borders: with `focus_follows_mouse` the title of a floating window focuses the window under it, and modifier+drag there picks that one up |
| | The menu cannot be used by keyboard (fixed on `feat/put-place-follow`), and no key opens it |
| | A tile cannot be dragged by its title. The wheel does nothing on tabs (Edge switches tabs) |
| **Missing** | An urgent window or tab, `focus parent`, the focus of another screen, where the next window opens, sticky, an agent's badge, a private window, the size or share while resizing, `opacity`, `dim_inactive`, the size in `font`, `title_align`: nothing is drawn |
| **Ugly** | Titles have hard edges and uneven gaps ("Columnc"). Tabs repeat the title below them |
| | White titles on white pages; a grey desktop behind grey frames; frames are flat, not raised |
| | Drop places, the place that was left and snapping are the same hairline. The mark in the overview is dark blue on a dark wallpaper |
| | A title in a zoomed or scaled window is 5 to 9 px high. "Minimize" is in the menu and never works |
| | The prompt of an agent has Edge's colours |
| **Works** | Tiles, stacks and nested tabs, dwindle, strip, master-stack, floating, fullscreen, scratchpad, borders, tiled drag, snapping, overview with search and drag, swipes, wallpaper, panels, popups, private windows, lock, config errors, changing the look, the menu by mouse and touch, held windows |

## One idea: draw in the pixels of the screen

Today every length is a fraction of a logical pixel that is rounded in many places. Instead:

- **A painter works in whole pixels of the screen,** `i32`. It turns to logical units in one function, when it makes a node.
  So a line is a line at every scale and there is nothing left to round or compare.
- **What is drawn is `pieces(desktop, metrics, theme) -> [piece]`,** a pure function. The menu, the overview and the previews use the same
  painter. `snap`, `snap_len`, `snap_rect`, `whole` and `unit` go, and so do three copies of "a box with a line around it".
- **A piece has its meaning with it,** as the hit tag of its scene node. The map from node to meaning goes. The engine's own hit test sees
  the same tags, so nothing falls through.
- **The offset of a space is whole pixels too,** so a strip or a swipe never puts a frame between two.

`hold.rs` stays as it is: it remembers what was drawn last, because the settle rule needs that. It is the one exception to "pure".

## How it looks

Sizes at scale 1.

| Part | Drawn as |
| --- | --- |
| Frame | 5 px: line, light, face, dark, line. So it is raised. Notches at the corners where it can be resized |
| Resize | Floating windows also take a press 4 px outside the frame: 9 in all |
| Title | 20 px, more for a larger `font`. Smooth text, 13 px |
| Focus | Dark blue, bold white text, **and ridges** on both sides of the title. Seen without colour |
| No focus | Grey as the frame, black text of normal weight, no ridges |
| Focus of another screen | Dark grey, white text, no ridges |
| `focus parent` | All its titles as with focus, and a double line around the container |
| Urgent | Amber, black bold text, and a sign with "!" at the left. Tabs too. Nothing blinks |
| Next window | The frame is dark blue on the side where it opens |
| Tabs | Buttons. The active one is pressed in, and blue with ridges when it has the focus. The box of the menu is on it |
| Signs in a title | A pin for sticky, a padlock for private, a tag for an agent, amber when it asks |
| Drag | Where it goes: 4 px, black and white. The place it left: a thin line. Its title among tabs: a filled blue one |
| Resizing | A small box in the middle with the size, or the two shares for an edge between tiles, while the button is down |
| Overview | The mark has a white line around the blue one. Text that would be under 7 px is left out |
| Desktop without a wallpaper | A dark grey-green, so that frames stand out |
| Prompts and notices | One style, `NoticeStyle`, also for an agent's request |
| Empty workspace without a wallpaper | In the corner: "It is now safe to open a window." |

**Settings.** Retro follows `default_border`, `border`, `opacity`, `dim_inactive`, `hide_lone_tab`, `title_align` and the **size** in `font`. It
does not follow `client.*`, `corner_radius`, `blur`, `shadow_*`, `animation_*` and `poise_edge`: SETTINGS.md says so.

## Behaviour (after `feat/put-place-follow`)

- A press on the title of a tile drags the tile. The wheel over tabs switches them: both read `Look::part_at`, for every look.
- `poise_window_menu` opens the menu of the focused window. It has no default key. The menu shows only what can ever work there.
- Minimise: the owner decides.

## Tests

1. **Random desktops, scales 1 to 3 with fractions:** each piece is on whole pixels; the middle of each visible piece hits what it means, also
   through the engine's hit test; pieces of a frame leave no gap; drawing twice writes nothing.
2. **Golden pictures** at scale 1, 1.5 and 2: focus states, urgent, tabs in stacks, signs, drag, menu, overview.
3. **In a whole Poise:** the menu by keyboard, mouse and touch; hover and modifier drag on a title; dragging a tile by its title; the wheel on tabs.

## What does not get simpler

- More is drawn: a focused title has about 12 more nodes for its ridges.
- `hold.rs`, see above.
- A tab that has the menu's box is a second place for it.
