# Release notes

## 0.9

The first version meant for every day, for people who like sway.

**What you get**

- **Your sway config works.** Poise reads it, answers `swaymsg`, and keeps sway's window tree.
  `poise --check-config` names every line that it does not apply.
- **New versions without logging out.** After `nix profile upgrade poise`, `poise-host ctl switch`
  starts the new build. Your apps stay open, in their places. `poise-host ctl back` returns to the
  old one. If Poise crashes, it starts again and the apps stay too.
- **A look of its own.** A coloured line shows the focus, a shadow shows what floats, and glass is
  for titles and previews. A Windows 3.1 look is there as well: `poise_look win31`.
- **An overview** of all windows with four fingers up on the touchpad, or Super+Tab. Four fingers
  sideways go to the next workspace.
- **Layout changes in one piece.** The windows change size together, and their content is never
  stretched. A slow app is waited for 50 ms at most.
- **Two more layouts:** master-stack and a scrolling strip, for one workspace at a time.
- **Snapping.** Drag a floating window to an edge or a corner for a half or a quarter of the screen.
- **Undo** for layout changes.
- **Agents.** AI agents can read the desktop, run commands and take pictures of windows, through a
  socket or an MCP server. An agent that uses a token has only the rights you give it, and can be
  made to wait for your approval: a line at the top of the screen shows what it asks, and two keys
  of your choice answer. Any program of yours that connects without a token has full control, and
  can approve too: approval guides agents, it does not stop a hostile program.
- **A lock that holds.** No window shows before you unlock, also when Poise crashes or is replaced
  while locked.

<!-- 0.9: lines from other branches. Take one in when its branch is on main or in its group, else delete it.
- feat/tiled-drag: "**Drag a tiled window with the mouse.** Hold Super and the left button, and move.
  A preview shows where it lands: beside a window, in its place, among tabs, or on an empty
  workspace, also on another screen. Escape gives it back." (Super is `floating_modifier`.)
- feat/touch-and-pen: "**Touchscreens and pens** work, with `map_to_output` as in sway. Tested with
  simulated devices only, not on real screens." Then delete "Touchscreens and pens do nothing" below.
- fix/light-dark: "**Light and dark.** `client.focused` and the others work as commands too. When your
  panel sends new colours, rings and titles fade to them. They stay over a live switch; a reload
  puts the config's own back."
- Vulkan as the default renderer
-->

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
- Snapping is on. `floating_snap off` turns it off.
- The refresh rate varies only while something fullscreen covers the screen.
  `output <name> adaptive_sync on` is as sway does it.

**What does not work yet**

- Poise has run every day on one laptop only, with Intel graphics and NixOS.
- HDR is off, and gives a black picture on that laptop's own screen.
- Touchscreens and pens do nothing.
- A test on giving back graphics memory fails now and then, and the cause is not known.
- One graphics card, and one set of settings for each kind of input device.
- The Vulkan renderer works, but it is not the default: `poise --renderer vulkan`.
- How much power Poise uses, and how it does beside other compositors, has not been measured on a
  real screen.

More in [HARDWARE.md](HARDWARE.md) and [SWAY_PARITY.md](SWAY_PARITY.md).

**To start,** see [INSTALL.md](INSTALL.md). A session that runs a Poise from before `poise-host`
needs one log-out; after that, no update does.
