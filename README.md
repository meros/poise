# Poise

Poise is a tiling window manager for Linux: a Wayland compositor that reads your sway config,
answers sway's IPC and keeps sway's window tree. Inside, it is an engine with a sway-compatible
desktop on top. It is written in Rust.

> **Early, and one person's project.** Poise is in daily use on one laptop with Intel graphics and
> NixOS, and has been tried on nothing else: not on AMD or NVIDIA, and not on another distribution.
> A screen on a second graphics card stays dark. The first commit is from 18 December 2026, and much
> of the code was written with AI. **No support is promised.** Keep another session to log in to, and
> read [SCOPE.md](docs/SCOPE.md) for what Poise will not do.

![Poise with a terminal, a calculator and the default look](docs/assets/edge.png)

**What it adds to sway:**

- **A new version without logging out.** `poise-host ctl switch` replaces the running Poise while
  every app stays open. A Poise that crashes starts again the same way.
- **An overview** of all workspaces, small and live, that follows four fingers on the touchpad, and
  workspaces that follow them sideways. Drag windows in it, also to another screen, and type to find
  one. A key can open it too: see [SETTINGS.md](docs/SETTINGS.md).
- **Its own look**, [Edge, lift, glass](docs/LOOK_EDGE.md): the edge shows the focus, a shadow shows
  what is loose. There is a retro look too.
- **Two more layouts** beside sway's tree: master-stack and a scrolling strip. See
  [LAYOUTS.md](docs/LAYOUTS.md).
- **Undo** for layout changes.
- **An interface for AI agents, off until you turn it on:** they can read the desktop, run commands
  and take pictures of windows. An agent that uses a token has only the rights you give it. It does
  not hold back a program that uses none: see [AI_NATIVE_GUIDE.md](docs/AI_NATIVE_GUIDE.md).

![The overview: every workspace as a small live picture, with its key and its name](docs/assets/overview.png)

## Status

Version 0.9. Poise draws with Vulkan, and with OpenGL ES where
Vulkan cannot start: see [VULKAN.md](docs/VULKAN.md). What changed is in the [release
notes](docs/RELEASE_NOTES.md).

## Install

With [Nix](https://nixos.org) and flakes, on x86_64 Linux (aarch64 is built from the same code, but
nobody has run it). There are no ready-made packages, so this builds Poise on your computer:

```sh
nix profile add github:meros/poise
```

Then choose Poise in your login screen, or try it in a window first:

```sh
poise --nested --exec alacritty
```

[INSTALL.md](docs/INSTALL.md) has the rest: the login screen, screen sharing, and how to go back.

## Settings

Poise reads `~/.config/poise/config`, and without it `~/.config/sway/config`. `poise --check-config`
tells you which lines Poise does not apply as sway does, for nearly all of them.
[SETTINGS.md](docs/SETTINGS.md) lists every setting and command with its default.

## A new version

```sh
nix profile upgrade poise && poise-host ctl switch     # the new build, with your apps open
poise-host ctl back                                    # the build before
```

A new build that crashes, hangs or does not start is replaced by the old one without help. See
[LIVE_SWITCH.md](docs/LIVE_SWITCH.md).

## What does not work

- **HDR** is off by default. On one laptop's built-in screen it gives a black picture.
- **One graphics card.** Screens on a second one stay dark.
- **Settings for one input device.** Poise has one set for all keyboards, one for mice and one for
  touchpads.
- **X11 apps** run through xwayland-satellite, which hides some X11 details from Poise.
- **Colour profiles, zoom, screen readers:** not built.
- **Touchscreens and pens** work, but are tested with simulated devices only, not on real screens.
  Poise has no on-screen keyboard and no touch gestures of its own.

What differs from sway is in [SWAY_PARITY.md](docs/SWAY_PARITY.md). If something breaks, see
[TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md): it starts with the ways out of a frozen screen.

## Documentation

| For users | |
| --- | --- |
| [INSTALL.md](docs/INSTALL.md) | Install, log in, update, go back |
| [SETTINGS.md](docs/SETTINGS.md) | Every setting, command and default key |
| [LAYOUTS.md](docs/LAYOUTS.md), [LOOK_EDGE.md](docs/LOOK_EDGE.md) | Layouts and snapping; the default look |
| [LIVE_SWITCH.md](docs/LIVE_SWITCH.md) | What survives a new version or a crash |
| [HARDWARE.md](docs/HARDWARE.md) | Refresh rate, HDR, graphics cards |
| [TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) | Ways out, logs, reports |
| [SWAY_PARITY.md](docs/SWAY_PARITY.md) | What differs from sway |
| [AI_NATIVE_GUIDE.md](docs/AI_NATIVE_GUIDE.md) | Agents: sockets, tools, rights |
| [SCREEN_CAPTURE.md](docs/SCREEN_CAPTURE.md) | Screenshots and screen sharing |
| [RELEASE_NOTES.md](docs/RELEASE_NOTES.md) | What is new |
| [SCOPE.md](docs/SCOPE.md) | What Poise says no to, and what to do with a bug |

| For developers | |
| --- | --- |
| [ARCHITECTURE.md](docs/ARCHITECTURE.md) | The crates, and how a frame is made |
| [ENGINE_AND_SHELL.md](docs/ENGINE_AND_SHELL.md) | The two contracts, and the rules every change keeps |
| [TESTING_AND_HARNESS.md](docs/TESTING_AND_HARNESS.md) | Tests, and running Poise without a screen |
| [PERFORMANCE.md](docs/PERFORMANCE.md), [COMPARE.md](docs/COMPARE.md) | Poise against its own baseline; beside other compositors |
| [VULKAN.md](docs/VULKAN.md) | The Vulkan renderer |
| [ROADMAP.md](docs/ROADMAP.md) | Now and next |

`nix develop` gives a shell with everything needed to build, and `just` lists the commands.

## Licence

[MIT](LICENSE). Where the pictures and the font come from: [SOURCES.md](docs/assets/SOURCES.md).
