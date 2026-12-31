# Interfaces for panels

For people who write a bar, a launcher, a lock screen or another part of a desktop. Poise speaks
[sway's IPC](SWAY_PARITY.md) and the usual Wayland protocols, so a panel made for sway runs as it
is. This page covers what Poise offers beyond that, and how a panel finds out whether it is there.

[Posture](https://github.com/meros/posture) uses these interfaces, and any other panel can too.

- [Ask what is there](#ask-what-is-there)
- [When to ask again](#when-to-ask-again)
- [The features](#the-features)
- [Wayland protocols](#wayland-protocols)
- [What Poise does not have](#what-poise-does-not-have)

## Ask what is there

The answer to `GET_VERSION` has a list of names, `poise_features`:

```
$ swaymsg -r -t get_version
{ "human_readable": "poise <version>", "variant": "poise", ...,
  "poise_features": ["layer_effects", "liquid_glass", "tab_strip", ...] }
```

- **A name in the list is a promise:** what [the features](#the-features) say about it holds.
- **Without a name there is no promise.** Sway's answer has no `poise_features` at all. The command
  may exist all the same, as SwayFX has some of them.
- **Ask for the name, not the version,** and do not try a command to see whether it fails.
  `layer_effects` with an unknown effect succeeds, as in SwayFX.
- **A name never changes its meaning.** Every addition gets another name, even a parameter for a
  command that exists. Skip names you do not know.

## When to ask again

Poise can be replaced by a newer or older build while your panel runs: see
[LIVE_SWITCH.md](LIVE_SWITCH.md). Your windows and your connection to `SWAYSOCK` stay open, so
nothing else tells you.

Subscribe to `workspace`. The event with `"change": "reload"` comes after every switch, after a
crash that Poise came back from, and after a `reload` of the config. Each time:

1. Send `GET_VERSION` again on the same connection. The build that runs now answers.
2. Send your `layer_effects` and your colours (`client.focused` and the like) again. They stay over
   a switch, but a `reload` can take them away. Sending them twice changes nothing.

If your connection closes instead, a request was lost while Poise was replaced. Connect to
`SWAYSOCK` again and ask.

## The features

Send commands over IPC, as `swaymsg` does. Quote a namespace that has spaces.

### `layer_effects`

`layer_effects "<namespace>" "<effect> <value>; <effect> <value>"` sets how your layer surfaces with
that namespace look.

- Each command adds to what the namespace has. Effects that you do not name stay as they are.
- An unknown effect makes the whole command do nothing. It succeeds, with a `warning` in the reply.
- A value that does not fit makes the whole command fail.
- A config can hold the same as a block. The command wins over it until a `reload`.

| Effect | Value | Example |
| --- | --- | --- |
| `blur` | `enable` or `disable`: what is behind the surface is blurred | `enable` |
| `blur_ignore_transparent` | `enable` or `disable`: no blur where the surface is clear. On without a word | `enable` |

`corner_radius <px>` rounds the corners of the effect.

What `blur_ignore_transparent` does:

- **Where your surface is clear, there is no blur.** A bar with gaps between its parts blurs only behind
  the parts, and round corners stay smooth. With `disable`, the whole rectangle of the surface is blurred.
- **A faint tint keeps its blur.** From an alpha of 0.05 on, the blur is whole. Below that it fades with
  the alpha, so nothing flickers when you fade in or out. The soft end of a shadow that you paint has
  a blur too.
- **It reads the picture of the layer surface itself.** `wp_alpha_modifier_v1` does not count, as it fades
  blur and picture together. Subsurfaces do not count either: use `disable` if all that you show is in them.
- **It does not count where you say where the blur is,** with one of the
  [two protocols](#wayland-protocols), and not for `liquid_glass`, which has a mask of its own.
- The surfaces of a lock screen follow it, under the name `session-lock`. Popups have no blur from
  `layer_effects`, with or without it.

### `liquid_glass`

These effects of `layer_effects` draw glass, with the meaning they have in SwayFX with liquid glass.
Numbers have no unit unless the table gives one. `enable`, `on`, `true` and `1` are the same.

| Effect | Value | Example |
| --- | --- | --- |
| `liquid_glass` | `enable` or `disable` | `enable` |
| `liquid_glass_surface` | The shape of the edge: `convex_squircle` or `droplet` | `droplet` |
| `liquid_glass_bezel`, `liquid_glass_thickness` | How wide the edge is and how thick the glass, in pixels | `18` |
| `liquid_glass_contact_angle` | The angle at which a droplet meets what it lies on, in degrees | `85` |
| `liquid_glass_tail`, `liquid_glass_tail_length` | The flat foot of a droplet: how much, and how long | `0.5` |
| `liquid_glass_refraction`, `liquid_glass_lensing`, `liquid_glass_dispersion` | How far the edge bends the light, the middle magnifies, and colours part | `0.05` |
| `liquid_glass_samples` | How many readings make up the parted colours | `8` |
| `liquid_glass_reflection`, `liquid_glass_reflect_blur` | How much the edge mirrors, and how soft | `0.08` |
| `liquid_glass_frost`, `liquid_glass_frost_radius` | How milky the glass is, and how far it blurs, in pixels | `0.35` |
| `liquid_glass_absorb`, `liquid_glass_photochromic` | How much light the glass takes, and how it tames bright (above 0) or lifts dark (below 0) | `0.2` |
| `liquid_glass_specular`, `liquid_glass_shine` | The highlight: how strong, and how small | `0.3` |
| `liquid_glass_mask_threshold` | From which alpha of your surface on there is glass | `0.4` |
| `liquid_glass_fill_color` | `#rrggbb`, the colour in the glass, or `none` for what you paint yourself | `#1d2021` |
| `liquid_glass_fill_alpha` | How much of that colour. Below 0: what you paint yourself | `0.5` |
| `liquid_glass_fill_key` | `#rrggbb`, a colour that you paint only to say where glass is. Poise takes it out again. `none` turns it off | `#32302f` |
| `liquid_glass_fill_key_alpha`, `liquid_glass_fill_key_tolerance`, `liquid_glass_fill_key_ramp` | The alpha you paint it with, how far off still counts, and over how much alpha it fades out | `0.02` |

The namespace `session-lock` is the lock screen: `layer_effects "session-lock" "..."` sets the glass
behind the surfaces of a program that locks with `ext-session-lock-v1`.

### `tab_strip`

`layer_effects "tab-strip" "..."` sets the material behind the titles of tabs, as if they were one
of your surfaces, so that they can match your bar. It counts once it has `liquid_glass enable` or
`blur enable`. It needs no colour of its own: with a `fill_key` and no `fill_color`, the key is the
colour. The look `retro` has no glass and does not use it.

### `part_styles`

`poise_style <part> "<property> <value>; ..."` sets how what Poise draws beside the windows looks:
pins, notices, the labels of the overview, tags. [SETTINGS.md](SETTINGS.md#the-parts-beside-the-windows)
lists the parts and the properties. Poise keeps deciding what a part says, where it stands and how it
moves.

- **Style the classes** (`card`, `label`, `tag`, `key`, `button`, `title`) and name single parts only
  where they differ. A part that a later Poise adds then has your style too.
- **Glass** comes from `layer_effects`: `material <name>` takes what you set for that name, which can
  be the namespace of a surface of your own. When you change that glass, the part follows.
- **The tab that shows** has a neutral fill until you give it one with `title.current`, and with
  `title.focused` for the group that has the focus.
- Each command adds to what the part has. `poise_style reset` takes back what commands set, so send
  `reset` and all your styles in one message: nothing in between is drawn.
- A part or a property that Poise does not know is skipped, with a `warning` in the reply. A value
  that does not fit makes the whole command fail.
- Colours fade in 500 ms, together with those of `client.*`. As those, send the styles again after a
  `reload`.
- The look `retro` has a style of its own and does not use yours.

```
poise_style reset; poise_style card "fill #32302f; radius 24; padding 12; material my-panel";
poise_style label "radius 16; font Ubuntu Sans; font_size 13; font_weight 400 600"
```

### `title_styles`

The titles of tabs and title bars take the whole of `poise_style`, as the other parts do: `radius`, `line`,
`padding`, `font`, `font_size` and `font_weight` too, and `title.current` and `title.focused` a `radius`, a `line`
and a font. `material none` draws the strip of tabs with its `fill` alone, which saves graphics work. A Poise with
`part_styles` and without this name takes only the colours of titles, and always draws glass below them.

```
poise_style title "radius 19; padding 12; line none; material my-panel; font_size 13";
poise_style title.focused "fill #689d6a; text #1d2021"
```

### `reduced_motion`

`poise_reduced_motion on` stops [all that Poise moves by itself](SETTINGS.md#reduced-motion), for a
panel that knows when the user wants less motion or has to save power.

- Send `reset`, not `off`, when it is over. `reset` gives back what the config says, and the user may
  have it on there. The times that the user set are never changed.
- It stays over a live switch, and when your panel ends. Say how it is when you start, also with
  `reset`, and again after a `reload`, which takes it back.
- Poise does not tell the apps. Set `enable-animations` of `org.gnome.desktop.interface` for them.

### `lock_fade`

`lock_fade on [<ms>]` lets the next lock screen fade in over the desktop. Send it right before you
lock with `ext-session-lock-v1`; it is good for 5 seconds. Then raise the alpha of your lock
surfaces from 0 to 1 with `wp_alpha_modifier_v1`, and lower it before you unlock.

- `<ms>` is the longest a fade may take, up to 60000. Without it, or with 0, it is 1000. After that
  time, or if your first picture is late, Poise cuts to the lock.
- Only the picture fades: input, pictures of the screen and IPC are locked from the start.
- `lock_fade off` takes it back. Without the command, the lock comes with a cut.

### `private_windows`

A window can be kept out of screen shares: see [PRIVATE_WINDOWS.md](PRIVATE_WINDOWS.md).

- `poise_private on|always|off|toggle` is a command for a window. In `get_tree` the window then has
  `"poise_private": "on"` or `"always"`.
- `poise_private_layer <namespace> on|off|auto` says whether your panel is in a share. If your panel
  shows live pictures of windows, leave it at `auto`.

### `config_event`

Subscribe to `poise_config` to hear what is wrong with the config.
[SWAY_PARITY.md](SWAY_PARITY.md#poises-own-events) lists the fields. If you show the errors
yourself, `poise_config_error off` in the config turns off Poise's own box.

### `input_commands`

- `input <identifier|type:...|*> <setting>` works as a command, at once, for the settings in
  [SETTINGS.md](SETTINGS.md#input-output-and-seat). It holds until a `reload`.
- `input <...> xkb_switch_layout next|prev|<number>` changes the keyboard layout.
- `get_inputs` says what is in force, and an `input` event comes when that changes.

### `pins`

Poise draws [pins](PINS.md): small live pictures of a workspace or of a part of a window. Your panel
does not draw them, and can have a mark, a list or a key for them.

- `poise_pin ...` makes them, takes them away and tucks them: [the commands](PINS.md#commands).
- `poise_pin_size` and `poise_pin_corner` are [settings](PINS.md#settings) that work as commands. As
  your colours, send them again after a `reload`.
- Subscribe to `poise_pins`. The first event comes right after, with `first` `true`, and then one for
  every change:

```json
{ "change": "pinned", "first": false, "tucked": false,
  "pin": { "key": 3, "workspace": "2", "label": "Mail", "fixed": false, "region": null },
  "pins": [ ... ] }
```

| Field | What it is |
| --- | --- |
| `change` | `pinned`, `unpinned`, `gone` (its workspace or window went), `moved`, `tucked`, `untucked`, or `update` (a name or a workspace changed) |
| `pin` | The pin that it is about, or `null` when it is about all |
| `pins` | All pins, the oldest first |
| `key` | Names the pin in commands. It stays over a live switch |
| `workspace` | The name of the workspace that it shows, or that its window is on |
| `fixed` | You moved it by hand, so it does not follow the focus |
| `region` | For a part of a window: `con_id`, `app_id` and `crop`, the four fractions |

### `workspace_switcher`

`poise_workspace_switcher next|prev` is Poise's own [workspace
switcher](SETTINGS.md#the-workspace-switcher). Bind it to a key with a modifier. There is no event:
a panel has nothing to do for it.

### `window_switcher`

`poise_window_switcher next|prev` goes to the [window used
last](SETTINGS.md#the-window-switcher). Bind it to a key with a modifier. There is no event.

### `window_switcher_row`

Poise draws the row of windows while the modifier is held, and takes the words `workspace` and `stay`.
`poise_style label.switcher` and `poise_style key` style its names, as in the workspace switcher.

### `news_event`

Subscribe to `poise_news` to say for a moment what a command did, where the screen may not say it by
itself. The display that you show for the volume is a good place. Poise draws nothing for it.

```json
{ "topic": "layout", "text": "Dwindle", "done": true, "by": "binding",
  "workspace": "2", "output": "DP-1", "visible": true,
  "layout": "dwindle", "old": "manual", "container": null, "old_container": null,
  "asked": null }
```

| Field | What it is |
| --- | --- |
| `topic` | What it is about. Show `text` for a topic that you do not know: more will come |
| `text` | A few words in English that stand alone |
| `done` | `false`: the command did nothing, and `text` says why |
| `by` | `binding` for a key, a button or a gesture, `command` for a command from IPC |
| `workspace`, `output` | The names of where it happened |
| `visible` | Whether that workspace shows. A script can change one and leave it again |

An event comes only for a command, and also when it chose what was there already: then you can say
which one that is. There is none for the start, a `reload`, a live switch, a new workspace, or what a
`for_window` rule does. The topics:

| `topic` | Comes with | Fields of its own |
| --- | --- | --- |
| `layout` | `poise_engine`, `layout ...`, and an undo that brings another layout back | `layout` and `old`: the [layout](LAYOUTS.md) of the workspace now and before, as `poise_engine` names it. `container` and `old_container`: for `layout ...`, `splith`, `splitv`, `tabbed` or `stacked`, otherwise `null`. `asked`: with `done` false, what [the layout does not show](LAYOUTS.md#change-the-layout), so that nothing changed: `tabs`, `stacks`, `splits`, `groups` for `focus parent`, or the word after `poise_layout` that is for another layout |

`split` is no news where it works: the look marks the side where the next window opens. What waits for an answer or
stays wrong is none either. Poise shows a question itself, and `poise_config` tells of
[errors in the config](#config_event).

### `put_away_marks`

`poise_put_away_marks <output> <x> <y> <w> <h> [<con_id> <x> <y> <w> <h>]...` says where your panel on
that output shows the windows in the scratchpad. A window that is put away then goes to its mark, and
comes out of it when it is shown.

```
poise_put_away_marks DP-1 120 1046 24 24 17 64 1046 24 24 21 92 1046 24 24
```

- **The first place** is where the next window gets its mark. A window that you did not name goes there.
- **After it** comes one place for each window or container, by its `con_id` in `get_tree`. One that is gone
  is skipped.
- Places are in logical pixels from the top left corner of the output.
- **Each message replaces all marks of that output.** With the output alone, there are none any more.
- Send them when they change. That draws nothing by itself.
- They stay over a `reload`, but not over a live switch: send them again
  [as above](#when-to-ask-again).
- With reduced motion the window goes at once. While the overview is open on that output, your marks are not
  used.

## Wayland protocols

These have no name in the list, since the registry already says whether they are there. Look for the
global.

| Global | What for |
| --- | --- |
| `ext_background_effect_manager_v1` | A blur behind the part of your surface that you name. It needs nothing in the config, and works for windows too |
| `wlrfx_background_effect_shape_manager_v1` | The exact shape of the glass in your surface: [the protocol](../crates/poise-backend/protocols/wlrfx-background-effect-shape-v1.xml) |
| `wp_alpha_modifier_v1` | Fade a surface without drawing it again |
| `poise_window_view_manager_v1` | Show a window live in your surface: you say where, and Poise draws it. [The protocol](../crates/poise-backend/protocols/poise-window-view-v1.xml), and [how it works](internals/ENGINE_AND_SHELL.md) |

Programs from a sandbox do not see `poise_window_view_manager_v1`.

How blur and glass go together:

- `layer_effects` for your namespace says what is drawn. Without it, `ext_background_effect_v1` gives
  a plain blur, and the other protocol nothing. With it, a block that has neither `blur` nor
  `liquid_glass` on turns the blur off: so a user can say no.
- The protocols say where. When a surface uses both, the shapes of
  `wlrfx_background_effect_shape_v1` count, as they are exact.
- A `wl_region` has no round corners. Send yours in rows of one pixel: Poise finds the round
  rectangles in them again and draws smooth corners, at any scale. At most 16 shapes are drawn for a
  surface, and what is more is put together.

If Poise is replaced by a build without it, your panel stays connected and its views show nothing.
The registry says when the manager goes and when it comes back. Then make the views again: the old
ones stay empty, and a window can have another identifier.

## What Poise does not have

These commands of a patched SwayFX are not in Poise, and `poise_features` does not name them:

- `layer_effects "<namespace>" "motion slide ..."`: Poise does not slide your panels. Move them
  yourself.
- `handoff open ...`: a window that opens does not grow out of a place in your launcher.
