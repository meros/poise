# The look "Edge, lift, glass"

The default look.

![A terminal, a calculator and the look edge](assets/edge.png)

`poise_look retro` in a sway config, `[appearance] look = "retro"` in TOML, or `poise --look retro`
chooses the other one: [Retro](LOOK_RETRO.md), in the style of early 1990s desktops, with grey frames, a title bar
and a system menu on every window. Until 0.9.0 it was called `win31`, and that name still works.

`poise_look` is also a command (`swaymsg poise_look retro`, a key binding): the other look draws
from the next frame, and stays over a live switch or a crash until the config names a new look and
is reloaded.

## Three rules

1. **The edge says who has the focus.** Accent colour is on one window's ring, and on what
   the pointer holds.
2. **Lift says what is loose.** Tiles lie flat; only what floats or is carried casts a shadow.
3. **Glass says what is not a window**: titles, previews, tags. A window never has a glass frame.

## What is drawn

Sizes are logical pixels.

| Part | Drawn as |
| --- | --- |
| Border | 2 px always reserved, so the focus never resizes a client. Outer radius 16, inner 14, circular |
| Focused | 2 px ring in `client.focused` child_border, and a 1 px line outside it in the other tone: white 60 % round a dark ring, black 45 % round a light one. It lies in the gap and takes no room |
| Unfocused | 1 px hairline at the content's edge and a faint rim inside it |
| On another output | The ring in `client.focused_inactive` child_border at 78 % |
| Lone window | No ring, while it is the only window on screen |
| Fullscreen | Nothing at rest. On the way in and out, lines, corners and shadow go as far as the window has come |
| Urgent | Ring in `client.urgent` child_border: two breaths of 1.1 s, then steady. Its tab has a red dot and semibold red text |
| Next window | The ring is 4 px wider on the side where it opens, and grows from one width to the other round the corners. What is wider has the colour of `client.focused` indicator. For 1.4 s after the user chose the side |
| `focus parent` | One ring round the container, its colour at 62 % in the gaps; the windows keep hairlines |
| Tabs | A glass capsule 32 high, 2 above the window; pills 24 high. The active one has a neutral fill and is semibold when its group has the focus. Stacked: one row for each window |
| Title bar | On a floating window whose app leaves it to Poise. As high as the tabs, in one shape with the window: its corners are the bar's. The title is semibold with the focus and quieter without it; a private window has the title that its tab would have. Maximise and close are as high as the bar and at least 28 wide |
| Floating | Shadow 0 8 26 at 26 % and 0 1 3 at 22 %. The pointer can take its edges 6 px outside the border |
| Carried, moving, scratchpad, picked in the overview | Shadow 0 22 60 at 42 % and 0 2 6 at 20 % |
| Snap preview | Glass at the exact target, 24 % accent, a 2 px accent line |
| Resize | A capsule on the held edge and a tag with the size; after a resize key for 600 ms |
| Edge between tiles | Under the pointer for 80 ms: a capsule in the colour of text, 96 long, 56 where two edges meet. Held: in the accent colour, with a line on all of the edge and a tag with the share of each side |
| Sticky | A small glass pin in the middle of the top edge |
| Agent | A glass tag at the bottom right; when it needs the user, also a steady warning ring |

Whether the desktop is light or dark is read from `client.unfocused` child_border. The glass is the
material of `layer_effects "tab-strip"`, else of `"posture-bar"`, else of `"swaypplet-bar"` (the bar
of a panel this look goes with, under its new and its old name), else a built-in one.

## Light and dark

Posture runs `client.focused`, `client.focused_inactive`, `client.unfocused` and `client.urgent`
as commands when the desktop turns light or dark, and `layer_effects "tab-strip"` for the glass of
the titles. Each command takes the colours that the config directive takes:
`<border> <background> <text> [<indicator> [<child_border>]]`; one that cannot be read gives an
error and changes nothing.

