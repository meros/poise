# Sway compatibility

Poise reads sway configs, understands sway's commands and answers sway's IPC. This page is for
people who bring a config, scripts or a bar from sway: it lists every command that works on the
window tree, what Poise does differently and why, and the programs that work. The reference is sway
1.12.

- [Two rules](#two-rules)
- [Commands](#commands)
- [Criteria and IPC](#criteria-and-ipc)
- [Deliberate differences](#deliberate-differences)
- [Programs for sway](#programs-for-sway)
- [Focus requests, and where apps open](#focus-requests-and-where-apps-open)
- [Windows that nobody sees](#windows-that-nobody-sees)
- [Touchscreens and pens](#touchscreens-and-pens)
- [Panels when a screen goes away](#panels-when-a-screen-goes-away)

In short:

- **Works:** the window tree, criteria, marks, modes, the scratchpad, `for_window`, `assign`, `no_focus`,
  outputs, input devices, and the IPC that Waybar and most scripts use.
- **Ignored:** a list of [settings](SETTINGS.md#read-but-without-effect), such as `bar` blocks.
- **Differs:** a few [defaults and corner cases](#deliberate-differences).

To see what your own config uses that Poise does not have, run `poise --check-config`.
[SETTINGS.md](SETTINGS.md#sways-settings) covers the settings.

## Two rules

1. **What has a name in sway means the same in Poise.** Poise's own commands start with `poise_`. A
   few lack the prefix: `floating_snap`, `settle_hold_ms`, `lock_fade`, short forms such as
   `overview`, and `adaptive_sync fullscreen`, `sdr_brightness` and `overlays` under `output`.
2. **What Poise cannot do gives an error.** A command that fails gives
   `success: false` with a reason and changes nothing. One that does only a part of what it does in
   sway succeeds with a `warning` beside `success`.
   [SETTINGS.md](SETTINGS.md#read-but-without-effect) lists both.

Things that have no place in sway's protocol have their own way in: changing the build goes through
[`poise-host`](LIVE_SWITCH.md), AI agents use [`POISE_AI_SOCK`](AI_AGENTS.md), and
`poisectl debug dump` uses an IPC message of its own, 0x1000.

## Commands

Every command works from key bindings, over `SWAYSOCK` and through `poisectl`; on windows and on
whole containers; on what has the focus or what `[criteria]` select.

| Command | In Poise |
| --- | --- |
| `focus left\|right\|up\|down` | As sway: through nested, tabbed and stacked containers, then to the next output, then `focus_wrapping` (`no`, `yes`, `force`, `workspace`). Among floating containers by distance. |
| `focus parent\|child\|next\|prev [sibling]` | As sway, up to the workspace itself. |
| `focus tiling\|floating\|mode_toggle` | As sway. |
| `focus output <name\|direction>` | As sway; past the last output it goes on from the other end. |
| `[criteria] focus` | As sway: shows a scratchpad container, ends fullscreen of what covers it, raises a floating one. |
| `move left\|right\|up\|down [<px> px]` | As sway: past siblings, into and out of splits, around the whole workspace, to the next output. Floating containers move by pixels (default 10). |
| `move [container\|window] [to] workspace <name>\|number <n>\|next\|prev\|next_on_output\|prev_on_output\|current\|back_and_forth` | As sway. `--no-auto-back-and-forth` is accepted. |
| `move [container\|window] [to] output <name\|direction\|current>` | As sway. |
| `move [container\|window] [to] mark <mark>` | As sway. |
| `move [container\|window] [to] scratchpad`, `scratchpad show` | As sway, with whole containers and the same order of showing. |
| `move [absolute] position <x> <y>\|center\|cursor\|mouse\|pointer` | As sway, in `px` and `ppt`. |
| `move workspace [to] output <name\|direction\|current>` | As sway, but it [stops at the last output](#moving). |
| `workspace <name> output <name \| "make model serial">...` | As sway. A workspace remembers the outputs it was on, best first, and returns to the best one that is connected. Unlike sway, equal monitors without a serial are told apart by their ports. |
| `split h\|v\|t\|n` and the long forms, `splith`, `splitv`, `splitt` | As sway; `split none` removes the split around an only child. |
| `layout default\|splith\|splitv\|tabbed\|stacking` | As sway; `default` returns to the last split layout. |
| `layout toggle [split\|all]`, `layout toggle <list>` | As sway. |
| Title bars of `tabbed` and `stacking` containers | As sway, also on floating and fullscreen containers: a click focuses what had focus last in that tab, the wheel goes through the tabs (round at the ends), and a middle click closes a window. `deco_rect` has their place. |
| `floating_modifier` and the left button on a tile | As sway: to a side of a tile, in its place, or among tabs, with a [preview of where it lands](LAYOUTS.md#dragging-a-tile). A tab, and the title bar of a tile in the look `retro`, need no modifier, as with sway's `tiling_drag`, which itself is not read. |
| A tab dragged out of a browser (`xdg-toplevel-drag`) | Sway does not have it: there the tab opens as a window once you let go. In Poise it [follows the pointer](LAYOUTS.md#a-tab-dragged-out-of-an-app) as a dragged tile does. |
| `swap container with id\|con_id\|mark <arg>` | As sway: place, size, floating and fullscreen state change hands; focus stays on the same container. |
| `resize grow\|shrink <edge or axis> [<n> [px\|ppt] [or <n> ppt]]` | As sway: changes the nearest container that has a neighbour on that side. |
| `resize set [width] <n> [px\|ppt] [[height] <n> [px\|ppt]]` | As sway. |
| `floating`, `sticky`, `fullscreen [enable\|disable\|toggle] [global]` | As sway, also for containers with children, and for [whole workspaces](#whole-workspaces-and-containers). |
| `mark [--add\|--replace] [--toggle] <m>`, `unmark [<m>]` | As sway. |
| `border none\|normal [<n>]\|pixel [<n>]\|toggle` | As sway, `0` to `20`: `normal` has a title bar and `pixel` none. In the look `edge` a tile has none either way. An app that wants its own title bar keeps it and gets none from Poise; `csd` is read as `normal`. |
| `gaps <kind> all\|current set\|plus\|minus\|toggle <n>`, `workspace <name> gaps <kind> <n>` | As sway, with `inner`, `outer`, `horizontal`, `vertical`, `top`, `right`, `bottom` and `left`. `workspace <name> gaps` works at once too; in sway only for a workspace that is made later. More than `500` is refused. |
| `opacity [set\|plus\|minus] <n>` | As sway, with window, border and shadow together. A result below `0` or above `1` is refused. |
| `inhibit_idle focus\|fullscreen\|open\|visible\|none` | As sway, but for [screens that are off](#idle). |
| `title_format` | As sway, but for markup and `%sandbox_*`: `<b>` and the like are left out of the format, whatever the `font`, and the sandbox names are empty. What an app puts in its title is never markup. |
| `kill` | As sway: asks every window of the container to close. |
| `workspace_layout`, `focus_wrapping` (config) | As sway. |
| Lists with `;` and `,` | `;` ends the scope of criteria, `,` keeps the same matches. An invalid command ends the list, one that fails does not. |

## Criteria and IPC

**Criteria:** `con_id`, `con_mark`, `app_id`, `class`, `instance`, `title`, `shell`, `workspace`,
`pid`, `id`, `urgent`, `floating`, `tiling` and `all`, with regular expressions and `__focused__`. X11 apps
run through xwayland-satellite, an ordinary Wayland client, so Poise does not know X11 ids: `id` and
`swap container with id` match nothing. `window_role`, `window_type`, `tag` and the criteria for
sandboxes give an error. A window stops being urgent as soon as it has the focus; sway waits half a
second when it was on another workspace, as Poise has no `force_display_urgency_hint`.

**`get_tree`** has sway's shape: the focus order of every container, `floating`, `scratchpad_state`,
the hidden `__i3` output for the scratchpad, and `representation`. `border` is `normal` for a window
with a title bar by Poise, whose `deco_rect` is above its `rect`; `csd` for a floating one whose app
asked to draw its own; else `pixel` or `none`.

**Events** for `window` and `workspace` always carry the full node; `close` and `empty` have it as
it was before it went away. Changes come as `window` events (`move`, `floating`, `fullscreen_mode`,
`mark`, `urgent`). As in sway, there is no `window` event when nothing gets the focus.

**Missing:**

- In `get_outputs`: `features`, `hdr`, `allow_tearing`, `max_render_time` and `scale_filter`.
  Outputs in `get_tree` have only `current_workspace` of its fields.
- On windows: `max_render_time`, `allow_tearing`, `tag` and `sandbox_*`.

### Poise's own events

Only a program that subscribes to them by name gets these. [PANELS.md](PANELS.md) covers what else
Poise offers to bars and launchers.

- **`poise_overview`**, with `change` `open` or `close`.
- **`poise_config`**, when the config was read, and once right after you subscribe, with `first`
  `true`, so that a panel that starts later knows the state too.
- **`poise_pins`**, when a [pin](PINS.md) comes, goes or changes, and once right after you subscribe.
  [PANELS.md](PANELS.md#pins) lists the fields.
- **`poise_news`**, when a command did something that the screen may not say by itself, such as another
  layout. [PANELS.md](PANELS.md#news_event) lists the fields.

| Field of `poise_config` | Holds |
| --- | --- |
| `change` | `loaded` or `failed` |
| `errors`, `warnings` | Lists of `file`, `line`, `directive` and `message`. `line` is 0 when it is about the whole file |
| `in_force` | Which settings count: `all` of the file's, the `rest` of it (at the start, without the lines with an error), those from `before` a reload that failed, or the `defaults` |

## Deliberate differences

Poise differs from sway where sway seems to do something by mistake, or where Poise's own features
need it.

### Defaults

These apply until your config sets them:

| Setting | Poise | sway |
| --- | --- | --- |
| `repeat_delay`, `repeat_rate` | 200, 40 | 600, 25 |
| Touchpads | Natural scrolling, `flat` acceleration at 0.2, scroll factor 0.35 | libinput's defaults |
| `gaps inner` | 4 | 0 |
| `floating_modifier` | `Mod4` | none |

### Moving

- After a move, sway removes a redundant pair of nested splits and puts their children back in
  reverse order. Poise keeps the order, as i3 does.
- `move workspace to output <direction>` stops at the last output and says that there is none in
  that direction. Sway goes on from the other end, so with two outputs a key held a little long
  brings the workspace back.
- With a whole workspace focused, or a fullscreen window whose workspace has just moved,
  `move container to output <direction>` counts from the output that the workspace is on. Sway can
  measure from the top left corner of all outputs, and pick another output or none.
- A container that goes to another output by itself counts as a workspace switch, so
  `workspace back_and_forth` returns to where it came from. In sway it can stay where it is.
- A tiled window that starts to float keeps its place and shrinks a little. Sway uses the size that
  the app first asked for.

### Mouse buttons

These are about `bindsym` and `bindcode` for mouse buttons:

- With `--release`, the app and Poise see nothing of the press either. In sway they do, so the press
  on a title bar also starts a drag, and then the command does not run.
- The wheel runs the command once for each click of it. Sway runs it for each event, so a touchpad
  runs it many times. In Poise a touchpad counts as far as a click of the wheel goes. A
  `scroll_factor` counts too: with `0.5` it takes two clicks.
- The left button on a button in a title bar presses that button. Sway draws none.
- In the overview and the workspace switcher the mouse has its own meaning, and no binding runs.
- A finger or a pen that stands in for the mouse runs bindings too, as [it does for
  apps](#touchscreens-and-pens).
- `binding` events name the buttons as the config does. Sway says `button3` for the middle one.

### Failures

- A failed command changes nothing. In sway, `move container to mark` with a wrong mark, and other
  failing moves of a whole workspace, leave a new split behind.
- Commands that cannot do anything, such as `resize set` at the limit, say why not. Sway sometimes
  reports success.
- `resize` in a direction that an outer split handles reports success. In sway it works, but reports
  "Cannot resize any further".
- Words for on and off are `enable`, `on`, `yes`, `true`, `1`, `active`, their opposites, and
  `toggle`. Anything else is an error. Sway reads unknown words as `disable`.

### Focus

- When the focused container leaves or closes, the last window that stays gets the focus, also when
  the focus comes back later by `focus output`. So does a window that is moved to an empty workspace
  with the focus. Sway can leave it on the workspace or on a split, so that what you type goes
  nowhere. A workspace that got the focus by `focus parent` keeps it in both.
- `focus output` goes to the workspace that the output shows. In sway it goes to a hidden one when a
  window there was made fullscreen from elsewhere, as with `[con_mark=m] fullscreen`.
- When the last window leaves a container that is fullscreen on all outputs, the focus stays. In
  sway it can go along.
- While something is fullscreen on all outputs, the focus stays there. In sway `focus output`, and
  sometimes `workspace next`, move it to a workspace that cannot be seen.
- A window that opens inside a fullscreen container, where it can be seen, gets the focus, as in i3.
  In sway nothing that opens on a workspace with something fullscreen does.
- `scratchpad show` for the last window on a hidden workspace of another output leaves that output
  as it is. In sway it then shows the empty workspace.
- Moving an unfocused window to the scratchpad leaves the focus where it is, and focus inside a
  container that moves to another workspace stays on the workspace it left.
- An open menu that asks for it (`xdg_popup.grab`) has the keyboard, as xdg-shell says and as in GNOME and
  KDE. In sway it stays on the menu's window. The keys go to the same app either way.
- A new split around existing containers takes over their place in the focus order. In sway it comes
  last until it is focused.

### Whole workspaces and containers

- Commands work at every level of the tree. On a workspace (`focus parent` up to the top),
  `fullscreen`, `sticky`, `mark`, `swap` and `move left|right|up|down` act on everything tiled there
  as one container. Sway ignores or refuses them.
- `layout` on a floating split changes that split. Border, title, blur and shadow settings go to
  every window of a container.
- When a sticky container is split or flattened, the new outer container is sticky.

### Fullscreen

- `bottom` and `top` layer surfaces, such as bars, are hidden on an output that something fullscreen
  covers, so they do not show through gaps or translucent windows. A `top` surface with exclusive
  keyboard focus, such as a launcher, stays above. `overlay` surfaces always show.
- While workspaces change places, these surfaces stay where they are: a workspace with something
  fullscreen moves above them, every other one below them.
- At most one container on a workspace is fullscreen. One that arrives, even deep inside another
  container, stays fullscreen, and the one that was there ends. Sway checks only the container
  itself, and can then have two.
- A window that becomes fullscreen on all outputs leaves a fullscreen container around it as it is,
  as in sway, so that container covers its workspace again afterwards. Any other fullscreen
  container on that workspace ends. In sway it stays, and then hides the window with the focus.
- A hidden scratchpad container cannot be made fullscreen.
- `resize` of something fullscreen changes its tile, which you see when fullscreen ends. Sway often
  takes the size of the screen for that of the tile, and the tile gets another size than you asked for.
- Dialogs of any window in a fullscreen container show above it, not only those of a fullscreen
  window. `popup_during_fullscreen smart` is the only mode.
- A floating window dragged over another output's fullscreen window shows above it and changes
  nothing by passing. Dropped there, or moved there by `move position`, it ends that fullscreen, so
  that it is in sight with the focus. In sway it has the focus behind the fullscreen window.

An app that asks for fullscreen itself, as for a video, F11 or a game, also through X11, gets it as
in sway: on its own workspace, or on the visible workspace of the output it names. A window with the
focus takes it along; one that opens fullscreen on another output does not take it there.

### Floating windows

- A floating window dragged to a screen edge [snaps](LAYOUTS.md#snapping) to half, a quarter or all
  of the screen, unless you set `floating_snap off`.
- Escape during a drag gives a floating window its old place and size back.
- A floating window can be maximised with `poise_maximize`, and a workspace can open its windows
  floating with `poise_engine floating`. Apps and taskbars can maximise a floating window too, and
  minimise it into the scratchpad, on every workspace. In sway both requests change nothing, as they
  do here for a tile. `wm_capabilities` says which of them works.
- Taskbars see a window that is hidden in the scratchpad as minimised.
- A floating window follows when its app changes its size, and its upper left corner stays, as in sway.
  A dialog that is still in the middle, where it opened, stays there. An app that answers a size from you
  or a rule with another size does not change it; in sway the window takes the answer. While the pointer
  resizes a window, and while it fills the screen or a side of it, it keeps its size.
- A menu that asks for it (`xdg_positioner.set_reactive`) keeps inside the screen when its window moves. In sway it
  keeps its place at the window.
- An app that asks to draw its own title bar may do so everywhere. In sway only a floating one may,
  so its size changes when it starts to float.

### Blur of panels

- `blur_ignore_transparent` in `layer_effects` is on without a word. In SwayFX it is off until you
  write it, so that `blur enable` alone blurs the gaps of a bar too.
- The blur fades in from a clear pixel to one with an alpha of 0.05. In SwayFX every pixel that is not
  wholly clear has all of it, which gives round corners a hard edge and lets the blur jump in when a
  panel fades in.

### Pointer

- The pointer crosses from screen to screen only where they touch, and slides along every other
  edge. In sway a fast flick can land on a screen that does not touch there. A screen with a gap
  around it can be reached from the nearest place. When a screen moves or changes scale, the pointer
  keeps its place on it.
- `hide_cursor when-typing` leaves the pointer alone while an app has locked or confined it. In sway
  the app loses it, which disturbs games. An unknown word after `when-typing` is an error; sway
  reads it as `disable`.
- `mouse_warping` moves the pointer after the same commands as in sway, after a click in a taskbar,
  and when a window opens or closes; not after `move` or `swap`. Unlike in sway it leaves a pointer
  that is in use: while a button is down, something is dragged, or an app with the focus has locked
  or confined it. So a binding for a mouse button does not move it, and one for the wheel does. A
  window that closes moves it only if it had the focus.

### Idle

On a screen that `output ... power off` turned off, a window is not in sight. So neither an app there
that asks for the screen to stay on nor `inhibit_idle fullscreen` or `visible` keeps the session awake.
In sway they do.

### Other layouts

[Dwindle, master-stack and scrolling](LAYOUTS.md) have an order of their own and show no
splits or tabs, so `split` and `layout` fail there and change nothing, except in a floating or
fullscreen container. `focus` and `move` go by where the windows are, and `focus next|prev` through
the order. `focus parent` goes to the next container with more windows. In master-stack `resize width` moves the edge between the
columns, and `resize height` gives an error.

## Programs for sway

These work with Poise. Programs that compare the text of IPC answers, as Waybar does, get the same
text as from sway.

| Program | Notes |
| --- | --- |
| Waybar | Workspaces, window title, mode, scratchpad, tray and keyboard layout |
| Noctalia | A whole desktop shell: [setup and colours](NOCTALIA.md) |
| autotiling, swayr | Same tree as in sway |
| grim, slurp, grimshot | While locked, a picture is black. Sway shows the lock screen |
| wf-recorder | |
| swayidle, swaylock | `lock_fade` can let the lock screen [fade in](PANELS.md#lock_fade) |
| kanshi, wlr-randr | What they set stays over a [live switch](LIVE_SWITCH.md#settings) |
| fuzzel, wofi | |
| mako, swaybg, foot, wtype, wl-clipboard | |
| i3status | It writes for swaybar. Waybar can show it |

`swaybar` does not work, as Poise has no `bar { }`: the config gives a warning, and swaybar ends
with "No bar with that ID". Start a bar with `exec` instead.

Browsers and other programs that share the screen are covered in
[SCREEN_CAPTURE.md](SCREEN_CAPTURE.md).

## Focus requests, and where apps open

An app can ask for its window to come forward, with `xdg-activation`. As in sway,
`focus_on_window_activation` says what happens then:

| Value | What it does |
| --- | --- |
| `smart` | Gives the window the focus on a workspace that shows, and marks it urgent elsewhere, also in the scratchpad |
| `focus` | Goes to the window, and shows it from the scratchpad |
| `urgent` | Marks it urgent |
| `none` | Nothing |

A window that is urgent while hidden in the scratchpad marks no workspace, as in sway.
`get_tree` and the `window` event `urgent` tell of it. With `focus`, the window that asked gets the
focus. In sway it is the one used last in its container.

The app must show that you stand behind the request. Otherwise it is only marked urgent, or ignored
with `none`. You stand behind it when the token that the app shows was made by:

- an app in which you pressed a key or a button, or put down a finger or the pen, at most 10 seconds
  before. Sway asks for the keyboard focus instead;
- Poise, for what a binding or `swaymsg exec` starts. The app finds the token in
  `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`. `exec --no-startup-id` sets both too; sway leaves
  out the second.

A token is good for one window, once, for 10 seconds. `swaymsg '[...] focus'` and taskbars do not
ask: they give the focus at once. A new window on the workspace in front of you gets the focus, as
in sway, unless a `no_focus` rule is about it.

**If a clicked link only marks the browser urgent,** the terminal sends no token. Alacritty is such
a terminal, foot is not. Let the terminal open links with a script that first takes a token from
`swaymsg exec`. Never put the link itself in the `exec` command: a shell reads that.

**An app opens on the workspace where you started it,** even if it is slow and you have moved on,
and it does not take you there. It has 60 seconds; in sway it is 30. Poise knows the app by its
token, or as a child of the process it started; an X11 app only by its token. This holds for the
first window, and an `assign` rule comes first.

## Windows that nobody sees

Poise tells an app when nobody can see its window, so that it can stop working for nothing. Sway
does not. It uses the `suspended` state of xdg-shell, 3 seconds after the window went out of sight,
and takes it back before the frame that shows the window. What an app does with it is up to the app.

| Told | Not told |
| --- | --- |
| On a workspace that is not shown, or scrolled out of a strip | Seen in the overview, in a peek, or on its way in or out |
| Behind another tab or in a stack | Its picture is taken: shared, or live in a panel |
| In the scratchpad | Only covered by other windows |
| Under something fullscreen | It has not drawn anything |
| The screen is off, or locked (also when its picture is taken) | |

Covered windows are left out on purpose: a drag, or a window that turns see-through, would uncover
them with an old picture.

A change of its size, or input from an AI agent, wakes a window for 3 seconds, so that it has drawn
at the new size when you see it. A live switch keeps the state. There is no setting for it.

**A screen that is off** lets no app draw, as in sway. Its windows and panels get a frame callback
as soon as it is on again. The lock screen gets one a second meanwhile, so that it can always
finish, and so does a window whose picture is taken.

## Touchscreens and pens

These work as in sway, unless the table says otherwise. [HARDWARE.md](HARDWARE.md#support) says how
far they are covered by testing.

| | In Poise |
| --- | --- |
| `input <device> map_to_output <name \| "make model serial" \| *>` | For touchscreens and pens, also with `type:touch`, `type:tablet_tool` and `*`. It holds when a screen is unplugged and comes back. While the screen is missing or disabled the device does nothing, and the log says once what it looked for. |
| A built-in device without that setting | Belongs to the built-in screen. |
| Apps with `wl_touch` | Several fingers, each with the surface it went down on until it comes up. A touch focuses the window, closes menus outside it and hides the mouse pointer until the mouse moves. |
| Apps with `zwp_tablet_v2` | Tip, motion, pressure, tilt, distance, rotation, slider, wheel, buttons, eraser, and the app's own cursor. |
| Apps that know neither | The first finger and the tip are the left mouse button, the pen's buttons the right one. |
| While locked | Only the lock screen gets input. What was down when the lock came is cancelled, also after the unlock. |
| A dark screen | A touch counts as activity, so it can wake the screen, but no app and no lock screen gets it. |
| A palm while the pen is near | libinput drops it, if it knows the pen and the touchscreen as one device group. |

`map_to_region`, `map_from_region`, `calibration_matrix` and `events` work too, for one device, for
its type and for `*`. `tool_mode` does nothing.

Not supported: the buttons, rings and strips of drawing tablets, drag and drop between apps by
finger or pen, and touch gestures for the desktop itself. An
on-screen keyboard is a program of its own, and Poise has the protocols for one.

After a touchscreen is unplugged, apps see touch as available until the next live switch or login,
because GTK 4 can crash when it goes away.

## Panels when a screen goes away

A bar, a launcher or a notification belongs to one screen: the one that it named, or the one that
had the focus when it opened.

| What happens | In Poise |
| --- | --- |
| Its screen is unplugged, or switched off with `output <name> disable` | As sway: it is closed, with its menus, and its program is told (`closed`). The program opens a new one where it wants it. |
| `output <name> power off`, or another mode, scale, place or rotation | As sway: it stays, and gets the new size. |
| The last screen goes | As sway: closed too. |
| It opens while there is no screen | It waits for the first screen that comes. Sway closes it at once. Undocking with the lid closed leaves no screen for a moment, and a notification from that moment would be lost. |
| The screen is gone after a [live switch](LIVE_SWITCH.md) or a crash | Closed, and its program is told. |

Windows are never closed. Their workspaces go to a remaining screen, and return when the monitor is
back, on whatever port. Lock screens have a protocol of their own, and the screen stays locked.
