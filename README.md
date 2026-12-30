<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/icon-dark.svg">
  <img src="dist/icons/poise.svg" alt="" width="96" height="96">
</picture>

# Poise

A tiling Wayland compositor that runs your sway config and can be updated, or crash, without closing
your apps.

![Swiping up into the overview: the workspace shrinks into a grid of all workspaces, with the video in it still playing](docs/assets/overview.webp)

Poise keeps sway's window tree, config format, commands and IPC. It is not a fork: the window manager,
the scene graph and the Vulkan renderer are its own, written in Rust on top of
[Smithay](https://github.com/Smithay/smithay). To what sway does it adds a compositor you can replace
while it runs, a live overview of all workspaces, and a choice of layout for each workspace.

[Install](#install) · [How it compares](#how-it-compares) · [Documentation](docs/README.md) ·
[Roadmap](docs/ROADMAP.md)

## Replace it while it runs

On Wayland, every app is connected to the compositor. When the compositor stops, so do they, which is
why an update usually means logging out and a crash can cost you your work.

Poise puts a small process between the two. `poise-host` holds the connections and keeps a ledger of
the objects each app has created. When Poise goes away, the host starts another one, replays the
ledger to it, and the apps carry on. In this
recording the terminal kills Poise with `kill -9`. Nothing seems to happen, and that is the point: another
Poise has taken over, and the video plays on.

![A terminal runs kill -9 on Poise. The windows stay where they are and the video goes on](docs/assets/crash.webp)

An update is the same step, done on purpose:

```sh
poise-host ctl switch     # run the build you installed
poise-host ctl back       # return to the one before
```

A new build that crashes, hangs or never draws is replaced by the old one, and a locked screen stays
locked throughout. [Live switch](docs/LIVE_SWITCH.md) explains the mechanism and what does not
survive, such as a running screen share.

The catch is `poise-host` itself. If it crashes, the session ends, and an update to it takes effect at the
next login. So it is kept small, has no drawing code and seldom changes. Keeping the picture up during a
switch needs Linux 6.8 or newer.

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
<td width="50%"><img src="docs/assets/layout-scrolling.webp" alt="Two wide columns; the left one continues past the edge of the screen"><br><b>Scrolling</b>: columns on a strip wider than the screen</td>
</tr>
</table>

A workspace can also be a [floating desktop](docs/LAYOUTS.md#floating-desktop) with title bars. In all
of them you can drag tiles, resize them with the mouse, and
[zoom a single window](docs/LAYOUTS.md#zoom-any-window) without changing its place.

## Start with your sway config

Poise reads `~/.config/sway/config` if it has no config of its own, and answers on `SWAYSOCK`, so
`swaymsg` and most scripts work unchanged.

Not every line counts. Poise ignores some settings, such as `no_focus`, and has a few
defaults of its own. `poise --check-config` names your mistakes and what has no
effect. A command that Poise cannot carry out fails and says why, and one that it carries out only in
part answers with a warning.
[Sway compatibility](docs/SWAY_PARITY.md) lists the differences.

## Use it with the shell you like

Poise is only the compositor. The bar, the launcher, the notifications and the lock screen come from
a shell, or from single programs, and those made for sway work here too.

**[Posture](https://github.com/meros/posture)** is the shell made to go with Poise. It is what you see in
most of the other pictures on this page.

[![Posture over a page, an editor and a chat: "light" is typed in the launcher, which lists the settings for it](docs/assets/posture.webp)](https://github.com/meros/posture)

### Other shells

These are projects by others. With the config in each guide, the tabs and borders of Poise take the colours,
the font and the shapes of the shell. The guides also say what does not work.

**[Noctalia](https://github.com/noctalia-dev/noctalia)** has many themes, and a new one recolours the windows
along with the bar: [Noctalia on Poise](docs/NOCTALIA.md).

![A light desktop in rose and violet hills: a book, a tab group with a painting, and the bars of the music that plays, under a bar in the same style](docs/assets/noctalia-rose-pine.webp)

**[Dux Shell](https://github.com/duxlabs-dev/dux-shell)**, formerly DankMaterialShell, takes its colours from the
wallpaper, and gives them to Poise: [Dux Shell on Poise](docs/DUX_SHELL.md).

![A light desktop in the greens of Van Gogh's Wheat Field with Cypresses: a letter and an editor, and over them the music panel of the shell](docs/assets/dux-wheat.webp)

**[Waybar](https://github.com/Alexays/Waybar)** works with the config you have, or with
[a complete theme](docs/WAYBAR.md) for it, fuzzel and mako.

![A desktop on Hokusai's Great Wave: a book in a tab group and the bars of the music float over the print, under a bar in three parts](docs/assets/waybar-kanagawa.webp)

What asks for another compositor by name does not work, such as the `hyprland` and `niri` modules of Waybar.

## More features

- **[Overview](docs/OVERVIEW.md).** Every workspace, live, in one grid. Type to find a window, or drag
  one to another workspace or screen.
- **[Pins](docs/PINS.md).** Keep a workspace, or a part of a window, in sight as a small live picture
  while you work somewhere else.
- **[Private windows](docs/PRIVATE_WINDOWS.md).** A rule keeps a window, such as a password manager,
  out of screen shares. You still see it; others see a grey area.
- **Resizing without distortion.** A window's content is never stretched to a new size. It is cut or
  cross-faded until the app has drawn, and a layout change waits up to 50 ms so that all windows move
  together.
- **[Two looks](docs/LOOK_EDGE.md).** *Edge* marks the focus with a ring and draws tabs on glass.
  [*Retro*](docs/LOOK_RETRO.md) has grey frames, square corners and no animation, like a desktop of the
  early 1990s.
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

Each part has one narrow job. The engine handles clients, input and drawing, and has no concept of a
workspace. The window manager computes rectangles and draws nothing. The look draws the rectangles and
cannot move them. That is why a second look, or another layout, needs no change to the rest.

A layout is a function from windows to places, and it is tested with randomly made desktops.
Animations are computed from time and not frame by frame, so they look the same at 60 Hz and at 240.

Protocols, KMS and input come from Smithay; the part that Poise uses is in
[`vendor/smithay`](vendor/smithay/UPSTREAM.md), so everything but released crates is in this
repository. Vulkan draws where
the graphics card supports it and OpenGL ES elsewhere, from one set of shaders. X11 apps run through
[xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite). The
[architecture page](docs/internals/ARCHITECTURE.md) is the way into the code.

## How it compares

| If you want | Look at |
| --- | --- |
| The established i3-compatible compositor, with the widest use and the fewest surprises | [sway](https://github.com/swaywm/sway) |
| Sway with blur, shadows and rounded corners, and little else changed | [SwayFX](https://github.com/WillPower3309/swayfx) |
| A compositor designed entirely around scrolling columns | [niri](https://github.com/niri-wm/niri) |
| Your own animations and effects, plugins, and a config you program | [Hyprland](https://github.com/hyprwm/Hyprland) |
| Your sway setup, with live updates, an overview and a choice of layouts | Poise |

The main technical difference is where an app's connection ends. In most compositors that is the compositor
itself, so it cannot stop without its apps. In Poise it is a separate process that knows only the
protocol, so the window manager and the renderer can be replaced or restarted behind it.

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

On another Linux with Nix, use `nix profile add github:meros/poise`. To log in to it there too, follow the
[steps for a system without NixOS](docs/INSTALL.md#without-nixos).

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
[CONTRIBUTING.md](CONTRIBUTING.md) has the rest. Report problems as
[issues](https://github.com/meros/poise/issues), and security problems [privately](SECURITY.md).
Much of the code is written with AI.

MIT licensed: see [LICENSE](LICENSE). [Sources](docs/assets/SOURCES.md) of the pictures and the font.
