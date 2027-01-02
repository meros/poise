# Edge, the default look

Edge draws the desktop with thin focus rings, shadows and glass. This page explains what each of them
means, how things move, and what you can change.

![Terminals in tiles and tabs, and a floating calculator with the focus ring](assets/edge.png)

Three rules decide how everything is drawn:

1. **The edge shows the focus.** The accent colour is on the ring of one window, and on whatever the
   pointer holds.
2. **Lift shows what is loose.** Tiles lie flat. Only what floats or is being carried casts a
   shadow.
3. **Glass shows what is not a window:** titles, previews and tags. A window never has a glass
   frame.

Poise has a second look, [Retro](LOOK_RETRO.md). Choose one with `poise_look edge|retro` in the
config or as a command, with `look` under `[appearance]` in TOML, or with `poise --look`.

- [What is drawn](#what-is-drawn)
- [Title bars](#title-bars)
- [What the config changes](#what-the-config-changes)
- [Light and dark](#light-and-dark)
- [Motion](#motion)

## What is drawn

Sizes are logical pixels. The colours of `client.*` are named as in sway.

| Part | Drawn as |
| --- | --- |
| Border | 2 px, always reserved, so the focus never resizes a window. Outer radius 16, inner 14, circular |
| Focused | 2 px ring in `client.focused` child_border, and a 1 px line outside it in the other tone: white 60 % round a dark ring, black 45 % round a light one. The line lies in the gap and takes no room |
| Unfocused | 1 px hairline at the content's edge and a faint rim inside it |
| Focused on another screen | The ring in `client.focused_inactive` child_border at 78 % |
| Lone window | No ring, while it is the only window on screen |
| Fullscreen | Nothing at rest. On the way in and out, lines, corners and shadow follow the window |
| Urgent | Ring in `client.urgent` child_border: two breaths of 1.1 s, then steady. Its tab has a red dot and semibold red text |
| Next window | The ring is 4 px wider on the side where the next window opens, in the colour of `client.focused` indicator, for 1.4 s after you chose the side |
| `focus parent` | One ring round the container, its colour at 62 % in the gaps. The windows keep hairlines |
| Tabs | A glass capsule 32 high, 2 above the window, with pills 24 high. The active one has a neutral fill, and is semibold when its group has the focus. A stack has one row for each window |
| Title bar | As high as the tabs, in one shape with the window. The title is semibold with the focus and quieter without it. Maximise and close are as high as the bar and at least 28 wide |
| Floating | Shadow 0 8 26 at 26 % and 0 1 3 at 22 %. The pointer can take its edges 6 px outside the border |
| Carried, moving, from the scratchpad, picked in the overview | Shadow 0 22 60 at 42 % and 0 2 6 at 20 % |
| Snap preview | Glass at the exact target, 24 % accent, with a 2 px accent line |
| Resize | A capsule on the held edge and a tag with the size. After a resize key, for 600 ms |
| Edge between tiles | After 80 ms under the pointer: a capsule in the colour of text, 96 long, or 56 where two edges meet. Held: in the accent colour, with a line along the whole edge and a tag with the share of each side |
| Sticky | A small glass pin in the middle of the top edge |
| AI agent | A glass tag at the bottom right. When it needs you, also a steady warning ring |

The glass of titles is the material that `poise_style title "material <name>"` names, else that of
`layer_effects "tab-strip"`, so that titles can match your bar. Without them it is a built-in one.
`poise_style title` also sets colours, corners, edge and font, and `title.current` and `title.focused` those of
the tab that shows, as in the first line without the focus and in the second with it:

```
poise_style title.current "fill #504945"
poise_style title.focused "fill #689d6a; text #1d2021"
```

Pins, notices, labels and tags take their colours, shape and font from
[`poise_style`](SETTINGS.md#the-parts-beside-the-windows).

## Title bars

A floating window has a title bar with buttons to maximise and close, if its app leaves the bar to
Poise. The app decides once, with `xdg-decoration`, or as GTK does with KDE's `server-decoration`:

| The app | Floating | Tile |
| --- | --- | --- |
| Asks Poise for a bar or leaves it open (Alacritty, GTK apps without a header bar, most X11 apps) | Poise's bar | None |
| Wants its own bar, or never asks (Chrome, GTK apps with a header bar) | Its own | Its own |

There is never more than one bar, and the content keeps its size when a window starts to float,
fills the screen or goes back. In a group the tabs are the titles, and in fullscreen there is none.

Press the bar to focus, raise and move the window, and double click it to maximise. `border pixel`
takes the bar away, `border none` the ring as well, and `border normal` brings both back.
`default_floating_border` does the same for all floating windows. The bar keeps its height when the
window is zoomed. When it comes or goes, the title and the buttons are one strip with it, which
slides out from under the upper edge of the window and back behind it.

## What the config changes

Edge uses its own values only where the config says nothing. If you bring a sway config, leave out
`default_border`, `corner_radius`, `titlebar_padding` and the `shadow_*` lines to get the look as
designed. Home Manager writes a `default_border` at the top of its sway config.

If sway needs those lines too, give Poise a file of its own: it reads `~/.config/poise/config`, in
the same syntax, before `~/.config/sway/config`.

| Directive | In this look |
| --- | --- |
| `client.*` | The ring, the ring on other screens, the urgent ring, and the side where the next window opens. Title backgrounds are glass, unless `poise_edge tabs solid` lets them take border, background and text |
| `default_border` | Width of the ring |
| `border none`, `border pixel [<n>]`, `border normal [<n>]` | For one window: no ring; a ring, with this width or that of `default_border`; the same with a title bar when it floats |
| `corner_radius`, `smart_corner_radius` | Outer radius; square corners for a window that fills the screen |
| `default_dim_inactive`, `dim_inactive_colors.*` | A colour over the content of windows without the focus. It fades with the ring |
| `opacity` | Window, ring, lines and shadow together. The blur behind stays whole |
| `font` | Titles and tags |
| `titlebar_padding` | Height of tabs and title bars, as in sway, and the room beside the text. Without it, 32 high |
| `title_align` | As in sway. Without it, centred |
| `shadows disable` | No shadows |
| `shadow_blur_radius`, `shadow_offset`, `shadow_color`, `shadow_inactive_color` | One shadow of that shape under every loose window, instead of the two above |
| `animation_duration_ms` | Time to open. Closing takes two thirds. `0` stops all motion |

What sway and SwayFX have no name for is in `poise_edge { ... }`: a ring for a lone window, how long
the mark for the next window stays, thin lines, light or dark tone, corner shape, shadows under
tiles, solid titles, and the time of each animation. [SETTINGS.md](SETTINGS.md#the-look-edge) lists
the keys, their values and defaults. Everything here also works as a command.

A setting that is off costs nothing: nothing is drawn for it. There are no gradients, custom
shaders, curves or springs, on purpose.

## Light and dark

Edge reads whether the desktop is light or dark from `client.unfocused` child_border. A light colour
gives dark text on titles, and the other way round. `poise_edge tone light|dark` sets it yourself.

A panel or script can change the colours while Poise runs, by sending `client.focused`,
`client.focused_inactive`, `client.unfocused` and `client.urgent` as commands, and
`layer_effects "tab-strip"` for the glass. [Posture](https://github.com/meros/posture) does so when
the desktop turns light or dark. Each command takes the same colours as in the config:
`<border> <background> <text> [<indicator> [<child_border>]]`.

Rings, lines, titles, tags and previews fade to the new colours together in 500 ms. A second change
on the way turns round where the colours are.

The colours stay over a live switch and a crash. A `reload` puts those of the config back, as in
sway, and sends the `workspace` event with `change: reload`, so that the panel can send its own
again.

## Motion

Animations show where a window went. Nothing moves while the desktop is at rest.

- **Windows** open from 96 % of their size in 300 ms, and close in 200 ms. Everything that moves to
  a new place does so on a spring that never bounces.
- **The focus** changes at once. The ring fades in 150 ms where it is and never flies from one
  window to the next. Another tab shows in one frame.
- **A window that leaves its tab group** for a tile of its own opens in that tile, if it was behind another
  tab, and one that goes behind a tab closes where it was. Only what is seen before and after glides.
- **What hides comes back the same way**, backwards: as long, and through the same sizes. That goes for a
  tab and for the scratchpad. Called back halfway, a window turns round where it is.
  Where a panel has a mark for it ([PANELS.md](PANELS.md#put_away_marks)), it goes there from the screen and
  comes out of it, in half as long again.
- **A new layout** starts when the apps have drawn their new sizes, or after
  [`settle_hold_ms`](SETTINGS.md#settings-that-only-poise-has). Windows, titles, borders and corners
  then move together. Content is never stretched.
- **Another workspace** comes forward in its place, from 94 % of its size, while the old one steps
  back and fades. Nothing slides in from a side, because workspaces are not left or right of each
  other. Only a swipe moves them sideways, with your fingers. Keys go to the new workspace at once.
- **Panels stay in place** in all of this. A workspace with something fullscreen comes and goes above
  them, and every other one below them. Behind a translucent window they fade once it covers them.
- **The overview and the workspace switcher** bring in what was out of sight from its place in the grid
  or the row, whatever showed it before. What you still see goes on from where it is.
- **A workspace that moves to another screen** travels there as one sheet, above everything else.
  What the target showed steps back below it, and what the source shows next comes forward.
- **The mark for the next window** appears when you choose a side with `split` or
  `layout toggle split`. The side of the ring swells and settles back, and moves round the corner if
  you choose another. It goes when the focus or layout changes.

`poise_edge { animation move off }` makes a change of place or workspace a cut, and
`animation_duration_ms 0` turns off all motion, as does
[`poise_reduced_motion on`](SETTINGS.md#reduced-motion), which keeps the times you set.

The look is the crate `crates/poise-look-edge`.
[internals/ENGINE_AND_SHELL.md](internals/ENGINE_AND_SHELL.md) explains how looks work.
