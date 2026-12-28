# Poise

Poise is a tiling Wayland compositor for Linux, written in Rust. It is for sway users who want
updates without logging out, a calm look and an overview.

[Install](#install) · [Features](#features) · [Limitations](#limitations) · [Roadmap](#roadmap) ·
[Documentation](#documentation)

![Three terminals, one group with glass tabs and a floating calculator with the focus ring](docs/assets/edge.png)

Poise reads your sway config, so you start with the keys and rules you have, and
`poise --check-config` tells you what it does not apply. It answers sway's IPC so `swaymsg` works,
and keeps sway's window tree and commands.

Poise is not a full desktop: panels, a launcher and a lock screen are other programs, and Waybar
works. [Posture](https://github.com/meros/posture) is the desktop shell made as a pair with it: bar,
launcher, control panel, notifications and lock screen; Poise draws the glass of its cards. Each
works without the other. On GitHub, [a test in Posture's
repository](https://github.com/meros/posture/blob/main/nix/pair-test.nix) installs and uses them
together in a NixOS virtual machine, covering login, launcher, lock, password dialog, screen
sharing, and log out. This is an early version (0.10): see [Limitations](#limitations).

## Features

- **Updates without logging out.** Poise runs under `poise-host`, so you can switch builds while
  apps stay open. A build that crashes, hangs or does not become ready is replaced by the old one
  by itself. After a crash, Poise starts again and apps stay open
  ([docs/LIVE_SWITCH.md](docs/LIVE_SWITCH.md)).
- **Overview.** All workspaces of a screen appear as small live pictures. Swipe three or four fingers
  up on the touchpad to open it; it follows your fingers. `poise_overview` opens it too, or
  `Super+Tab` without your own config. Drag windows between workspaces and screens, or type to find one. Four
  fingers sideways switch workspaces and follow your fingers.
- **Sway compatible.** Poise reads `~/.config/poise/config`, or `~/.config/sway/config` without
  it. `poise --check-config` names lines with a mistake and lines without effect. See
  [docs/SWAY_PARITY.md](docs/SWAY_PARITY.md) and [docs/SETTINGS.md](docs/SETTINGS.md).
- **Layouts.** Sway's manual tree is the default; dwindle (as in Hyprland), master-stack and a
  scrolling strip can be chosen per workspace ([docs/LAYOUTS.md](docs/LAYOUTS.md)). A workspace
  can also be a floating desktop, with title bars and maximise. A dragged floating window snaps to halves
  and quarters. Drag a tiled window with `floating_modifier` and
  the left button, or a tab by itself, with a preview of where it lands.
- **Pins.** Keep a workspace, or a part of a window, in sight as a small live picture
  ([docs/PINS.md](docs/PINS.md)).
- **Look.** "Edge" is the default look ([docs/LOOK_EDGE.md](docs/LOOK_EDGE.md)): a coloured ring
  shows the focus, a shadow shows what floats and tabs are drawn on glass. SwayFX settings for
  corners, blur, shadows and dimming work. A second look,
  [retro](docs/LOOK_RETRO.md), is in the style of early 1990s desktops.
- **Private windows.** A rule (`for_window [app_id="..."] poise_private on`) keeps a window out of
  screen sharing ([docs/PRIVATE_WINDOWS.md](docs/PRIVATE_WINDOWS.md)); others see a grey area. It
  helps when you forget a window on a shared screen, and it does not stop hostile programs on your
  computer.
- **AI agents.** Off by default; `poise_ai_socket on` turns it on
  ([docs/AI_NATIVE_GUIDE.md](docs/AI_NATIVE_GUIDE.md)). Through a socket or an MCP server, agents
  can read the desktop, run commands, take pictures of windows and type in them. A token gives an
  agent only the rights you give it and can make it wait for your approval. A token limits only a
  program that uses one: any program running as you can use the socket without a token, with full
  control, and can approve what waits. Tokens and approvals guide a well-behaved agent; they do
  not protect you from a hostile program.

![The Poise overview showing each workspace as a small picture with its key and name](docs/assets/overview.png)

## Limitations

- Tested in virtual machines and with Intel graphics (Lunar Lake, `xe` driver) on NixOS. AMD,
  NVIDIA and other distributions are not tested yet. `aarch64` is built from the same code and is
  not tested.
- Poise supports one graphics card; screens connected to a second one stay dark.
- HDR is off by default. It works on the built-in laptop screen it is tested on, but that screen
  has also been black with it, and the cause is not known.
- No colour profiles (ICC), zoom or screen reader support.
- Touchscreens and pens are tested with simulated devices only. No on-screen keyboard or
  touchscreen gestures.
- X11 apps run through `xwayland-satellite`, so X11 window ids do not work in rules and commands.
- `bar` blocks in a sway config do nothing. Waybar works.
- There is no binary cache, so Nix builds Poise on your computer.

## Install

Poise needs Linux on `x86_64`, Nix with flakes, an OpenGL ES 3 graphics driver, systemd and logind
(or `seatd`). Linux 6.8 or newer keeps the picture still during a switch. Rendering uses Vulkan by
default, and OpenGL ES where Vulkan cannot draw ([docs/VULKAN.md](docs/VULKAN.md)).

On NixOS, add the flake input and the module, then run `nixos-rebuild switch`, log out and choose
Poise in the login screen:

```nix
{
  inputs.poise.url = "github:meros/poise";

  # in the modules of your system:
  #   poise.nixosModules.default
  #   { programs.poise.enable = true; }
}
```

The module also sets up screen sharing, and installs a terminal, a launcher and a screen lock that
you can replace.

On another Linux with Nix:

```sh
nix profile add github:meros/poise
```

This needs a login screen entry and portals set up by hand.

Try it in a window or check your config first:

```sh
poise --nested --exec alacritty
poise --check-config
```

These follow the newest `main`. To stay on a [release](https://github.com/meros/poise/releases), put
its tag at the end: `github:meros/poise/<tag>`.

Keep another session to log in to. [docs/INSTALL.md](docs/INSTALL.md) has the full steps and the
way back.

On first login, with a sway config you see your own desktop. Without any config, Poise makes keys
for the programs that are installed, and a note on the screen names them.

## Configure and update

Update without logging out. On NixOS:

```sh
nix flake update poise
nixos-rebuild switch
```

With a Nix profile:

```sh
nix profile upgrade poise
```

Then, for both, switch to the new build or return to the build before:

```sh
poise-host ctl switch
poise-host ctl back
```

A locked screen stays locked, and a switch is refused while locked. Screen recordings and shares
stop and must be started again ([docs/LIVE_SWITCH.md](docs/LIVE_SWITCH.md)).

## Roadmap

- **Now.** Poise and Posture on other people's computers: installation, first run and
  documentation.
- **Next.** Long everyday runs with Vulkan through sleep, lock and docking; variable refresh rate
  and docks checked on real screens; the `poise_` prefix on all of Poise's own commands.
- **Later (parked, no date).** More than one graphics card, HDR on by default, colour profiles,
  zoom and screen readers, and touchscreen gestures.

Full roadmap: [docs/ROADMAP.md](docs/ROADMAP.md).

## Documentation

| Page | What it answers |
| --- | --- |
| [docs/INSTALL.md](docs/INSTALL.md) | Login screen setup, screen sharing and going back |
| [docs/SETTINGS.md](docs/SETTINGS.md) | Every setting, command and default key |
| [docs/SWAY_PARITY.md](docs/SWAY_PARITY.md) | What differs from sway |
| [docs/HARDWARE.md](docs/HARDWARE.md) | Refresh rate, HDR and graphics cards |
| [docs/DIRECT_SCANOUT.md](docs/DIRECT_SCANOUT.md) | When a fullscreen picture goes straight to the screen, and why not |
| [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) | Ways out of a frozen screen and other problems |
| [docs/RELEASE_NOTES.md](docs/RELEASE_NOTES.md) | Changes in each release |

For developers, see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). `nix develop` gives a shell with
everything to build, and `just` lists the commands. GitHub checks every pull request. For people
who write a bar, a launcher or a lock screen, [docs/PANELS.md](docs/PANELS.md) covers what Poise
has beyond sway, and how to ask for it.

## Support and licence

[docs/SCOPE.md](docs/SCOPE.md) says what Poise will not become and what to do with a bug; no
support is promised. Report security problems through "Report a vulnerability" at
[github.com/meros/poise/security](https://github.com/meros/poise/security).

Much of the code is written with AI. Poise uses the MIT licence ([LICENSE](LICENSE)). Picture and
font sources are in [docs/assets/SOURCES.md](docs/assets/SOURCES.md).
