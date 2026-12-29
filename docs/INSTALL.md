# Install Poise

How to install Poise with Nix, try it in a window, log in to it, update it, and get back to what you
had before.

- [What you need](#what-you-need)
- [Install](#install)
- [Try it first](#try-it-first)
- [Log in](#log-in)
- [Screen sharing](#screen-sharing)
- [Update](#update)
- [Go back](#go-back)

## What you need

- Linux on x86_64 or aarch64, with [Nix](https://nixos.org) and flakes turned on.
- A graphics driver with OpenGL ES 3. [HARDWARE.md](HARDWARE.md#support) says which graphics cards
  and platforms are covered by testing.
- systemd and logind, or seatd.
- Linux 6.8 or newer, if you want the picture to stay up during a crash or a [live
  switch](LIVE_SWITCH.md). On an older kernel the apps survive too, but the screens go dark for a
  moment.

On NixOS, Poise uses the system's graphics driver. On other distributions it uses the one that Nix
provides.

## Install

There is no binary cache, so Nix builds Poise on your computer.

### NixOS

Add Poise to your system's flake and turn it on:

```nix
{
  inputs.poise.url = "github:meros/poise";

  outputs = { nixpkgs, poise, ... }: {
    nixosConfigurations.<name> = nixpkgs.lib.nixosSystem {
      modules = [
        ./configuration.nix
        poise.nixosModules.default
        { programs.poise.enable = true; }
      ];
    };
  };
}
```

Run `sudo nixos-rebuild switch --flake .` from that folder, and Poise appears as a session in the login screen.

The module also sets up screen sharing, polkit and the password check for `swaylock`, and installs a
terminal, a launcher, a screen lock and tools for screenshots, the clipboard and brightness. Its options, all
under `programs.poise`:

| Option | What it does |
| --- | --- |
| `extraPackages` | The programs that come along. Set your own list to choose others, or `[ ]` for none |
| `extraConfig` | Settings in sway's syntax for everybody [without a config of their own](SETTINGS.md#keys-without-a-config) |
| `portal.enable` | `false` leaves screen sharing, file choosers and global shortcuts to you |
| `package` | The Poise to run: by default the one that this repository builds and tests |

GNOME, Plasma, COSMIC, sway, Hyprland or niri can be installed beside Poise, and keep their own settings.

You need no login screen setup for GDM or SDDM. Whichever you use, choose Poise there once.

There is no Home Manager module, and none is needed: Poise reads the sway config that Home Manager
writes.

### Any Linux with Nix

```sh
nix profile add github:meros/poise
```

Or from a checkout:

```sh
git clone https://github.com/meros/poise && cd poise && nix profile add .
```

You then set up the [login screen](#log-in) and [screen sharing](#screen-sharing) by hand.

### Stay on one commit

There is no release yet: `github:meros/poise` follows `main`. Your `flake.lock` holds the commit that you
installed until you run `nix flake update`. To name one yourself, take a commit from
[main's history](https://github.com/meros/poise/commits/main) with a green check mark:

```nix
inputs.poise.url = "github:meros/poise/<commit>";
```

With a Nix profile, use `nix profile add github:meros/poise/<commit>`.

A commit never moves, so `nix flake update` and `nix profile upgrade` leave it alone. To move to another one:

1. Read "What you must do" in the [release notes](RELEASE_NOTES.md).
2. Write the new commit in your flake and rebuild. With a profile, run `nix profile remove poise` and
   add the new one.
3. [Switch](#update) to the new build.

### What you get

The package contains `poise`, its command line tool `poisectl`, the X11 support, and two programs
that the login session uses: `poise-session`, which the login screen starts, and `poise-host`, which
keeps your apps open while Poise is replaced. As with sway, the panel, launcher, lock screen and
terminal are up to you.

## Try it first

Neither of these touches your session:

```sh
poise --check-config         # reads your config and names what has no effect in Poise
poise --nested --exec foot   # runs Poise in a window, with any terminal you have
```

Without a config of its own, Poise reads `~/.config/sway/config`. In a window it skips that file's
`exec` lines at the start, but a reload runs `exec_always`. The compositor you are in sees keys
first, so a binding that both have may never reach the window.

## Log in

**A login screen that lists sessions** (GDM, SDDM, tuigreet with `--sessions`) shows Poise once it
finds the package's `share/wayland-sessions/poise.desktop`. The NixOS module takes care of that. On
a NixOS without a login screen, add one:

```nix
services.greetd = {
  enable = true;
  settings.default_session.command =
    "${pkgs.tuigreet}/bin/tuigreet --sessions ${config.services.displayManager.sessionData.desktops}/share/wayland-sessions";
};
```

**A login screen that runs one command** (greetd without a list) should run `poise-session`. To get
its log in the journal:

```sh
exec systemd-cat -t poise-session poise-session
```

Keep your old session in the login screen as a way back. If Poise does not come up, press
Ctrl+Alt+F2, log in on that console and see [TROUBLESHOOTING.md](TROUBLESHOOTING.md#ways-out).

At login, Poise passes its environment to the systemd user session, starts `poise-session.target`
and runs the `exec` lines of your config. With a sway config you see your own desktop. Without a
config the desktop is empty, and a note names the first keys: Super+Return for a terminal, Super+D
for a launcher and Super+Ctrl+L to lock. They start whichever program is installed.
[SETTINGS.md](SETTINGS.md#keys-without-a-config) lists the rest and shows how to turn them into a
config of your own.

Log out with the `exit` command, which is Super+Shift+E without a config.

## Screen sharing

On NixOS the module sets it up. When an app wants to share, `fuzzel` asks which screen or window to
show. To use another program, set `xdg.portal.wlr.settings.screencast.chooser_cmd` to its full path.

On other distributions, install `xdg-desktop-portal`, `xdg-desktop-portal-wlr` for the screen and
`xdg-desktop-portal-gtk` for everything else, then follow
[SCREEN_CAPTURE.md](SCREEN_CAPTURE.md#screen-sharing). Shortcuts of apps, such as push-to-talk, are in
[GLOBAL_SHORTCUTS.md](GLOBAL_SHORTCUTS.md#set-it-up).

## Update

First build the new version. On NixOS, from the folder of your system's flake:

```sh
nix flake update poise
sudo nixos-rebuild switch --flake .
```

With a Nix profile (in a checkout, `git pull` first):

```sh
nix profile upgrade poise
```

Then move the running session to it:

```sh
poise-host ctl switch
```

Your apps stay open. The command answers after about ten seconds, once the new build has proved that
it runs; if it fails, the old build comes back by itself. [LIVE_SWITCH.md](LIVE_SWITCH.md) explains
how. Logging out and in works too, and is the only way to replace `poise-host` itself.

**Have one Poise, not two.** If Poise is installed both in a Nix profile and through the NixOS
module, login starts the one that your shell finds first. That is usually the profile's, so
`nixos-rebuild` seems to change nothing. `type -a poise` lists what is there. Run
`nix profile remove poise` to keep the module's, then log in again. `poisectl report` also points
out a second Poise, or an update that waits for `ctl switch`.

## Go back

| To get | Do |
| --- | --- |
| The previous build, in this session | `poise-host ctl back` |
| The previous build, from the next login | `sudo nixos-rebuild switch --rollback`, or `nix profile rollback` |
| A login without `poise-host` | `mkdir -p ~/.config/poise && touch ~/.config/poise/no-host` |
| No Poise at all | Choose another session, then remove the module or run `nix profile remove poise` |
