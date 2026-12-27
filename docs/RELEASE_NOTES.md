# Release notes

## After 0.9.0

- **The socket for AI agents is off** until the config has `poise_ai_socket on`. If your agents use
  Poise, add that line before you update. A version up to 0.9.0 only writes a line about it in the
  log.
- **An app comes forward only when you did something for it:** a clicked link, a notification, the
  launcher. An app that asks by itself is marked urgent. Links in Alacritty need a small script now:
  see [who comes forward](SWAY_PARITY.md#who-comes-forward-and-where-apps-open).
- **An app opens on the workspace where you started it,** also when it is slow and you have gone on.
- **Three fingers up open the overview too,** as four do. If another program, such as
  libinput-gestures, uses that swipe, take its line away: both would act. To keep three fingers for
  the app: `unbindgesture swipe:3:vertical`.
- **You choose what follows your fingers:** `bindgesture swipe:3:horizontal poise_follow workspace`,
  and the same for the overview and for a workspace that scrolls. A `bindgesture` line now leaves the
  other direction of the same fingers alone, and `unbindgesture` works. [How](SETTINGS.md#touchpad-gestures).
- **Private windows:** `for_window [app_id="..."] poise_private on` keeps a window out of screen
  sharing. You see it as always, and others see a grey area. [What it does and what it cannot
  do](PRIVATE_WINDOWS.md).
- **A panel can ask what Poise can do:** `poise_features` in the answer to `get_version`. [Interfaces
  for panels](PANELS.md) says what each name promises.
- A program that Poise started and that ended is gone from the process list. Before, it stayed there as
  `<defunct>` until the next switch or login.
- The look `win31` is now called `retro`. The old name still works in a config, in a command and
  over a live switch.
- **The look can be set.** Every setting of borders, corners, blur, shadows, titles and motion works
  as a command too, at once, and many also for one window: `swaymsg corner_radius 8`,
  `for_window [app_id="mpv"] opacity 0.9`. A command holds until a reload, also over a live switch.
  Nothing changes for a config without them. [SETTINGS.md](SETTINGS.md) has them all.
- **Gaps as in sway:** for each side, for one workspace, negative ones, and with `plus`, `minus` and
  `toggle`.
- **`opacity` and `border pixel <n>`** do what they say. Before, they reported success and did
  nothing.
- **Dimming:** `default_dim_inactive 0.15` darkens windows without the focus.
- **`poise_edge { ... }`** holds what only this look has: a ring for a lone window, the mark for the
  next window, thin lines, light or dark, the shape of corners, shadows under tiles, solid tabs, and
  the times of each motion.
- **A workspace that goes to another screen is one motion.** It travels whole, what it covers sinks
  back below it, and what it leaves comes up. Before, both screens changed in one frame while the
  windows were still on their way. `poise_edge { animation move off }` makes it a cut.
- **The pointer cannot leave the screens.** It slides along the edge, and crosses only where two
  screens touch. When its screen is unplugged it goes to the nearest one.
- **The pointer can hide while you type:** `seat * hide_cursor when-typing enable`, as in sway, and
  `seat * hide_cursor 3000` after three seconds without use. Both are off by default.
- **A pinned window plays at full speed.** A video on a hidden workspace that a panel shows live had 20 to
  30 pictures a second; now it has as many as the panel asks for, up to the rate of the screen.
- **Windows that nobody sees are told so** after three seconds: on a hidden workspace, behind a tab,
  in the scratchpad, with the screen off or locked. Apps that listen can stop working for nobody;
  Chrome 159 does not listen yet. Shared windows, and those in the overview, are not told. [How](SWAY_PARITY.md#windows-that-nobody-sees).
- **A panel is told when its screen goes away,** and closes with it, as in sway. Before, the bar of an
  unplugged screen moved to another one and took room there.
  [How](SWAY_PARITY.md#panels-when-a-screen-goes-away).
- **A screen that is off costs less:** apps on it no longer draw at all. Before, each one that kept
  drawing did so once a second, all night.
- **Panels can show live windows for almost nothing.** With `poise_window_view_v1` a panel says which
  window goes where, and Poise draws it there: sharp when small, at full speed, and without a copy.
  [How it works](ENGINE_AND_SHELL.md#windows-in-a-panel).
- **A live switch works while the screen is locked,** from another computer for example. The screen
  stays locked, and the lock screen stays open. It counts from the first login after the update:
  the `poise-host` that runs now still refuses.
- `poise-host ctl` and `poisectl` end quietly when the program that reads their output ends first.
- Apps no longer lose touch for a moment when Poise crashes right after a touchscreen was added.
- **mpv starts on a screen at scale 1.** Poise told it that its window was on the screen before
  the window was there, and mpv then asked for a size of 0x0 and was disconnected.
- **`ffplay` opens its window on every scaled screen.** On some, such as 1280 pixels wide at scale
  1.5, Poise told the hidden window its scale too early, and it was never shown.
- **A mistake in the config shows on the screen,** with the file, the line and what is wrong. A
  reload with a mistake in the file changes nothing, as in sway, and a config that cannot be read at
  all no longer keeps Poise from starting. Lines of sway's that have no effect here stay in the log
  and in `poise --check-config`. A panel can show the errors instead: see
  [When a line is wrong](SETTINGS.md#when-a-line-is-wrong).
- **`input` works for one device,** by its identifier, by `type:` or by `*`, with sway's order, at
  start, at a reload, when a device is plugged in, and as a command. Nearly all of sway's settings are
  there now. Two keyboards can have different layouts, `xkb_switch_layout` switches them, and
  `get_inputs` and the new `input` event tell what is in force. Two things differ from before: `*`
  reaches touchpads too, and a setting for one device no longer reaches the others of its kind.
  Tested with simulated devices only. See [Input](SETTINGS.md#input-output-and-seat).
- Programs that use the Rust library swayipc can read the version of Poise. `get_workspaces` has all
  that sway sends, and a workspace or screen has the same id there as in `get_tree`.
- **No command says "done" for nothing.** `inhibit_idle`, a `mode` that does not exist
  and others like them now fail and say why, and `border toggle` really toggles. Scripts that check
  the answer may see a failure where there was a false success.
- `poise --check-config` ends with status 1 when a line has a mistake, and `poise-host ctl switch`
  then refuses. In a TOML file, a key that no setting has is a mistake too.
- **A value out of range says so,** with the file, the line and what fits, and the old value stays.
  Before, some were bent to the nearest one or dropped without a word.

## 0.9

The first version meant for every day, for people who like sway.

**What you get**

- **Your sway config works.** Poise reads it, answers `swaymsg`, and keeps sway's window tree.
  `poise --check-config` names the lines that it does not apply.
- **New versions without logging out.** After `nix profile upgrade poise`, `poise-host ctl switch`
  starts the new build. Your apps stay open, in their places. `poise-host ctl back` returns to the
  old one. If Poise crashes, it starts again and the apps stay too.
- **A look of its own.** A coloured line shows the focus, a shadow shows what floats, and glass is
  for titles and previews. A look in the style of early 1990s desktops is there as well:
  `poise_look retro`.
- **An overview** of all windows with four fingers up on the touchpad, or Super+Tab. Four fingers
  sideways go to the next workspace.
- **Layout changes in one piece.** The windows change size together, and their content is never
  stretched. A slow app is waited for 50 ms at most.
- **Two more layouts:** master-stack and a scrolling strip, for one workspace at a time.
- **Snapping.** Drag a floating window to an edge or a corner for a half or a quarter of the screen.
- **Light and dark.** `client.focused` and the others work as commands too. When your panel sends
  new colours, rings and titles fade to them. They stay over a live switch; a reload puts the
  config's own back.
- **Undo** for layout changes.
- **Agents.** AI agents can read the desktop, run commands and take pictures of windows, through a
  socket or an MCP server. An agent that uses a token has only the rights you give it, and can be
  made to wait for your approval: a line at the top of the screen shows what it asks, and two keys
  of your choice answer. Any program of yours that connects without a token has full control, and
  can approve too: approval guides agents, it does not stop a hostile program.
- **A lock that holds.** No window shows before you unlock, also when Poise crashes or is replaced
  while locked.
- **Drag a tiled window with the mouse.** Hold Super (`floating_modifier`) and the left button, and
  move. A preview shows where it lands: beside a window, in its place, among tabs, or on an empty
  workspace, also on another screen. Escape gives it back.
- **Touchscreens and pens** work, with `map_to_output` as in sway. Tested with simulated devices
  only, not on real screens.

**What changed, if you ran Poise before**

- The look `fx` is gone. A config that names it, or `swayfx`, gets the look `edge` and a line in the
  log. The glow, the pill and the short pulse on an agent's window went with it: a tag and a steady
  ring show its state.
- `tab_bar_height` and `unfocused_border` are gone from the TOML file.
- Much around AI agents is gone: the command palette and `poisectl ai do`, the agent overlay, older
  layouts, layout profiles and recipes, workflows, AI rules (use `for_window`), agents' own hidden
  workspaces, handoffs between agents, callouts, spotlight and guided tours. The MCP server has 24
  tools instead of 62. An old name answers that it was removed in Poise 0.9. A hidden workspace of
  an agent becomes an ordinary one at the switch, so no window is lost.
- Vulkan draws, and OpenGL ES where no graphics card can do it. The file `~/.config/poise/no-vulkan`
  brings OpenGL ES back: see [VULKAN.md](VULKAN.md#choose-gles).
- Snapping is on. `floating_snap off` turns it off.
- After an unlock the keyboard is back in the window that had it, also when the pointer is over
  another one.
- Apps hear their new size and scale before the next frame is drawn, also while they are hidden.
- Many things take less work than in version 0.8, but not all. In the benchmark an app's frame takes
  8 to 39 % fewer instructions, and a resize with 40 windows 55 % fewer. A workspace switch takes
  2.6 times more with 10 or 40 windows, because it is animated now.
- The wallpaper is scaled 5 to 10 times faster. The first picture after a switch waits for it.
- `poise-host ctl switch` reads the new Poise into memory before it stops the old one, so that a
  busy disk does not make the pause long.
- A graphics card that is unplugged is closed at once, not first at log-out.
- GTK 4 programs, bars and lock screens too, crashed at a live switch when a pen device was present,
  and when a touchscreen went away with a finger on them. Both are faults in GTK 4; Poise now works
  around them. One limit stays: [going back to an older build](LIVE_SWITCH.md#what-survives).
- Apps keep touch also when Poise ends twice in quick succession, before the touchscreen is back.
  Losing it could crash GTK 4 programs.
- Poise no longer crashes at the very end of shutting down. It was seen with software drawing, and
  nothing was lost.
- Waybar and swayr work: Poise answers in the same words as sway. Which programs were tried is in
  [SWAY_PARITY.md](SWAY_PARITY.md#programs-for-sway).
- `output <name> transform 90` and `270` turn the screen the same way as in sway. Before, they
  turned it the other way, so change your config if you had turned the angle round.
- A login on a computer without 3D graphics, such as a virtual machine, no longer stays black.
- Services that an earlier login left behind are stopped before Poise starts. A password prompt
  (polkit agent) could stop working because of them.
- The refresh rate varies only while something fullscreen covers the screen.
  `output <name> adaptive_sync on` is as sway does it.

**What does not work yet**

- Poise has run every day on one laptop only, with Intel graphics and NixOS.
- HDR is off, and gives a black picture on that laptop's own screen.
- One graphics card. The settings for one input device have not been tried on many real devices.
- Vulkan as the default is new. It has run on one kind of Intel graphics only, never on AMD or
  NVIDIA. A login on a real screen has worked once. It has not been through several normal days, or
  a real sleep and wake: see [VULKAN.md](VULKAN.md#why-vulkan-is-the-default).
- Three things cost more, by the benchmark. The causes are known, and the fixes come in the next
  version: see [PERFORMANCE.md](PERFORMANCE.md#where-09-costs-more).
  - Moving a 1000 Hz mouse while something fades, with 10 to 40 windows: 5 to 7 times more
    instructions for each event than in 0.8.
  - The focus ring starts to change one frame later: 17 ms in the benchmark, instead of 0.5 to 1 ms.
  - Holding a resize key with 40 windows: 16 to 18 % more CPU time with Vulkan than with OpenGL ES.
- How much power Poise uses, and how it does beside other compositors, has not been measured on a
  real screen.

More in [HARDWARE.md](HARDWARE.md) and [SWAY_PARITY.md](SWAY_PARITY.md).

**To start,** see [INSTALL.md](INSTALL.md). A session that runs a Poise from before `poise-host`
needs one log-out; after that, no update does.
