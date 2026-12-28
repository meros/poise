# Sway tree commands in Poise

What Poise does with each i3/sway command that looks at or changes the container tree. The reference
is sway 1.12: `sway(5)` and its source. Every command works from key bindings, from `SWAYSOCK` and
through `poisectl`, on windows and on whole containers, and on what is focused or what `[criteria]`
select.

A command that cannot be carried out gives `success: false` with a reason and changes nothing.

## Two rules

1. **What sway has a name for means what it means in sway.** This goes for commands and for IPC
   messages. What only Poise has gets a name of its own that starts with `poise_`. The list of
   [deliberate differences](#deliberate-differences) stays short.
2. **What Poise cannot do gets an error, never a false success.**

The rest does not belong in sway's protocol. Changing the version goes through `poise-host`'s own
socket ([LIVE_SWITCH.md](LIVE_SWITCH.md)). Looking inside Poise (`poisectl debug dump`) is an IPC
message of Poise's own, 0x1000, and no command. Agents have theirs, `POISE_AI_SOCK`
([AI_NATIVE_GUIDE.md](AI_NATIVE_GUIDE.md)).

A command that does only a part of what sway's does succeeds with a `warning` in its reply, beside
`success`. [SETTINGS.md](SETTINGS.md#read-but-without-effect) lists what fails and what warns. Not
everything follows the first rule yet: a few of Poise's own names lack the prefix: `floating_snap`, `settle_hold_ms`,
`lock_fade`, short forms such as `overview`, and two additions under `output`:
`adaptive_sync fullscreen` and `sdr_brightness`.

## Commands

| Command | State in Poise |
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
| `move workspace [to] output <name\|direction\|current>` | As sway. |
| `workspace <name> output <name \| "make model serial">...` | As sway. A workspace remembers the outputs it was on, best first, and returns to the best one that is connected. Unlike sway, equal monitors without a serial are told apart by their ports. |
| `split h\|v\|t\|n` and the long forms, `splith`, `splitv`, `splitt` | As sway; `split none` removes the split around an only child. |
| `layout default\|splith\|splitv\|tabbed\|stacking` | As sway; `default` returns to the last split layout. |
| `layout toggle [split\|all]`, `layout toggle <list>` | As sway. |
| Title bars of `tabbed` and `stacking` containers | As sway, also on floating and fullscreen containers: a click focuses what had focus last in that tab, the wheel goes through the tabs (round at the ends), and a middle click closes a window. `deco_rect` has their place. |
| `floating_modifier` and the left button on a tile | To a side of a tile, in its place, or among tabs, as sway, with a preview of where it lands ([TILED_DRAG.md](TILED_DRAG.md)). A tab, and the title bar of a tile in the look `retro`, need no modifier, as with sway's `tiling_drag`, which itself is not read. |
| `swap container with id\|con_id\|mark <arg>` | As sway: place, size, floating and fullscreen state change hands; focus stays on the same container. |
| `resize grow\|shrink <edge or axis> [<n> [px\|ppt] [or <n> ppt]]` | As sway: changes the nearest container that has a neighbour on that side. |
| `resize set [width] <n> [px\|ppt] [[height] <n> [px\|ppt]]` | As sway. |
| `floating`, `sticky`, `fullscreen [enable\|disable\|toggle] [global]` | As sway, also for containers with children, and for whole workspaces (see below). |
| `mark [--add\|--replace] [--toggle] <m>`, `unmark [<m>]` | As sway. |
| `border none\|normal [<n>]\|pixel [<n>]\|toggle` | As sway, `0` to `20`: `normal` has a title bar and `pixel` none. In the look `edge` a tile has none either way. An app that wants its own title bar keeps it and gets none from Poise; `csd` is read as `normal`. |
| `gaps <kind> all\|current set\|plus\|minus\|toggle <n>`, `workspace <name> gaps <kind> <n>` | As sway, with `inner`, `outer`, `horizontal`, `vertical`, `top`, `right`, `bottom` and `left`. `workspace <name> gaps` works at once too; in sway only for a workspace that is made later. More than `500` is refused. |
| `opacity [set\|plus\|minus] <n>` | As sway, with window, border and shadow together. A result below `0` or above `1` is refused. |
| `kill` | As sway: asks every window of the container to close. |
| `workspace_layout`, `focus_wrapping` (config) | As sway. |
| Lists with `;` and `,` | `;` ends the scope of criteria, `,` keeps the same matches. An invalid command ends the list, one that fails does not. |

Criteria: `con_id`, `con_mark`, `app_id`, `class`, `instance`, `title`, `shell`, `workspace`, `pid`,
`id`, `floating`, `tiling`, `all`, with regular expressions and `__focused__`. X11 ids are not known
to Poise (xwayland-satellite is an ordinary Wayland client), so `id` and `swap container with id`
match nothing.

`get_tree` has sway's shape, with the focus order of every container, `floating`,
`scratchpad_state`, the hidden `__i3` output for the scratchpad, and `representation`. Changes are
announced as `window` events (`move`, `floating`, `fullscreen_mode`, `mark`). `border` is `normal` for a
window with a title bar of Poise, whose `deco_rect` is above its `rect`; `csd` for a floating one
whose app asked to draw its own; and else `pixel` or `none`.

### Poise's own events

Only a program that subscribes to them by name gets them. What else Poise has for a bar or a
launcher, and how to ask for it, is in [PANELS.md](PANELS.md).

- `poise_overview`, with `change` `open` or `close`.
- `poise_config`, when the config was read: `change` is `loaded` or `failed`. `errors` and `warnings`
  are lists of `file`, `line`, `directive` and `message`; `line` is 0 when it is about the whole
  file. `in_force` says which settings count now: `all` of the file's, the `rest` of it (at the start,
  without the lines with an error), those from `before` a reload that failed, or the `defaults`. The
  first one comes right after subscribing, with `first` `true`, so a panel that starts later than
  Poise knows it too.
- `poise_pins`, when a [pin](PINS.md) comes, goes or changes. The fields are in
  [PANELS.md](PANELS.md#pins). The first one comes right after subscribing, too.


`window` and `workspace` events always carry the full node. `close` and `empty` have it as it was
before it went away. As in sway, there is no `window` event when nothing gets the focus.

Windows that ask for fullscreen themselves (a video in a browser, F11, games, also through X11) get
it as in sway: on their own workspace, or on the visible workspace of the output that they name. One
that has the focus takes it along; one that opens fullscreen on another output does not take it
there. The client is told its state whatever changed it (a key, IPC, undo, another window). Requests to
maximise are answered and change nothing, but for a floating window on a
[floating desktop](LAYOUTS.md#floating-desktop). There is no minimise, and `wm_capabilities` says so.

## Touchscreens and pens

As sway, unless it says otherwise. Not tried on real devices yet: the tests use simulated ones
(`crates/poise-harness/tests/touch_and_pen.rs`).

| What | State in Poise |
| --- | --- |
| `input <device> map_to_output <name \| "make model serial" \| *>` | Works for touchscreens and pens, also with `type:touch`, `type:tablet_tool` and `*`. It is looked up at every event, so a replugged screen needs nothing. While the screen is missing or disabled the device does nothing, and the log says once what it looked for and which screens there are. |
| A built-in device without that setting | Belongs to the built-in panel. |
| Apps with `wl_touch` | Several fingers, each with the surface it went down on until it comes up. A touch focuses the window, closes menus outside it and hides the mouse pointer until the mouse moves. |
| Apps with `zwp_tablet_v2` | Tip, motion, pressure, tilt, distance, rotation, slider, wheel, buttons, eraser, and the app's own cursor. |
| Apps that know neither | The first finger and the tip are the left mouse button, the pen's buttons the right one. |
| Lock | Only the lock's surfaces get input. What was down when the lock came is cancelled, also after the unlock. |
| A dark screen | A touch counts as activity, so it can wake the screen, but no app and no lock gets it. |
| A palm while the pen is near | libinput drops it, when it knows the pen and the touchscreen as one device group. Poise and sway do nothing themselves. |

`map_to_region`, `map_from_region`, `calibration_matrix` and `events` work too, for one device by its
identifier, for its type and for `*`. `tool_mode` does nothing, and `--check-config` says so. Also missing: the buttons, rings and strips of drawing tablets
(pads), drag and drop between apps by finger or pen, touch gestures for the desktop itself, and an
on-screen keyboard.

After a touchscreen is unplugged, apps see touch as available until the next switch or login: GTK 4
can crash when it goes away.

## Panels when a screen goes away

A bar, a launcher or a notification (a layer surface) belongs to one screen: the one that it named,
or the one that had the focus when it opened.

| What happens | State in Poise |
| --- | --- |
| Its screen is unplugged, or switched off with `output <name> disable` | As sway: it is closed, with its menus, and its program is told (`closed`). Nothing of it moves to another screen. The program opens a new one where it wants it. |
| `output <name> power off`, or another mode, scale, place or rotation | As sway: it stays, and gets the new size. |
| The last screen goes | As sway: closed too. |
| It opens while there is no screen | It waits for the first screen that comes, and belongs to that one. Sway closes it at once. Undocking with the lid closed leaves no screen for a moment, and a notification from that moment would be lost. |
| The screen is gone after a [live switch](LIVE_SWITCH.md) or a crash | Closed: `poise-host` tells the program. |

Windows are different: they are never closed. Their workspaces go to a remaining screen, and return
when the monitor is back, on whatever port. Lock surfaces have a protocol of their own, and the
screen stays locked.

## Deliberate differences

Sway does something that looks like a mistake:

- After a move, sway removes a redundant pair of nested splits and puts their children back in
  reverse order. Poise keeps the order, as i3 does.
- `resize` in a direction that an outer split handles works in sway but reports "Cannot resize any
  further". Poise reports success.
- `move container to mark` with a wrong mark, and other failing moves of a whole workspace, leave a
  new split behind in sway. In Poise a failed command changes nothing.
- With a whole workspace focused, sway measures `move container to output <direction>` from the top left
  corner of all outputs, because the split it just made has no place yet. So it can pick another output,
  or find none and fail. Poise goes by the output that the workspace is on. The same happens to a
  fullscreen window whose workspace has just moved to another output.
- When the focused container leaves or closes, sway can leave the focus on the whole workspace or on a
  split, so what is typed goes nowhere. In Poise the last window that stays gets it, also when the focus
  comes back later by `focus output`. So does a window that is moved to an empty workspace with the focus.
  A workspace that got the focus by `focus parent` keeps it in both.
- When the last window leaves a container that is fullscreen on all outputs, the focus can go along with
  it in sway. In Poise it stays, as always.
- `scratchpad show` for a window that was the last one on a hidden workspace of another output makes that
  output show the empty workspace in sway. In Poise the output stays as it is.
- `move workspace to output <direction>` past the last output goes on from the other end in sway, so
  with two outputs the same move again brings the workspace back. A key that is held a little long does
  that. Poise stops at the last output and says that there is none in that direction.
- Commands that cannot do anything (`resize set` at the limit, for example) sometimes report success
  in sway. Poise reports why not.
- A container that goes to another output by itself does not count as a workspace switch in sway, so
  `workspace back_and_forth` can stay where it is. Poise goes back to where the container came from.
- While something is fullscreen on all outputs, `focus output` and sometimes `workspace next` move the
  focus to a workspace that cannot be seen in sway. In Poise the focus stays.
- A window that opens inside a fullscreen container, where it can be seen, gets the focus, as in i3.
  In sway nothing that opens on a workspace with something fullscreen does.
- A new split around existing containers takes over their place in the focus order. In sway it comes
  last until it is focused.

Because Poise is different:

- Commands work at every level of the tree. On a workspace (`focus parent` up to the top),
  `fullscreen`, `sticky`, `mark`, `swap` and `move left|right|up|down` act on everything tiled there
  as one container; sway ignores or refuses them. `layout` on a floating split changes that split.
  Border, title, blur and shadow settings go to every window of a container.
- `bottom` and `top` layer surfaces (bars) are hidden on an output that something fullscreen covers,
  so they do not show through gaps or translucent windows. A `top` surface with exclusive keyboard
  focus (a launcher) stays above. `overlay` surfaces always show.
- A tiled window that starts to float keeps its place and shrinks a little. Sway uses the size that
  the client first asked for.
- Moving an unfocused window to the scratchpad leaves the focus where it is.
- Focus inside a container that moves to another workspace stays on the workspace it left.
- When a sticky container is split or flattened, the new outer container is sticky.
- A hidden scratchpad container cannot be made fullscreen.
- At most one container on a workspace is fullscreen, also when one deep inside a container arrives with
  it: what arrives stays fullscreen and what was there is not any more. Sway checks only the container
  itself, and then has two.
- Dialogs of any window in a fullscreen container show above it, not only those of a fullscreen
  window (`popup_during_fullscreen smart` is the only mode).
- A floating window dragged over an output where another window is fullscreen shows above it, and
  only passing over changes nothing. Dropped there, or moved there by `move position`, it ends that
  fullscreen, so it is in sight with the focus; in sway it has the focus behind the fullscreen
  window. Escape during a drag of a floating window gives it back the place and size it had.
- The pointer crosses from screen to screen only where they touch, and slides along every other edge.
  In sway a fast flick over an edge can land on a screen that does not touch there. A screen with a
  gap around it is still reached, from the nearest place. When a screen moves or changes scale, the
  pointer stays at its place on it.
- `hide_cursor when-typing` leaves the pointer alone while an app has locked or confined it. In sway
  the app loses it, which disturbs games. An unknown word after `when-typing` is an error; sway reads
  it as `disable`.
- An app that asks to draw its own title bar may do so everywhere. In sway only a floating one may, so
  its size changes when it starts to float.
- A floating window can be maximised (`poise_maximize`), and a workspace can open its windows floating
  (`poise_engine floating`).
- A floating window dragged to a screen edge snaps to half, a quarter or all of the screen
  (`floating_snap off` turns it off). Sway leaves it where it is let go.
- The other layouts (`poise_engine`) have an order of their own, so `split` and `layout` change only the
  tree below them. `focus` and `move` go by where the windows are, and `focus next|prev` through the
  order. In master-stack `resize width` moves the edge between the columns, and `resize height` gives an
  error.
- On and off words are `enable`, `on`, `yes`, `true`, `1`, `active`, their opposites, and `toggle`.
  Anything else is an error; sway reads unknown words as `disable`.

Not there yet: the criteria `urgent`, `window_role`, `window_type`, `tag` and those for sandboxes
give an error. What Poise reads of sway's settings, and what it skips, is in
[SETTINGS.md](SETTINGS.md#sways-settings).

## Who comes forward, and where apps open

An app can ask that its window come forward (`xdg-activation`). As in sway,
`focus_on_window_activation` says what that does: `smart` gives it the focus on a workspace that
shows and marks it urgent elsewhere, `focus` goes to it, `urgent` marks it, `none` does nothing. The
app must show that you stand behind the request. Without that it is marked urgent (with `none`,
nothing).

You stand behind it when one of these made the token that the app shows:

- an app in which you pressed a key or a button, or put down a finger or the pen, at most 10 seconds
  before. Sway asks for the keyboard focus instead;
- Poise, for what a binding or `swaymsg exec` starts. The app finds the token in
  `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`. `exec --no-startup-id` sets both too; sway leaves
  out the second.

A token is good for one window, once, and for 10 seconds. `swaymsg '[...] focus'` and taskbars do
not ask: they give the focus at once. A new window on the workspace in front of you still gets the
focus, as in sway.

**A terminal that sends no token** makes the browser ask by itself, so a clicked link only marks it
urgent. Alacritty is one (0.17), foot is not. Let the terminal open links with a script that takes a
token from `swaymsg exec` first. Never put the link itself in the `exec` command: a shell reads that.

An app opens on the workspace where you started it, also when it is slow and you have gone on, and
it does not take you there. It has 60 seconds (sway: 30). Poise knows it by its token, or as a
child of the process it started; an X11 app only by its token. This is for the first window. An
`assign` rule comes first.

## Windows that nobody sees

Sway tells an app nothing about this. Poise does, with the `suspended` state of xdg-shell 6, after 3
seconds out of sight (as Mutter), so that apps can stop working for nobody. It takes it back before
the frame that shows the window.

| Told | Not told |
| --- | --- |
| On a workspace that is not shown, or scrolled out of a strip | Seen in the overview, in a peek, or on its way in or out |
| Behind another tab or in a stack | Its picture is taken: shared, or live in a panel such as Super+Tab or a pin |
| In the scratchpad | Only covered by other windows |
| Under something fullscreen | It has not drawn anything yet |
| The screen is off, or locked (also when its picture is taken) | |

- **Covered windows** are left out on purpose. A drag, or a window that turns see-through, would
  uncover them with an old picture, and what covers a window exactly changes at every step of a drag.
- **A change of its size** wakes a window for 3 seconds, so that it has drawn at the new size when you
  see it. So does the input of an agent.
- **A live switch** keeps the state.
- There is no setting for it.

**A screen that is off** lets no app draw, as in sway: its windows and panels get no frame callbacks,
and one at once when it is on again. The lock still gets one a second, so that it can always finish.
So does a window whose picture is taken.

What apps do with it is up to them, and **Chrome 159 does nothing yet**: its pages still count as
visible. Newer Chromium source has a switch for it. Measured on 26 December 2026, one run each on a
busy laptop, with three Chrome windows on a hidden workspace (an animation with a timer, music, a
video call to itself): 38 % of one core without the state, 37 % with it, so no difference. Hidden
windows got no frame callbacks before either, so the animation stood still in both. The music and the
call went on at full rate in both.

**The rest of xdg-shell 6** was checked for the same promise: tiled edges, `wm_capabilities`
(fullscreen only), moving a popup and `suspended` work, and `configure_bounds` says "unknown", which
the protocol allows. This was read in the code, not tried with every app. One thing is missing: a popup with `set_reactive` (version 3) does not find a
new place when its window moves.

## Programs for sway

Checked on 24 December 2026 with the programs of the flake's nixpkgs, with sway's default config and
with the owner's, and beside sway 1.12. Poise drew off screen: Vulkan on the real GPU, no real
screen, keyboard or mouse. Waybar, swayr, autotiling, swayidle and swaylock passed again on 25
December with the build of version 0.9.0.

| Program | Result | Checked, and what differs from sway |
| --- | --- | --- |
| Waybar 0.16.0 | Works | Workspaces and a click on one, window title, mode, scratchpad, tray, keyboard layout. Since `input` events came, the layout should follow a switch: that was not tried with Waybar again |
| autotiling 1.9.4 | Works | Same tree as in sway |
| swayr 0.28.2 | Works | Next window, last window, tile, shuffle, list as JSON |
| grim 1.5.0, slurp 1.5.0, grimshot 1.11 | Works | Screen, output, window, area, choice of a window, copy. While locked a picture is black; sway shows the lock |
| swayidle 1.9.1 | Works | `timeout` and `resume`. `before-sleep` and `lock` were not run |
| swaylock 1.8.6 | Works | Locks, takes keys, and the focus is back after the unlock. Unlocked with a signal, not a password |
| wl-clipboard 2.3.0 | Works | Text, primary selection, a picture, watch, clear |
| kanshi 1.9.0, wlr-randr 0.5.0 | Works | Scale, rotation, `exec`. Not with more than one screen |
| wf-recorder 0.6.0 | Works | Records the screen with x264 |
| fuzzel 1.15.0, wofi 1.5.3 | Works | Search, start a program, a menu from a pipe (fuzzel), Escape (fuzzel) |
| mako 1.11.0, swaybg 1.2.2, foot 1.28.0, wtype 0.5 | Works | Notification, background colour, windows, keys for bindings and for apps |
| i3status 2.15 | Works by itself | It is for swaybar; Waybar can show it |
| swaybar 1.12 (`bar { }` in the config) | Does not work | Poise has no `bar`: the config gives a warning, and swaybar ends with "No bar with that ID". Start a bar with `exec` |

Programs that read the socket get the same text as from sway, byte for byte in the short answers,
because some compare it: Waybar does with the answer to `subscribe`. Not as in sway yet:

- No `workspace` event `init`. The `focus` event that follows it comes.
- `get_outputs` has no `features`, `hdr`, `allow_tearing`, `max_render_time` and `scale_filter`.
  Outputs in `get_tree` have only `current_workspace` of its fields. Windows have no `idle_inhibitors`, `inhibit_idle`,
  `max_render_time`, `allow_tearing`, `tag` or `sandbox_*`.

The types of the Rust library swayipc read every answer and event (`crates/poise-ipc/tests/events.rs`).

## How it is built

`poise-wm` has the tree and no Wayland or GPU code.

- `tree_ops.rs` is the only place that changes links between containers. A few primitives (`detach`,
  `insert_child`, `add_floating`, `replace`, `wrap`, `flatten`, `squash`, ...) keep the invariants
  that `WmState::check_invariants` audits, and note which workspaces need a new layout.
- `focus.rs` has one focus order over all containers, as sway's seat. The visible tab, the focus
  order in `get_tree` and what a workspace focuses all come from it.
- `tabs.rs` has the title bars of tabbed and stacked containers, which layout, scene and IPC share.
- `exec/` has the commands. Each works on a `Target`: the focused container or workspace, or one
  that criteria selected.
- `criteria.rs` and `command.rs` parse. `WmState::run_commands` runs a line as sway does.

## Tests

- `crates/poise-wm/tests/tree_commands.rs`: every command on small trees written as text, and random
  sequences with undo and outputs that come and go.
- `crates/poise-ipc/tests/events.rs`: every IPC event decodes with the types of the swayipc crate.
- `crates/poise-harness/tests/tree_ipc.rs`: the same through a real `SWAYSOCK` with real windows.
- `crates/poise-harness/tests/layer_closed.rs`: panels, when their screen goes away.
- `crates/poise-harness/tests/sway_parity.rs`: the same sequences in a real headless sway, comparing
  `get_tree` after every step. Run it with `dev/run-sway-parity.sh [random sequences] [seed]`.
