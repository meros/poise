# Poise

A tiling Wayland compositor that runs your sway config and can be updated, or crash, without closing
your apps.

![Swiping up into the overview: the workspace shrinks into a grid of all workspaces, with the video in it still playing](docs/assets/overview.webp)

Poise keeps what makes sway good: the window tree, the config format, the commands and the IPC that
bars and scripts rely on. Underneath it is a different machine, written in Rust with its own window
manager, scene graph and Vulkan renderer. That makes room for things that are hard to add to sway: a
compositor you can replace while it runs, an overview that follows your fingers, and a choice of
layout for each workspace.

[Install](#install) · [How it compares](#how-it-compares) · [Documentation](docs/README.md) ·
[Roadmap](docs/ROADMAP.md)

## Replace it while it runs

On Wayland, every app is connected to the compositor. When the compositor stops, so do they, which is
why an update usually means logging out and a crash can cost you your work.

Poise puts a small process between the two. `poise-host` holds the connections and keeps a ledger of
the objects each app has created. When Poise goes away, the host starts another one, replays the
ledger to it, and the apps carry on. Here Poise is killed while a video plays:

![A terminal runs kill -9 on Poise. The windows stay where they are and the video goes on](docs/assets/crash.webp)

An update is the same step, done on purpose:

```sh
poise-host ctl switch     # run the build you installed
poise-host ctl back       # return to the one before
```

A new build that crashes, hangs or never draws is replaced by the old one, and a locked screen stays
locked throughout. [Live switch](docs/LIVE_SWITCH.md) explains the mechanism and what does not
survive, such as a running screen share.

## A layout for each workspace

Sway's manual tree is the default. Any workspace can use another layout instead, and each layout
remembers its own arrangement, so you can try one and go back to the splits you had.

<table>
<tr>
<td width="50%"><img src="docs/assets/layout-tree.webp" alt="Three columns, the last one split in two"><br><b>Manual tree</b>: you choose every split, as in sway</td>
<td width="50%"><img src="docs/assets/layout-master-stack.webp" alt="A large editor with three smaller windows stacked to its right"><br><b>Master-stack</b>: one main window, the rest beside it</td>
</tr>
<tr>
<td width="50%"><img src="docs/assets/layout-dwindle.webp" alt="An editor in the left half, a browser in the top right quarter, and two windows sharing the last quarter"><br><b>Dwindle</b>: a new window takes half of the focused one</td>
<td width="50%"><img src="docs/assets/layout-scrolling.webp" alt="Two wide columns, the left one partly off the screen"><br><b>Scrolling</b>: columns on a strip wider than the screen</td>
</tr>
</table>

A workspace can also be a [floating desktop](docs/LAYOUTS.md#floating-desktop) with title bars. In all
of them you can drag tiles, resize them with the mouse, and
[zoom a single window](docs/LAYOUTS.md#zoom-any-window) without changing its place.

## Start with your sway config

Poise reads `~/.config/sway/config` if it has no config of its own, and answers on `SWAYSOCK`, so
`swaymsg`, Waybar and most scripts work unchanged. Here it runs a plain sway config with Waybar:

![Poise with square borders, sway's tab titles and Waybar at the top](docs/assets/sway-config.webp)

Not every line counts. Poise ignores some settings, such as `mouse_warping` and bindings for mouse
buttons, and has a few defaults of its own. `poise --check-config` names your mistakes and what has no
effect. A command that Poise cannot carry out fails and says why, so a script can tell.
[Sway compatibility](docs/SWAY_PARITY.md) lists the differences.

## Also in the box

- **[Overview](docs/OVERVIEW.md).** Every workspace, live, in one grid. Type to find a window, or drag
  one to another workspace or screen.
- **[Pins](docs/PINS.md).** Keep a workspace, or a part of a window, in sight as a small live picture
  while you work somewhere else.
- **[Private windows](docs/PRIVATE_WINDOWS.md).** A rule keeps a window, such as a password manager,
  out of screen shares. You still see it; others see a grey area.
- **Motion that never stretches.** A resized window is cut or cross-faded, never scaled, and a layout
  change waits a moment for the apps so that it appears all at once.
- **[Two looks](docs/LOOK_EDGE.md).** *Edge* marks the focus with a ring and draws tabs on glass.
  [*Retro*](docs/LOOK_RETRO.md) takes you to the early 1990s.
- **[An interface for AI agents](docs/AI_AGENTS.md).** Off by default. Agents can read the desktop and
  act on it through a socket or MCP. Tokens and approvals guide a well-behaved agent; they do not
  protect you from a hostile program running as you.

## How it works

```mermaid
flowchart LR
    apps["Apps"] <-->|"Wayland, X11, sway IPC"| host["<b>poise-host</b><br/>connections, ledger,<br/>graphics card"]
    host <-->|"replaceable"| poise
    subgraph poise ["Poise"]
        direction LR
        engine["<b>Engine</b><br/>clients, input,<br/>drawing"] <--> wm["<b>Window manager</b><br/>where windows go"]
        wm --> look["<b>Look</b><br/>how they appear"]
    end
```

The parts are strict about what they know. The engine has no idea what a workspace is. The window
manager computes rectangles and draws nothing. The look draws them and cannot change where they are.
A layout is a plain function from windows to places, tested with random desktops, and every movement
is a formula of time, so it looks the same at 60 Hz and at 240.

Protocols, KMS and input come from [Smithay](https://github.com/Smithay/smithay). Vulkan draws where
the graphics card supports it and OpenGL ES elsewhere, from one set of shaders. X11 apps run through
[xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite). The
[architecture page](docs/internals/ARCHITECTURE.md) is the way into the code.

## How it compares

| If you want | Look at |
| --- | --- |
| The established i3-compatible compositor, with the widest use and the fewest surprises | [sway](https://github.com/swaywm/sway) |
| Sway with blur, shadows and rounded corners, and little else changed | [SwayFX](https://github.com/WillPower3309/swayfx) |
| Scrolling columns as the one model, thought through to the end | [niri](https://github.com/niri-wm/niri) |
| Your own animations and effects, plugins, and a config you program | [Hyprland](https://github.com/hyprwm/Hyprland) |
| Your sway setup, with live updates, an overview and a choice of layouts | Poise |

Poise is a compositor, not a desktop. You bring the bar, launcher and lock screen, and the ones you use
with sway will do. [Posture](https://github.com/meros/posture) is a shell made to go with Poise, and is
what you see in most of these pictures.

## Install

On NixOS, add the flake and its module:

```nix
{
  inputs.poise.url = "github:meros/poise";

  # in your system's modules:
  #   poise.nixosModules.default
  #   { programs.poise.enable = true; }
}
```

On another Linux with Nix, use `nix profile add github:meros/poise`; the login screen entry and the
portals are then yours to set up.

Try it in a window first. Neither command touches your session:

```sh
poise --check-config
poise --nested --exec foot      # or any terminal you have
```

[Install](docs/INSTALL.md) has the full steps, screen sharing and the way back.

## Status

Poise is young, and versions before 1.0 can change its own settings between releases. The
[release notes](docs/RELEASE_NOTES.md) always say what to do. Keep another session in your login
screen as a way back.

Know these limits before you start:

- NixOS with recent Intel graphics (the `xe` driver) is the reference platform. Older Intel graphics, AMD
  and NVIDIA are [unverified](docs/HARDWARE.md#support).
- One graphics card drives all screens.
- HDR is opt-in, and there are no colour profiles, screen magnifier or screen reader support.
- Nix compiles Poise on your computer, as there is no binary cache.

The [roadmap](docs/ROADMAP.md) covers the gaps, and what Poise will not become.

## Contributing

`nix develop` gives you everything to build and test, and `just` lists the commands.
[CONTRIBUTING.md](CONTRIBUTING.md) has the rest. Report security problems
[privately](SECURITY.md). Much of the code is written with AI.

MIT licensed: see [LICENSE](LICENSE). [Sources](docs/assets/SOURCES.md) of the pictures and the font.
