# Interfaces for panels

For somebody who writes a bar, a launcher, a lock screen or another part of a desktop. Poise speaks
[sway's IPC](SWAY_PARITY.md) and the usual Wayland protocols, so a panel for sway runs as it is. This
page is about what Poise has beyond that, and how a panel finds out whether it is there.

[Posture](https://github.com/meros/posture) uses all of it. Nothing here is only for Posture.

- [Ask what is there](#ask-what-is-there)
- [When to ask again](#when-to-ask-again)
- [The features](#the-features)
- [What is a Wayland protocol](#what-is-a-wayland-protocol)
- [What Poise does not have](#what-poise-does-not-have)

## Ask what is there

The answer to `GET_VERSION` has a list of names, `poise_features`:

```
$ swaymsg -r -t get_version
{ "human_readable": "poise 0.10.0", "variant": "poise", ...,
  "poise_features": ["layer_effects", "liquid_glass", "tab_strip", ...] }
```

- **A name in the list is a promise:** what [the features](#the-features) say about it holds.
- **No name, no promise.** An answer without `poise_features`, as from sway or an older Poise,
  promises nothing. That does not say that a command fails: SwayFX has some of them too.
- **Do not compare versions,** and do not try a command to see whether it fails. `layer_effects` with
  an effect that nobody has succeeds, as in SwayFX.
- **A name never changes its meaning.** Something new gets a new name, also a new parameter of a
  command that is already here. So skip names you do not know.

## When to ask again

Poise can be replaced while your panel runs, by a newer or an older build: see
[LIVE_SWITCH.md](LIVE_SWITCH.md). Your connection to `SWAYSOCK` stays open, and so do your windows,
so nothing else tells you.

Subscribe to `workspace`. The event with `"change": "reload"` comes after every switch, after a crash
that Poise came back from, and after a `reload` of the config. Each time:

1. Send `GET_VERSION` again, on the same connection. The answer is that of the build that runs now.
2. Send your `layer_effects` and your colours (`client.focused` and the like) again. They stay over a
   switch, and a `reload` can take them away. Sending them twice changes nothing.

If your connection closes instead, a request was lost while Poise was replaced: connect to `SWAYSOCK`
again and ask.

## The features

Commands go over IPC, as with `swaymsg`. Quote a namespace with spaces.

### `layer_effects`

`layer_effects "<namespace>" "<effect> <value>; <effect> <value>"` sets how your layer surfaces with
that namespace look.

- Each command adds to what the namespace has. What it does not name stays.
- A command with one effect that nobody has changes nothing and succeeds, with a `warning` in the
  reply. One with a value that does not fit changes nothing and fails.
- A config can have the same as a block. The command counts over it, until a `reload`.

| Effect | Value | Example |
| --- | --- | --- |
| `blur` | `enable` or `disable`: what is behind the surface is blurred | `enable` |
| `blur_ignore_transparent` | `enable` or `disable`: no blur where the surface is clear. On without a word | `enable` |

`corner_radius <px>` rounds the corners of the effect.

### `liquid_glass`

These effects of `layer_effects`, with the meaning they have in SwayFX with liquid glass. Numbers
have no unit unless the table says so. `enable`, `on`, `true` and `1` are the same.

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

The namespace `session-lock` is the lock screen: `layer_effects "session-lock" "..."` is the glass
behind the surfaces of a program that locks with `ext-session-lock-v1`.

### `tab_strip`

`layer_effects "tab-strip" "..."` is the material of the titles of tabs, as if they were a surface of
yours. It counts once it has `liquid_glass enable` or `blur enable`. A colour of its own is not
needed: with a `fill_key` and no `fill_color` the key is the colour. The look `retro` has no glass
and does not use it.

### `workspace_transform`

`workspace_transform <name|current> <scale> <alpha> [<dx> <dy>]` draws a workspace smaller, fainter
or moved, for instance while your launcher is open. `1 1 0 0` puts it back.

- `scale` is above 0 up to 4, around the middle of the screen; `alpha` is 0 to 1; `dx` and `dy` are
  pixels.
- Poise animates the way there. The windows keep their size and place for everybody else.
- An `alpha` above 0 shows a hidden workspace over the one that is there. At 0 it is hidden again.
- Who switches to a workspace sees it, also when you had faded it out.
- It stays over a live switch. Put it back yourself, also when your program ends early.

### `lock_fade`

`lock_fade on [<ms>]` lets the next lock screen fade in over the desktop. Send it right before you
lock with `ext-session-lock-v1`; it is good for 5 seconds. Then raise the alpha of your lock surfaces
from 0 to 1 with `wp_alpha_modifier_v1`, and lower it before you unlock.

- `<ms>` is the longest a fade may take, up to 60000. Without it, or with 0, it is 1000. After it, or
  if your first picture is late, Poise cuts to the lock.
- Only the picture fades: input, pictures of the screen and IPC are locked from the start.
- `lock_fade off` takes it back. Without the command the lock comes with a cut.

### `private_windows`

A window can be kept out of screen shares: see [PRIVATE_WINDOWS.md](PRIVATE_WINDOWS.md).

- `poise_private on|always|off|toggle` is a command for a window. In `get_tree` the window then has
  `"poise_private": "on"` or `"always"`.
- `poise_private_layer <namespace> on|off|auto` says whether your panel is in a share. If your panel
  shows live pictures of windows, leave it at `auto`.

### `config_event`

Subscribe to `poise_config` to hear what is wrong with the config. The fields are in
[SWAY_PARITY.md](SWAY_PARITY.md#poises-own-events). `poise_config_error off` in the config turns off
the box that Poise shows itself.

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

While your panel shows other workspaces with [`workspace_transform`](#workspace_transform), pins
hide by themselves.

### `workspace_switcher`

`poise_workspace_switcher next|prev` is Poise's own [workspace
switcher](SETTINGS.md#the-workspace-switcher). Bind it to a key with a modifier. There is no event:
a panel has nothing to do for it.

## What is a Wayland protocol

It has no name in the list, since the registry already says whether it is there. Look for the global.

| Global | What for |
| --- | --- |
| `wlrfx_background_effect_shape_manager_v1` | The exact shape of the glass in your surface: [the protocol](../crates/poise-backend/protocols/wlrfx-background-effect-shape-v1.xml) |
| `poise_window_view_manager_v1` | Show a window live in your panel, drawn by Poise: see [Windows in a panel](ENGINE_AND_SHELL.md#windows-in-a-panel). Programs in a sandbox do not get it |
| `wp_alpha_modifier_v1` | Fade a surface without drawing it again |
| `poise_window_view_manager_v1` | Show a window live in your surface: you say where, and Poise draws it. [How it works](ENGINE_AND_SHELL.md#windows-in-a-panel), [the protocol](../crates/poise-backend/protocols/poise-window-view-v1.xml) |

A program from a sandbox does not see the last one. If Poise is replaced by a build without it, your
panel stays connected and its views show nothing. The registry says when the manager goes and when it
comes back. Then make the views again: the old ones stay empty, and a window can have a new identifier.

## What Poise does not have

These are commands of a patched SwayFX. They are not in Poise, and their names stay out of the list
until they are:

- `layer_effects "<namespace>" "motion slide ..."`: Poise does not slide your panels. Move them
  yourself.
- `handoff open ...`: a new window does not grow out of a place in your launcher.
