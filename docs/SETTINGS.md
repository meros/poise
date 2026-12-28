# Settings

Every setting and command that Poise knows, with its default.
`crates/poise-config/tests/settings_doc.rs` compares this page with the parser: a setting that is
missing here, or a wrong default, fails the tests.

- [The config file](#the-config-file)
- [Settings that only Poise has](#settings-that-only-poise-has)
- [The look edge](#the-look-edge)
- [Sway's settings](#sways-settings)
- [SwayFX's settings](#swayfxs-settings)
- [Input, output and seat](#input-output-and-seat)
- [Touchpad gestures](#touchpad-gestures)
- [Commands](#commands)
- [Read, but without effect](#read-but-without-effect)
- [Keys without a config](#keys-without-a-config)
- [The TOML file](#the-toml-file)
- [Environment variables](#environment-variables)

## The config file

Poise reads the first of these that exists:

1. the file given with `poise --config <path>`
2. `~/.config/poise/config.toml`, in [TOML](#the-toml-file)
3. `~/.config/poise/config`, in sway's syntax
4. `~/.config/sway/config`
5. none: the built-in defaults, with [keys](#keys-without-a-config) for what is installed

`$XDG_CONFIG_HOME` replaces `~/.config` when it is set. A file whose name ends in `.toml` is read as
TOML, any other as sway's syntax. Variables (`set $x`), `include` with `*`, `?`, `[...]` and `**`,
and lines continued with `\` work as in sway.

### When a line is wrong

**An error** is a mistake: a setting that nobody has, a value that does not fit, a key that does not
exist. A box at the top of the screen says what is wrong, with the file and the line, and it needs
no panel.

- At the start the lines with an error are left out and the rest of the file counts. If the file
  cannot be read at all, the built-in settings count.
- A `reload` with an error changes nothing: the settings from before stay, and the command fails and
  says why.
- The box goes away when the file is right again and reloaded, with a click on it, or with
  `poise_config_error close`. It waits while the screen is locked.

**A warning** is a line that sway or SwayFX takes and that has no effect here. It never shows on the
screen and stops nothing. It is in the log, once for each kind, and in `poise --check-config`.

A value that does not fit is never bent into shape: the setting stays as it was, and the error says
what fits, as in `config:41: corner_radius 200: must be 0 to 99, keeping 16`. The same setting as a
command fails with the same words and changes nothing.

`poise --check-config` checks the file, names every error and warning, and starts nothing. With an
error it ends with status 1, and `poise-host ctl switch` refuses to switch.

A panel can show the errors itself: turn the box off with `poise_config_error off` and subscribe to
[`poise_config`](SWAY_PARITY.md#poises-own-events) on the command socket.

What a command changes stays over a live switch. A `reload` starts from the file again, also when it is
the same, and the binding mode is `default`, as in sway. It comes after all of its line: in
`reload; corner_radius 5` the file wins. Three things stay:

- `poise_look`, until the file names another look
- `poise_private_layer`: the panel that sent it does not send it again
- the layout of the screens that a display program such as kanshi made, unless the file has other
  `output` lines now

## Settings that only Poise has

They are for a file that sway does not read: sway reports them as errors.

| Setting | Values | Default | What it does |
| --- | --- | --- | --- |
| `poise_look` | `edge`, `retro` | `edge` | Which look draws the desktop: [Edge, lift, glass](LOOK_EDGE.md) or [Retro](LOOK_RETRO.md), in the style of early 1990s desktops. Its old name `win31` still works. `poise --look` wins over it |
| `poise_config_error` | `on`, `off` | `on` | Shows the errors of this file on the screen: see [When a line is wrong](#when-a-line-is-wrong). `off` is for a panel that shows them itself |
| `poise_ai_socket` | `on`, `off` | `off` | The socket for AI agents: see [AI_NATIVE_GUIDE.md](AI_NATIVE_GUIDE.md). `poise --ai-socket <path>` turns it on too |
| `poise_keep_ready <command>` | a command | none | Starts the program ahead of time, so its window opens at once: see [Windows that open at once](#windows-that-open-at-once) |
| `poise_private_layer <namespace>` | `on`, `off`, `auto` | `auto` | Whether that panel is kept out of screen shares: see [Private windows](#private-windows) |
| `floating_snap` | `on`, `off` | `on` | A floating window dragged to an edge or a corner of the screen takes half or a quarter of it |
| `poise_pin_size` | `small`, `medium`, `large` | `medium` | How large a [pin](PINS.md) may be |
| `poise_pin_corner` | `top_left`, `top_right`, `bottom_left`, `bottom_right` | `bottom_right` | The corner where pins stand that you did not move |
| `settle_hold_ms` | milliseconds | `50` | How long a layout change waits for the windows to draw at their new size. A drag and a resize key never wait. `0` never waits |

`poise_edge` has a [section of its own](#the-look-edge).

### Windows that open at once

A terminal takes some hundred milliseconds to start, and its shell takes more. With this, Poise has
one ready:

```
poise_keep_ready alacritty
bindsym $mod+Return exec alacritty
```

Poise starts the command two seconds after login and keeps its window out of sight: it is on no
workspace and in no list. When `exec` runs the same command, from a key or from `swaymsg`, that window
opens where you are. About a second later the next one starts. Press the key again before that one
is ready, and the program starts as usual.

- **The command must be the same text** in both lines, after variables are filled in.
- **It costs the memory of one more window** for each line. Write a line twice to keep two.
- **The program started earlier.** A shell has read its startup files and its folder then, not when
  you press the key. When the program ends by itself, another one starts. One that ends within ten
  seconds is not started again until a `reload`.
- **The program must open the window itself.** One that asks a running copy to do it, such as Chrome
  or `alacritty msg`, opens its window at login. X11 apps do not work either.
- `poise-host ctl switch` keeps the window ready. A Poise from before this setting shows it.

`output` has two additions of Poise's own, the value `adaptive_sync fullscreen` and the setting
`sdr_brightness`: see [Output](#input-output-and-seat).

## The look edge

What only the look `edge` has. Write one line for each, or a block; in TOML the same keys are under
`[appearance.edge]`. As a command the line works at once: `swaymsg poise_edge lines off`.

```
poise_edge {
    lone_ring on
    animation close 120
    animation ring off
}
```

| In `poise_edge` | Values | Default | What it does |
| --- | --- | --- | --- |
| `lone_ring` | `on`, `off` | `off` | A window that is alone on the screens has a ring too |
| `next_window` | `off`, `200` to `10000`, `always` | `1400` | How long, in ms, the ring shows where the next window opens after you chose the side. `always`: whenever a side is chosen, so then a lone window has a ring too |
| `lines` | `on`, `off` | `on` | The thin line outside the ring, and the thin lines round windows without one |
| `tone` | `auto`, `light`, `dark` | `auto` | Whether lines, titles and tags are made for a light or a dark desktop. `auto` reads it from `client.unfocused` |
| `corner_shape` | `circle`, `squircle`, `2` to `10` | `circle` | The shape of a corner. A higher number is squarer |
| `shadows_under` | `loose`, `all` | `loose` | `all`: tiled windows have a shadow too |
| `tabs` | `glass`, `solid` | `glass` | `solid`: titles in the colours of `client.*`, as sway draws them |
| `open_scale` | `0.5` to `1` | `0.96` | How small a window starts when it opens, and ends when it closes |
| `animation open` | `off`, `1` to `5000` | `300` | How long, in ms, a window takes to open |
| `animation close` | `off`, `1` to `5000` | `200` | How long it takes to close |
| `animation move` | `off`, `1` to `5000` | the usual spring | How long a window takes to a place 1000 pixels away, until it is at rest. Also for workspaces and previews. It never bounces |
| `animation ring` | `off`, `1` to `5000` | `150` | How long the ring, a tab and the dimming take to change |

`animation_duration_ms` sets `open`, and `close` at two thirds of it, when they have no line of
their own. `animation_duration_ms 0` turns off everything that moves, whatever `animation` says.

## Sway's settings

"As sway" means that Poise reads the same values and does the same.

| Setting | In Poise |
| --- | --- |
| `set`, `include` | As sway |
| `exec`, `exec_always` | As sway. `exec_always` runs again at a `reload` |
| `bindsym`, `bindcode` | As sway, with `--release`, `--locked`, `--inhibited`, `--to-code` and `--no-repeat`. Not for one device, nor for mouse buttons |
| `bindsym --tap`, `bindcode --tap` | Poise's own flag. Runs when the key comes up within 400 ms and no other key, click, scroll or swipe came in between: `bindsym --tap Super_L poise_overview` |
| `bindswitch` | As sway, with `--locked` |
| `bindgesture`, `unbindgesture` | As sway, with `--exact`. Not for one device. Poise adds `poise_follow`: see [Touchpad gestures](#touchpad-gestures) |
| `mode` | As sway. `--pango_markup` is read and does nothing |
| `for_window`, `assign` | As sway. The criteria `urgent`, `window_role`, `window_type`, `tag` and `sandbox_*` are not supported |
| `workspace` | `workspace <name> output <outputs>` and `workspace <name> gaps <kind> <n>`, as sway |
| `workspace_layout`, `workspace_auto_back_and_forth` | As sway |
| `gaps` | As sway: `inner`, `outer`, `horizontal`, `vertical`, `top`, `right`, `bottom`, `left`, up to `500`. All but `inner` may be negative, to take back the inner gap at the edges. Default `gaps inner 4` and `gaps outer 0` |
| `smart_gaps`, `smart_borders` | As sway |
| `hide_edge_borders` | `none`, `smart` and `smart_no_gaps` |
| `default_border`, `default_floating_border` | `none`, `normal <width>` or `pixel <width>`, with `0` to `20`. Default `normal 2`; floating windows as the others. For floating windows, `default_floating_border normal` leaves the title bar to Poise when the app does, and `pixel` gives them a border only. Tiles have no title bar in the look `edge`. The look `retro` has a frame of 5 pixels until you set a width |
| `floating_modifier` | As sway, also to resize tiles. Default `Mod4`; sway has none |
| `poise_zoom_modifier` | Of Poise. Modifiers such as `Mod4+Ctrl`, or `none`. Default those of `floating_modifier` and Ctrl. While they are held, the wheel [zooms the window](LAYOUTS.md#zoom-any-window) below the pointer, and a middle click takes that back |
| `floating_minimum_size`, `floating_maximum_size` | As sway |
| `focus_follows_mouse`, `focus_wrapping` | As sway |
| `focus_on_window_activation` | As sway. An app that asks without a click, key, touch or pen action behind it is only marked urgent: see [who comes forward](SWAY_PARITY.md#who-comes-forward-and-where-apps-open) |
| `mouse_warping` | Only `none`: the pointer never follows the focus |
| `xwayland` | As sway. X11 apps run through xwayland-satellite |
| `font` | As sway |
| `client.focused`, `client.focused_inactive`, `client.unfocused`, `client.urgent` | In the look `edge`: the border colour, which is the fifth colour or, without it, the second. Of `client.focused` also the side where the next window opens, the fourth. Of `client.unfocused` a light border colour also gives a light desktop: dark text in the titles. The look `retro` uses none of them. See [LOOK_EDGE.md](LOOK_EDGE.md#what-the-config-changes) |
| `client.placeholder`, `client.background` | Read, no effect, as in sway |
| `titlebar_padding`, `title_align` | As sway |
| `input`, `output`, `seat` | See [below](#input-output-and-seat) |
| `bar` | Ignored with a warning. Start a bar with `exec` |
| `tiling_drag`, `tiling_drag_threshold`, `popup_during_fullscreen`, `show_marks`, `force_display_urgency_hint`, `no_focus`, `inhibit_idle` | Ignored with a warning |

Any other setting gives the warning "unrecognized Sway directive" and changes nothing.

## SwayFX's settings

| Setting | In Poise |
| --- | --- |
| `corner_radius` | Outer radius of a window, `0` to `99`. Default 16 in the look `edge` |
| `smart_corner_radius` | `on`, `off`. Default off. `on`: a window that is alone and has no gap round it has square corners |
| `blur`, `blur_xray` | `on`, `off`. Blur behind windows that let light through. As SwayFX, off by default |
| `blur_passes`, `blur_radius` | `0` to `10`. Default 3 and 5 |
| `blur_noise` | `0` to `1`. Default 0.02 |
| `blur_brightness`, `blur_contrast`, `blur_saturation` | `0` to `2`. Default 0.9, 0.9 and 1.1 |
| `shadows` | On by default in the look `edge`, under loose windows only. `shadows disable` turns every shadow off |
| `shadow_blur_radius`, `shadow_offset`, `shadow_color`, `shadow_inactive_color` | One shadow of this shape in place of the look's own two. The radius is `0` to `99`, the offset two numbers from `-99.9` to `99.9` |
| `default_dim_inactive` | `0` to `1`. Default 0. How much of a colour lies over windows without the focus. Not over fullscreen ones |
| `dim_inactive_colors.unfocused`, `dim_inactive_colors.urgent` | That colour, and the one for windows that ask for attention. Default `#000000` and `#900000` |
| `animation_duration_ms` | Time for a window to open, `0` to `5000`. `0` turns animations off. Default 300 in the look `edge`. See [`animation`](#the-look-edge) for the others |
| `hide_lone_tab` | No title bar over a tab group with one window. Default off |
| `layer_effects` | Blur and glass for the surfaces of a panel or launcher, by namespace: see below |

`layer_effects "<namespace>" { ... }` takes `blur`, `blur_ignore_transparent`, `corner_radius` and
the `liquid_glass*` settings of the SwayFX fork with liquid glass. `shadows`, `blur_xray` and
`liquid_glass_debug` are read there and do nothing. One setting that is not known drops the whole
block, with a warning. A panel that sets this itself finds more in [PANELS.md](PANELS.md).

Not supported: `titlebar_separator`, `scratchpad_minimize`.

## Input, output and seat

**Input.** `input <which> <setting>`, in the config or as a command. `<which>` is a device's
identifier (`vendor:product:name`, from `get_inputs`), `type:` and one of `keyboard`, `pointer`,
`touchpad`, `touch`, `tablet_tool`, `tablet_pad` and `switch`, or `*`.

- In the config the identifier wins over `type:`, and `type:` over `*`, wherever the lines stand.
- A command applies at once to every device it names, over the config, until the next `reload`. It
  stays over a live switch.
- A device that is plugged in gets its settings right away. `get_inputs` tells what is in force: for
  a real mouse or touchpad it is read back from libinput.

| Reaches | Settings |
| --- | --- |
| Keyboards | `xkb_layout`, `xkb_variant`, `xkb_options`, `xkb_model`, `xkb_rules`, `xkb_file`, `repeat_delay`, `repeat_rate` |
| All keyboards together | `xkb_numlock`, `xkb_capslock`, with `*` or `type:keyboard` only |
| Mice and touchpads | `natural_scroll`, `accel_profile`, `pointer_accel`, `left_handed`, `middle_emulation`, `scroll_method`, `scroll_button`, `scroll_button_lock`, `scroll_factor`, `rotation_angle` |
| Touchpads | `tap`, `tap_button_map`, `drag`, `drag_lock`, `dwt`, `dwtp`, `click_method` |
| Touchscreens and pens | `map_to_output`, `map_to_region`, `map_from_region`, `calibration_matrix`. The screen is its name, `"<make> <model> <serial>"` or `*`. Without it, a built-in device belongs to the built-in screen |
| Every device | `events` |
| Only as a command | `xkb_switch_layout next`, `prev` or a number |

All keyboards share one seat, so the keyboard you type on brings its layout with it. While a key is
held on another one, the layout waits.

Poise's touchpad defaults are its own, not libinput's: natural scrolling on, tap to click off,
`flat` acceleration at 0.2, scroll factor 0.35. `*` reaches touchpads too, as in sway.

**Output.** One line can hold several settings. `<name>` is a connector, `"<make> <model> <serial>"`
or `*`.

| Setting | In Poise |
| --- | --- |
| `mode`, `position`, `scale`, `transform`, `bg`, `enable`, `disable`, `toggle` | As sway, but `transform` without `clockwise` and `anticlockwise`. All screens have one `bg` together: that of `output *`, else the first that a screen has |
| `adaptive_sync` | `on` and `off` as sway. `fullscreen` is **Poise's own**, and the default where the screen supports it: only while a fullscreen window covers the screen |
| `hdr` | `on` or `off`. Default `off`. As a command also `try`, **Poise's own**: on for 15 seconds, then back unless `hdr on` follows. See [HARDWARE.md](HARDWARE.md) before you turn it on |
| `sdr_brightness` | **Poise's own.** How bright white is on an HDR screen, in cd/m², or `auto`. Default `auto` |
| `power`, `dpms` | Only as a command. In the config: a warning |
| `max_render_time`, `allow_tearing`, `color_profile`, `render_bit_depth`, `scale_filter`, `subpixel`, `modeline`, `lock_exempt` | Ignored with a warning |

**Seat.** `xcursor_theme <theme> [<size>]` and `shortcuts_inhibitor enable|disable` work as in sway.
So does `hide_cursor`, which is off by default:

- `seat * hide_cursor when-typing enable` hides the pointer at each key press, and it comes back when
  the mouse, touchpad or pen is used. As in sway every key counts, also Super and shortcuts.
- `seat * hide_cursor <ms>` hides it when it was not used for that long, at least `100`. `0` turns
  that off.

A pointer that an app has locked or keeps in its window, as games do, is left to the app. All other
seat settings give a warning. As a command, `seat - cursor move|set <x> <y>` moves the pointer.

## Touchpad gestures

`bindgesture` runs a command when the fingers lift, as in sway. With `poise_follow` it moves
something that follows the fingers, and that you can take back halfway:

```
bindgesture swipe:3:horizontal poise_follow strip workspace
bindgesture swipe:3:up focus parent
bindgesture pinch:4:inward exec fuzzel
unbindgesture swipe:4:vertical
```

| `poise_follow` | The swipe | What it does |
| --- | --- | --- |
| `workspace` | `swipe:<fingers>:horizontal` | Moves the workspaces sideways |
| `strip` | `swipe:<fingers>:horizontal` | Scrolls a workspace with the `scrolling` layout. Has no use anywhere else |
| `overview` | `swipe:<fingers>:vertical` | Up opens the overview, down closes it |

With more than one, the first that has a use follows: `strip workspace` scrolls where there is a
strip, and moves the workspaces everywhere else.

Without a line of yours:

| Swipe | What follows |
| --- | --- |
| Three or four fingers up and down | The overview |
| Four fingers sideways | The workspaces |
| Three fingers sideways | The strip, on a workspace with the `scrolling` layout |

- **A line of yours takes the place of these for its own direction only.** `swipe:4:up` leaves four
  fingers sideways as they are.
- **What nothing uses goes to the app,** as does every pinch, so an app can zoom by itself. A
  `bindgesture` for a pinch takes all pinches with so many fingers from the apps, as in sway.
  `unbindgesture swipe:4:vertical` gives the app that swipe.
- **Two lines for one gesture:** the later one counts. It is [an error](#when-a-line-is-wrong) that
  says where the other line is, or a warning when both are sway's own.
- **Two short forms:** `poise_overview_gesture 3` gives the overview and the workspaces to three
  fingers and to no other number. `poise_strip_gesture 4` does the same for the strip. Both take `2`
  to `5`, or `off`.
- Fullscreen, closing and other commands run once. They do not follow the fingers.

## Commands

Commands work in key bindings, in `for_window`, and from a terminal with `swaymsg` or `poisectl`.

### Poise's own

| Command | What it does |
| --- | --- |
| `poise_look edge\|retro` | Changes the look at once. It stays, also over a live switch, until the config names another look and is reloaded |
| `poise_window_menu` | Opens the menu of the focused window, or closes it. In the look [Retro](LOOK_RETRO.md) only; Edge has no menu, and nothing happens |
| `poise_overview [toggle\|open\|close]` | Opens or closes the overview, all workspaces as small live pictures (`overview` works too) |
| `poise_pin ...` | Keeps a workspace or a part of a window in sight as a small live picture: see [PINS.md](PINS.md#commands) |
| `poise_workspace_switcher next\|prev` | Shows the workspaces of the screen in a row, the last used first, for as long as you hold the modifier: see [the switcher](#the-workspace-switcher) |
| `poise_workspace_title <workspace> <text>` | What the overview and the switcher call that workspace. Without a text: its own name again |
| `poise_engine manual\|dwindle\|master-stack\|scrolling\|floating` | Layout of the focused workspace; with `floating`, windows open floating there: see [LAYOUTS.md](LAYOUTS.md) |
| `poise_maximize [enable\|disable\|toggle]` | A floating window fills the space that the panels leave, and goes back to its place. Fails for a tile |
| `poise_layout ...` | A change inside that layout: `master_count`, `master_ratio`, `stack_zoom`, `promote`, `column_width`, `scroll`, `center`, `consume`, `expel`, `toggle_split`, `swap_split`, `balance`, `preselect` |
| `poise_window_zoom <percent>\|+<n>\|-<n>\|reset` | Zooms a window in its place: its app gets more room, smaller, or less room, larger: see [LAYOUTS.md](LAYOUTS.md#zoom-any-window) |
| `poise_window_scale <factor>\|+<d>\|-<d>\|reset` | Shows a window larger or smaller, without telling the app |
| `poise_undo`, `poise_redo` | Takes back the last step, or does it again: what an AI agent changed, a tile you dropped, or an edge you dragged. Only the layout goes back: screens, settings such as gaps, and what an app says of itself stay as they are now. Fails when there is none |
| `poise_approve`, `poise_reject` | Says yes or no to what an AI agent asks, shown at the top of the screen. Only alone in a `bindsym` or `bindcode`, and without a default key: see [AI_NATIVE_GUIDE.md](AI_NATIVE_GUIDE.md#3-say-yes-or-no) |
| `poise_private_layer <namespace> on\|off\|auto` | As the setting, which wins where the config has it. It stays, also over a reload and a live switch |
| `poise_config_error close` | Takes the box with the errors of the config off the screen |
| `floating_snap on\|off\|toggle` | As the setting |

Other commands that start with `poise_` (`poise_screenshot`, `poise_click` and more) are
for tests. They can change at any time. To look inside Poise, use `poisectl debug dump`.

### The workspace switcher

```
bindsym $mod+Tab poise_workspace_switcher next
bindsym $mod+Shift+Tab poise_workspace_switcher prev
```

- **A tap goes back** to the workspace you used before this one. Another tap returns.
- **Hold the modifier and press again** to go further back, at most eight. `prev` goes the other way.
  Nothing switches until you let go of the modifier; then you are there. It works with any modifier.
- **`p`** [pins](PINS.md) the workspace in the middle, or unpins it. The sign of a pin says that it is.
- **Escape** goes nowhere, and so does letting go where you started.
- **A click** beside the middle steps that way. In the middle it goes there.
- While it is up, all other keys are its own, except those for the volume and the like (`XF86...`).
- The switcher and the overview never mix: while one is up, the other does not open.
- It shows the focused screen. Below the middle are the workspace's key, its name and its apps.
- Without a modifier, as from a gesture or `swaymsg`, `next` is a tap.

### Settings that are commands too

These take the values of the setting, change it at once and hold until a `reload`:

- `default_border`, `default_floating_border`, `font`, `title_align`, `titlebar_padding`
- `corner_radius`, `smart_corner_radius`, `animation_duration_ms`, and every line of `poise_edge`
- `blur_xray`, `blur_passes`, `blur_radius`, `blur_noise`, `blur_brightness`, `blur_contrast`,
  `blur_saturation`
- `shadow_blur_radius`, `shadow_offset`, `shadow_color`, `shadow_inactive_color`
- `default_dim_inactive`, `dim_inactive_colors.unfocused`, `dim_inactive_colors.urgent`
- `poise_pin_size`, `poise_pin_corner`

A new default for borders, blur, shadows or dimming does not reach a window that has its own.

### For one window

For the focused window, the one that criteria name (`swaymsg '[app_id="mpv"] opacity 0.8'`), or in a
`for_window` rule:

| Command | What it does |
| --- | --- |
| `border none\|normal [<n>]\|pixel [<n>]` | No border, or one of `0` to `20` pixels. `normal` has a title bar where the look has one, `pixel` never. Without a number, the width of `default_border` |
| `opacity [set\|plus\|minus] <n>` | How much of the window shows, `0` to `1`. What is behind it is blurred when blur is on |
| `dim_inactive <n>` | As `default_dim_inactive`, for this window |
| `blur on\|off\|toggle`, `shadows on\|off\|toggle` | Blur behind it, and a shadow under it, a tiled one too |
| `corner_radius <n>` | Only with criteria or in `for_window`. Without them it is the setting for all windows |
| `poise_private on\|always\|off\|toggle` | Keeps the window out of screen shares, see below |

#### Private windows

```
for_window [app_id="org.keepassxc.KeePassXC"] poise_private on
```

You see the window as always. Who watches your screen share sees a grey area in its place, and it
cannot be shared alone. Your own screenshots still show it; with `always` they do not. A new rule
holds at once for windows that are open.

**It has a limit.** Poise recognizes a share by the program that asks (browsers, Teams and OBS go
through the "portal") or by a second picture of the same screen. A recorder that you start yourself
and that asks as a screenshot tool does gets one picture with the window in it, its first. `always`
closes that too. And Poise covers windows, not what others say about them: a notification can still
show what is in a chat, unless you have `poise_private_layer <namespace> on` for notifications.
[More on what it does and does not do](PRIVATE_WINDOWS.md).

### Sway's and SwayFX's

| Command | In Poise |
| --- | --- |
| `nop`, `kill`, `reload`, `exit`, `exec`, `exec_always`, `mode` | As sway |
| `focus`, `move`, `resize`, `swap`, `split`, `splith`, `splitv`, `splitt`, `layout` | As sway |
| `floating`, `sticky`, `fullscreen`, `scratchpad`, `mark`, `unmark`, `urgent` | As sway, but every app may ask for attention |
| `title_format` | A fixed text for the title. Not with `%title` and the like |
| `workspace`, `rename` | As sway. `workspace_auto_back_and_forth` counts for `workspace`, not for `move ... to workspace` |
| `gaps` | As sway: `gaps <kind> all\|current set\|plus\|minus\|toggle <n>`, with the kinds of the setting. `current` is the focused workspace alone |
| `workspace <name> gaps <kind> <n>` | As the setting |
| `output` | `power on\|off\|toggle`, `bg`, and the settings above |
| `seat` | Only `cursor move\|set` and `hide_cursor`, which holds until a reload, also over a live switch |
| `hide_lone_tab`, `layer_effects`, `workspace_transform` | As the SwayFX fork |
| `lock_fade on\|off [<ms>]` | Only with `swaymsg`: a lock program sends it just before it locks, so that the lock screen fades in |
| `client.focused`, `client.focused_inactive`, `client.unfocused`, `client.urgent` | As the setting, and the same colours count. They fade in, and stay until the next `reload`: see [LOOK_EDGE.md](LOOK_EDGE.md#light-and-dark) |

## Read, but without effect

Configs made for sway hold these lines, so they are warnings and no errors: the log and `poise
--check-config` name each kind once. As a command, what does nothing fails and says why, and what
does only a part succeeds with a `warning` in the reply. `poisectl` ends with status 2 when a command
failed, as `swaymsg` does.

**In the config file**

| Line | What Poise does |
| --- | --- |
| `mouse_warping output\|container` | The pointer stays where it is |
| `hide_edge_borders vertical\|horizontal\|both` | The borders stay |
| `hide_edge_borders --i3` | Write `hide_lone_tab on` |
| `titlebar_border_thickness` | Nothing |
| `default_border normal` | Read as `pixel`: a tile has no title bar. The width counts |
| `default_border csd`, `default_floating_border csd` | Read as `normal`: an app that wants its own title bar has it |
| The colour after the picture in `output <name> bg` | The space that the picture leaves free keeps the default colour |
| `bindsym` and `bindcode` for mouse buttons | Nothing |
| `--input-device` for `bindsym`, `bindcode` and `bindgesture` | The binding is for every device |
| The criteria `[instance=...]` and `[id=...]` | They match no window |
| `shadows`, `blur_xray` and `liquid_glass_debug` in `layer_effects` | Nothing |
| `bar`, `no_focus`, `tiling_drag`, `tiling_drag_threshold`, `show_marks`, `new_window`, `new_float`, `default_orientation`, `titlebar_separator`, `primary_selection`, `popup_during_fullscreen`, `force_display_urgency_hint`, `force_focus_wrapping`, `swaybg_command`, `swaynag_command`, `create_output`, `client.focused_tab_title`, `allow_tearing`, `scratchpad_minimize`, `shadows_on_csd`, `blur_ignore_transparent` | Nothing. Start a bar with `exec` |
| `unbindsym`, `unbindcode`, `unbindswitch` | The binding stays |
| `workspace <name>` alone | Poise starts on its first workspace |
| `tool_mode` and `clickfinger_button_map` in `input` | Nothing |
| `xkb_numlock` and `xkb_capslock` in `input` for one keyboard | Nothing: all keyboards share their locks |
| `clockwise` and `anticlockwise` after `output <name> transform <angle>` | The angle counts from upright, not from now |

An `include` of a file that is not there is a warning, and one with `*`, `?` or `[` that finds no
file is silent, as in sway. Of `client.focused` and the others, only the colours named
[above](#sways-settings) count, which passes without a line in the log.

**As a command**

| Command | What Poise does |
| --- | --- |
| `border csd` | Read as `border normal`, with a warning |
| `output` with a part of sway's that Poise does not have, `bg` with a colour after the picture, `transform` with `clockwise` | The other parts count, with a warning |
| `title_format` with `%title` and the like | Fails: the window keeps its own title. `title_format %title` alone takes a fixed text away |
| `urgent deny` | Fails: the app may still ask for attention |
| `inhibit_idle`, `max_render_time`, `allow_tearing`, `shortcuts_inhibitor` | Fail |
| `output` with something that nobody has | Fails, and none of it counts |
| `layer_effects` with an effect that nobody has | Succeeds with a warning, as in SwayFX, and none of it counts |
| `mode` with a name that the config does not have, `output` with one that is not connected | Fails |

These work in the config file only; as a command they fail and say so, so change them there and
`reload`: `seat` (but for `cursor move`, `cursor set` and `hide_cursor`), `workspace <name>
output`, `set`, `bindsym`, `bindcode`, `bindswitch`, `bindgesture`, `unbindgesture`, `assign`, `include`,
`floating_modifier`, `floating_minimum_size`, `floating_maximum_size`, `focus_follows_mouse`,
`focus_wrapping`, `focus_on_window_activation`, `hide_edge_borders`, `mouse_warping`, `smart_gaps`,
`smart_borders`, `titlebar_border_thickness`, `workspace_layout`, `workspace_auto_back_and_forth`,
`xwayland`, `settle_hold_ms`, `poise_keep_ready`, `poise_ai_socket`, `poise_overview_gesture`, `poise_strip_gesture`
and `poise_zoom_modifier`.
`client.placeholder` and `client.background` do nothing at all, as in sway.

## Keys without a config

With no config at all, Poise makes one for what is installed, and a note in the middle of the screen
names the most important keys until the first window opens. `poise --default-config` prints that
config, as a start for one of your own:

```sh
mkdir -p ~/.config/poise
poise --default-config > ~/.config/poise/config
```

| Keys | What they do |
| --- | --- |
| `Super+Return` | Terminal: the first of foot, alacritty, kitty, ghostty, wezterm, konsole, gnome-terminal and xterm that is installed |
| `Super+D` | Launcher: the first of fuzzel, wofi, rofi, tofi, bemenu and wmenu |
| `Super+Ctrl+L` | Lock with swaylock or gtklock. Only if the system has a PAM file for it, because without one nobody could unlock the screen |
| The keys for sound and brightness | With `wpctl` or `pactl`; with `brightnessctl` or `light`. They work while locked |
| `Print`, `Shift+Print` | With `grim`: the screen into a file. With `slurp` and `wl-copy` too: a part of it to the clipboard |
| `Super+Q`, `Super+Shift+Q` | Close the window |
| `Super+H/J/K/L` or the arrows, with `Shift` | Move the focus; move the window |
| `Super+1` to `9`, with `Shift` | Go to a workspace; send the window there |
| `Super+B`, `Super+V` | Split side by side; split one above the other |
| `Super+W`, `Super+S`, `Super+E` | Tabbed; stacked; back to split |
| `Super+F`, `Super+Shift+Space` | Fullscreen; floating |
| `Super+Tab` | Overview |
| `Super+Shift+C`, `Super+Shift+E` | Reload the config; log out |

A key whose program is not installed is left out, and `poise --default-config` shows it as a comment.
Other packages, such as a panel, can add to these settings with files in `/etc/poise/config.d` whose
name ends in `.conf`. Of two bindings for one key the last one counts. Somebody with a config includes
such a file themselves.

These keys work with every config:

| Keys | What they do |
| --- | --- |
| `Ctrl+Alt+F1` to `F12` | Another text console. Works while locked |
| `Ctrl+Alt+Shift+Escape` | Emergency exit, on a real screen. Not while locked |

A config without a single key binding has the keys above from `Super+Q` on, without the arrows. It
also has `Super+O` for a small preview of the window, and `Super+Return` for the terminal (`terminal`
in TOML, default `alacritty`).

## The TOML file

These are all keys with their defaults. A key that is left out keeps its default. Rules and key
bindings are easier to write in sway's syntax, and one file cannot mix the two.

<!-- The test reads this block: it must be exactly Poise's defaults. -->

```toml
terminal = "alacritty"
focus_follows_mouse = "yes"
focus_wrapping = "yes"
focus_on_window_activation = "smart"
overview_swipe_fingers = [3, 4]
workspace_swipe_fingers = 4
strip_swipe_fingers = 3
startup_exec = []
startup_exec_always = []
keep_ready = []
xwayland = "enable"
renderer = "auto"
ai_socket = false
config_error = true

# Lists and tables that are easier to write in sway's syntax.
outputs = []
window_rules = []
window_assigns = []
workspace_outputs = []
custom_keybindings = []
switch_bindings = []
gesture_bindings = []
swipe_follows = []
zoom_modifier = "floating_and_ctrl" # or "off", or { keys = { super_key = true } }
layer_effects = {}

[floating_modifier]
modifier = { super_key = true, alt = false, ctrl = false, shift = false, mod5 = false }
inverse = false

[layout]
inner_gap = 4.0
outer_gap = 0.0
default_layout = "splith"
smart_gaps = "off"
workspace_auto_back_and_forth = false
floating_minimum_size = [75, 50]
floating_maximum_size = [-1, -1]  # -1: the size of the screen
floating_snap = true
settle_hold_ms = 50

[pins]
size = "medium"
corner = "bottom_right"

[appearance]
look = "edge"
border_width = 2.0
smart_borders = "off"
hide_edge_borders = "none"
corner_radius = 12.0
smart_corner_radius = false
corner_exponent = 3.2             # 2 is a circle, higher is squarer
hide_lone_tab = false
spring_stiffness = 420.0
animate_layout = true
animation_duration_ms = 250.0
open_scale = 0.92
focused_border = { l = 0.74, c = 0.14, h = 235.0, alpha = 1.0 }    # Oklch

[appearance.blur]
enabled = false
xray = false
passes = 3
radius = 5.0
noise = 0.02
brightness = 0.9
contrast = 0.9
saturation = 1.1

[appearance.shadow]
enabled = false
blur_radius = 20.0
offset = [0.0, 0.0]
color = { r = 0.0, g = 0.0, b = 0.0, a = 0.49803922 }

[appearance.dim]
amount = 0.0
unfocused = { r = 0.0, g = 0.0, b = 0.0, a = 1.0 }
urgent = { r = 0.5647059, g = 0.0, b = 0.0, a = 1.0 }

[appearance.edge]                 # the keys of poise_edge
lone_ring = false
next_window = 1400.0
lines = true
tone = "auto"
shadows_under = "loose"
tabs = "glass"

[input]
xkb_layout = "us"
xkb_numlock = false
repeat_delay = 200
repeat_rate = 40
shortcuts_inhibitor = "enable"
shortcuts_inhibit_escape = "Mod4+Escape"  # takes the keys back from an app that holds them all

[input.pointer]
accel_profile = "adaptive"
pointer_accel = 0.0
natural_scroll = false

[input.touchpad]
accel_profile = "flat"
pointer_accel = 0.2
natural_scroll = true
tap = false
dwt = true
middle_emulation = true
click_method = "clickfinger"
scroll_factor = 0.35

[wallpaper]
mode = "fill"
```

These have no default value and are left out above:

| Key | Values |
| --- | --- |
| `appearance.font` | As sway's `font`: `"Sans Medium 10"`. Without it, the system's sans-serif |
| `appearance.floating_border_width` | Number. Without it, `border_width` |
| `appearance.floating_border` | `"normal"`, `"pixel"` or `"none"`, as `default_floating_border` |
| `appearance.shadow.inactive_color`, `appearance.titles` | Easier in sway's syntax |
| `appearance.edge.corner_shape` | As in `poise_edge`. Without it, `corner_exponent` |
| `appearance.edge.open_scale` | As in `poise_edge`. Without it, `appearance.open_scale` |
| `[appearance.edge.animation]` | `open`, `close`, `move`, `ring`: a time in ms, or `"off"`. Without `move`, `spring_stiffness` counts |
| `layout.side_gaps` | `{ top = 0, right = 0, bottom = 0, left = 0 }`, each in place of `outer_gap` |
| `[workspace_gaps.<name>]` | `inner`, `top`, `right`, `bottom`, `left`, for one workspace |
| `input.xkb_variant`, `input.xkb_options` | As sway |
| `[input.devices."<which>"]` | The settings of the table in [Input](#input-output-and-seat), by their names there, for an identifier, `type:...` or `*`. They win over the keys above |
| `input.xcursor_theme` | `{ name = "...", size = 24 }` |
| `input.hide_cursor` | `{ after_ms = 3000, when_typing = true }`; either can be left out |
| `wallpaper.path` | A picture, or `"#rrggbb"` with `mode = "solid_color"` |
| `[[outputs]]` | `name`, `mode = { width, height, refresh_mhz }`, `scale`, `position = [x, y]`, `enabled`, `transform`, `adaptive_sync`, `hdr`, `sdr_brightness`, `wallpaper` |

For what the file does not set, the look `edge` uses its own values: `border_width` 2,
`corner_radius` 16, `corner_exponent` 2, `animation_duration_ms` 300, `open_scale` 0.96, and shadows
on.

`renderer` is `"auto"`, `"gles"` or `"vulkan"`. `auto` is Vulkan where a real graphics card can do
what Poise needs, else GLES. The file `~/.config/poise/no-vulkan` makes `auto` GLES, also with a
config in sway's syntax: see [VULKAN.md](VULKAN.md#choose-gles). `poise --renderer` wins over both.

## Environment variables

| Variable | Default | What it does |
| --- | --- | --- |
| `POISE_LOG` | `info,smithay=warn` | What is logged. `RUST_LOG` counts when it is not set |
| `POISE_LOG_FILE`, `POISE_LOG_JOURNAL` | on | `0` turns off the log file, or the systemd journal |
| `POISE_HOST` | on | `0`: the login session starts Poise without poise-host |
| `POISE_SYSTEMD_SESSION` | on | `0`: Poise does not touch the systemd user session |
| `POISE_XWAYLAND_SATELLITE` | found on `PATH` | The xwayland-satellite to use |
| `SWAYSOCK`, `POISE_AI_SOCK`, `POISE_AI_TOKEN` | set by Poise, except the token | Where `poisectl` connects. `POISE_AI_SOCK` only with `poise_ai_socket on` |
| `XCURSOR_THEME`, `XCURSOR_SIZE` | `default`, `24` | The pointer. `seat * xcursor_theme` wins |