Every colour goes to the new one in 500 ms, on the curve and over the time of Posture's own
panels: rings, lines, titles, tags and previews. A workspace that is hidden meanwhile is as far as
the rest when it comes. A second switch on the way turns round where the colours are. The rings and
lines are mixed in Oklab, the text and glass in sRGB, as a cross-fade of two pictures of them would
be.

The colours stay over a live switch and a crash. A `reload` puts the config's own back, as in sway,
and tells clients so (the `workspace` event with `change: reload`): Posture then sends its own
again.

## Motion

Windows open from 96 % in 300 ms and close in 200, a ring or a pill changes in 150 ms and a window
is lifted in 300. Its shadow fits it all the way: only the window is on a spring, never how far the
shadow reaches. A ring fades where it is; it never flies from one window to the next. Another tab
shows in one frame. A window that leaves its place behind a tab for a tile of its own opens in that
tile, and one that goes behind a tab closes where it was; only what is seen before and after glides.
Nothing moves once a change is over, urgent rings and agents' tags included.
Client content is never stretched ([ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md#never-stretch)).

While apps draw their new sizes, all of the geometry waits: the windows, their titles, borders and
corners, and the scroll of the workspace. Then all start together, on one spring. What says where the
focus is (the ring's colour, the dim and the shadow) never waits. A window that is zoomed keeps its
place, border and corners on screen while its content grows or shrinks.

A workspace that goes to another screen (`move workspace to output`) is one motion of three parts:

- **The workspace** travels as one sheet, above everything else. Nothing else crosses the edge
  between the screens.
- **What the target showed** stays on its screen, steps back to 94 % and fades out below the sheet.
- **What the source shows next** was below the sheet, so it does the same the other way round.

All three start in one frame, once the apps have drawn their new sizes (or `settle_hold_ms` has
passed), and run on the spring of `animation move`. The wallpaper and the panels stand still, and a
screen with nothing below shows its wallpaper. Clicks go to where the workspace arrives. Called back
midway, it turns round from where it is.

A switch of workspace on one screen is the same without the part that travels. What showed steps
back to 94 % and fades out, and what shows now comes up from there in its place. No workspace is to
the left or right of another one, so nothing comes from a side.

- Both start in one frame, on the spring of `animation move`. Another switch on the way goes on from
  where they are.
- The wallpaper, the panels and sticky windows stand still.
- Keys go to the new workspace at once, and what leaves takes no clicks. With
  `focus_follows_mouse` the pointer cannot take the user back.
- Fingers do move the workspaces sideways, and that ends as it began. The overview and
  `workspace_transform` have their own way too.

`poise_edge { animation move off }` makes both a cut. The code is in
`crates/poise-look-edge/src/passage.rs`.

Where the next window opens shows when the user chooses the side (`split`, `layout toggle split`),
also when it is the side it was already, and not again until then: while the user works, it is
away. The side of the ring swells and settles back on the spring that the windows move with, and
another side takes over round the corner, from wherever the first one is. When the focus or the
layout changes it goes early; when the next window opens, it goes along with the edge that makes
room. It is the ring itself, so it is always where the window is. A lone window has a ring for as
long as it shows. Without animations it comes and goes in one frame.

## Title bars

The app decides once, with `xdg-decoration`, and Poise answers by that alone:

| The app | Floating | Tile |
| --- | --- | --- |
| Asks for a bar from Poise, or leaves it open (Alacritty, most X11 apps) | Bar of Poise | None |
| Wants its own bar, or never asks (Chrome, GTK 4) | Its own | Its own |

So there is one bar at most, and the content keeps its size when a window starts to float, fills the
screen or goes back. In a group the tabs are the titles, and in fullscreen there is none.

- Press the bar to focus, raise and move the window. A double click maximises it.
- `border pixel` takes the bar away, `border none` the ring too, `border normal` gives both back;
  `default_floating_border` does it for all.
- The bar has one height on the screen, also when the window is shown zoomed.
- When it comes or goes, it grows out of the content or back into it on the same way as the window. It is
  a part of the window's geometry (`Hold::Title` in `crates/poise-scene/src/frame.rs`), and content and bar
  are cut out of one round shape, so nothing shows between them.

`WmState::frame_at_rest` says which frame a window has, and `LookMetrics::content_rect` how much
room that takes. `edge/bar.rs` has one list of the parts of a bar, for drawing and for the pointer.

## What the config changes

The look's values hold only where the config says nothing. Every line here also works as a command.

| Directive | In this look |
| --- | --- |
| `client.*` | Ring, quiet ring, urgent ring and the side where the next window opens, as above. Title backgrounds are glass, but for `poise_edge tabs solid`, which takes border, background and text |
| `default_border` | Width of the ring |
| `border none`, `border pixel [<n>]`, `border normal [<n>]` | Takes the ring of one window away; gives it back, with its own width or that of `default_border`; the same with a title bar when it floats |
| `corner_radius`, `smart_corner_radius` | Outer radius; square corners for a window that fills the screen |
| `default_dim_inactive`, `dim_inactive_colors.*` | A colour over the content of windows without the focus. It comes and goes with the ring |
| `opacity` | Window, ring, lines and shadow together. The blur behind it stays whole |
| `font` | Titles and tags |
| `titlebar_padding` | Height of the tabs and title bars, as in sway, and the room beside the text. Without it 32 |
| `title_align` | As in sway. Without it, centred |
| `shadows disable` | No shadow at all |
| `shadow_blur_radius`, `shadow_offset`, `shadow_color`, `shadow_inactive_color` | One shadow of that shape under every loose window, instead of the two above |
| `animation_duration_ms` | Time to open; closing takes two thirds. `0` stops all motion |

`poise_edge { ... }` holds what no other compositor has a name for:

| Key | Default | What it changes |
| --- | --- | --- |
| `lone_ring` | `off` | A window that is alone has its ring too |
| `next_window` | `1400` | How long the mark for the next window stays, `off`, or `always` |
| `lines` | `on` | `off` leaves only the ring: no line outside it, no hairline and no rim |
| `tone` | `auto` | `light` or `dark` instead of reading it from `client.unfocused` |
| `corner_shape` | `circle` | `squircle`, or the number of the curve |
| `shadows_under` | `loose` | `all`: tiles have the shadow of a floating window |
| `tabs` | `glass` | `solid`: titles as sway colours them |
| `open_scale` | `0.96` | Size at the start of opening and the end of closing |
| `animation open\|close\|move\|ring` | `300`, `200`, a spring, `150` | A time in ms, or `off` |

All values are in [SETTINGS.md](SETTINGS.md#the-look-edge). A setting that is off costs nothing: no
node is drawn for it and no frame is made. When a time is set to `off` in the middle of a motion,
the motion is at its end in the next frame.

Left out on purpose: gradients, shaders, curves and springs of your own, and strengths of single
lines. Times for lift, breathing and the change from light to dark have no setting either; they stop
with `animation_duration_ms 0`.

For the look as designed, leave out `default_border`, `corner_radius`, `titlebar_padding` and the
`shadow_*` lines.

A config shared with sway can keep them: Poise reads `~/.config/poise/config`, in sway's syntax,
before `~/.config/sway/config`, so it can have a file without them. Note that home-manager writes a
`default_border` of its own at the top of its sway config.

## In the code

`crates/poise-look-edge` draws it: `edge.rs` and `edge/` the rings, titles and shadows,
`reconciler.rs` and `reconciler/` where the windows go and the cross-fades, `settle.rs` the settle rule,
`opening.rs` where the next window opens.
`AppearanceConfig::for_look` holds the defaults.
`crates/poise-harness/tests/edge_shot.rs` makes pictures of it from a sway config.

A see-through line carries its strength as the opacity of its node, not in its colour: opacity is
blended in sRGB as clients do it, a colour's alpha in linear light.
