# Settings of the look `edge`: what to add (December 2026)

A research note for the thread that builds it. Poise's side is read in the code at `d0e07864`; the
other compositors at the commits named at the end. Nothing was run.

**Short answer.** The look has good defaults and few settings. No default changes. We complete the
names that sway and SwayFX already have, so that they work in the config, at run time and in
`for_window`, and add one small `poise_edge` block for what only this look has. A wrong value always
says so.

## What people really set

One config file per public GitHub repo, equal files removed: niri 83, Hyprland 98, SwayFX 69.
Public dotfiles belong to people who like to tweak, and the search words picked some settings
(gaps, rounding, SwayFX blur and shadow), so these are counted too often. Read the numbers as an
order, not as shares.

| Setting | niri (of 83) | Hyprland (of 98) | SwayFX (of 69) | Usual value |
|---|---|---|---|---|
| Gaps | 63 changed | 81 outer, 72 inner | 46 | 5 to 10 |
| Ring or border width | 48 | 78 | 42 | 2 px |
| Corner radius | 37 | 76 | 51 | 8 to 12 |
| Shadow on | 21 | – | 52 | 20 px |
| Blur | 14 | 66 changed the size | 58 | 2 or 3 passes |
| Unfocused windows dimmed or see-through | 16 (opacity) | 36 (opacity), 4 (dim) | 26 (dim) | 10 % |
| Speed or kind of animations | 24 | 70 set, often the stock block | 13 | 150 to 300 ms |
| Tab look | 17 | 19 | – | |
| Square corners for a lone window | – | – | 12 | |
| Corner shape (exponent) | – | 17 | – | 3, 4 |
| Next-window hint | 8 | – | – | |
| Gradient on the ring | 6 | 25 | – | |
| Own shaders | 4 | – | – | |
| Gaps per workspace or per side | – | 1 | 1 | |

## What is on screen now, and what can be set

"Config" means only in the file and with a reload.

| Visible | Now | Can be set today |
|---|---|---|
| Ring: colour, width | from `client.focused`, 2 px | colour everywhere; width in config, `border none` per window; the number in `border pixel <n>` is ignored |
| Line outside the ring; hairline and rim of other windows | 1 px, strength by light or dark | no |
| Ring on the other screen | `client.focused_inactive` at 78 % | colour |
| Lone window | no ring | no |
| Side where the next window opens | +4 px for 1400 ms, only when asked | colour (`client.focused` indicator) |
| Corners | radius 16, circle | radius in config, shape in TOML only |
| Gaps | inner 4, outer 0 | all workspaces only; **`gaps … current` changes every workspace** (`crates/poise-wm/src/command.rs:1402`) |
| Shadow | two layers, under loose windows only | on/off and one shape in config; on/off per window |
| Blur behind see-through windows | off | config; on/off per window |
| Unfocused windows dimmed, opacity | not there | **`opacity` answers success and does nothing** |
| Tab strip | glass, 32 px, 13 px text | padding, font and alignment in config; the glass by `layer_effects "tab-strip"`; the title backgrounds in `client.*` do nothing |
| Open and close | 300 ms and 200 ms, from 96 % | one time in config; size in TOML only |
| Move and resize | spring 420, never overshoots | TOML only |
| Ring change 150 ms, lift 300 ms, light/dark 500 ms | fixed | no |
| Light or dark lines | from `client.unfocused` | no |

Values out of range for `blur*` and `shadow*` are dropped without a word
(`apply_window_effect`, `crates/poise-config/src/sway.rs:1612`).

## The list

### 1. Names that sway and SwayFX have

All of these work in the config, as a command at run time, and where marked **W** per window
(as a command and in `for_window`).

| Setting | Range | Default | Now |
|---|---|---|---|
| `default_border pixel <n>`, `default_floating_border pixel <n>` | 0–20 | 2, as tiled | add run time |
| `border pixel <n>` **W** | 0–20 | – | use the number |
| `corner_radius <n>` **W** | 0–99 | 16 | add run time and per window |
| `smart_corner_radius on\|off` | | off | new: a lone window that fills the screen, with no outer gap, gets square corners |
| `gaps inner\|outer\|horizontal\|vertical\|top\|right\|bottom\|left all\|current set\|plus\|minus\|toggle <n>` | 0–500; outer may be negative as in sway | inner 4, outer 0 | add sides and the operators; make `current` mean one workspace |
| `workspace <name> gaps <kind> <n>` | same | – | new |
| `shadows` **W**, `shadow_blur_radius`, `shadow_offset`, `shadow_color`, `shadow_inactive_color` | 0–99, ±99.9 | on, the look's own two | add run time |
| `blur` **W** and the other `blur*` | as SwayFX | off | add run time |
| `default_dim_inactive <n>`, `dim_inactive <n>` **W** | 0–1 | 0 | new |
| `dim_inactive_colors.unfocused`, `.urgent` | colour | black, `#900000` | new |
| `opacity [set\|plus\|minus] <n>` **W** | 0–1 | 1 | new; it must stop claiming success |
| `font`, `title_align`, `titlebar_padding` | as today | as today | add run time |
| `animation_duration_ms <n>` | 0–5000 | 300 | add run time; 0 turns all motion off |

Per-side and per-workspace gaps are rarely used, but they are plain sway, and today `current` does
the wrong thing. That is why they are in.

### 2. What only this look has

One block, `poise_edge { <key> <value> }`, the same keys under `[appearance.edge]` in TOML, and
`poise_edge <key> <value>` at run time. A reload goes back to the file.

| Key | Values | Default | Why |
|---|---|---|---|
| `lone_ring` | `on`, `off` | `off` | my judgement: with two screens, focus is then always visible |
| `next_window` | `off`, 200–10000 (ms), `always` | `1400` | my judgement: some want no hint, some a lasting one; niri lets you turn its insert hint off |
| `lines` | `on`, `off` | `on` | my judgement: a flat look with only the ring |
| `tone` | `auto`, `light`, `dark` | `auto` | my judgement: `client.unfocused` can be a colour that guesses wrong |
| `corner_shape` | `circle`, `squircle`, 2–10 | `circle` | 17 of 98 Hyprland files change it |
| `shadows_under` | `loose`, `all` | `loose` | SwayFX draws them under all windows; labwc has a switch of its own for tiles |
| `tabs` | `glass`, `solid` | `glass` | `solid` uses the title colours of `client.*`, so a sway theme works |
| `open_scale` | 0.5–1 | `0.96` | 1 is a plain fade |
| `animation open\|close\|move\|ring` | `off`, 1–5000 (ms) | 300, 200, the spring, 150 | niri and Hyprland split them; 24 of 83 niri files do |

`animation_duration_ms` keeps its meaning: it sets `open`, and `close` at two thirds of it, for what
the file does not set itself. `0` beats every `animation` line. For `move`, the time is until the
spring is at rest within half a pixel for a 1000 px move; it stays critically damped.

### 3. What we leave out

| Not | Why |
|---|---|
| Gradients on the ring | Not calm, and rare in niri. The ring is one cheap shader now |
| Own shaders | 4 of 83 niri files. Every one breaks when the renderer changes |
| Own curves and bouncy springs | The owner likes the motion; bounce is not calm |
| Strength of hairlines, sizes of pills, the resize tag, the pin, the snap preview | I found nobody who sets these elsewhere |
| Times for lift, light/dark and the urgent pulse | The same. They follow `animation_duration_ms 0` |
| Animated tab switch, plain workspace switch | One frame by design |

## Rules for every setting

1. **An empty config looks as it does today**, pixel for pixel.
2. **Unused costs nothing per frame**: no dim layer at 0, no extra pass, no extra node. The
   existing counters show it.
3. **A wrong value**: that line is skipped, the rest of the file counts, the value before it stays.
   The warning names file, line, value and range: `config:41: corner_radius 200: must be 0 to 99,
   keeping 16`. sway's own behaviour with the clearer text of niri. A clamp is never silent. At run
   time the command fails with the same text and changes nothing.
4. **0 while something moves** ends the motion at its goal. In SwayFX, 0 at run time left
   workspaces invisible ([swayfx#569](https://github.com/wlrfx/swayfx/issues/569)).
5. **Never stretch a window's picture**, and the open and close zoom stays.
6. **Kept over a live switch**: what was set at run time is still there after
   `poise-host ctl switch`; a reload goes back to the file.
7. Colours at run time keep working as now, because a panel may send them on every light/dark change.

## Sources

- niri [`7ad955d7`](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/niri-config/src/appearance.rs):
  `appearance.rs`, `animations.rs`, `window_rule.rs`; a bad file is refused whole and the old one
  stays (`src/niri.rs#L1760`), range text in `niri-config/src/utils.rs#L95-L127`.
- Hyprland [`eb2e2064`](https://github.com/hyprwm/Hyprland/blob/eb2e20647629e210ea5e8add5a05ebc103a3fdd8/src/config/values/ConfigValues.cpp#L177-L282):
  `ConfigValues.cpp`; range text in `src/config/lua/ConfigManager.cpp#L764`.
- SwayFX [`15f4b26d`](https://github.com/WillPower3309/swayfx/blob/15f4b26dea79d3c294383b4f17ec8d84629e00a4/sway/config.c#L367-L373):
  `sway/config.c`; one bad line is skipped and shown (`#L850`), without the range. No radius per
  window ([swayfx#58](https://github.com/wlrfx/swayfx/issues/58)).
- The counts come from a small sample taken on 25 December 2026 and were not checked a second time.
