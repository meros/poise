# Install Poise

How to install Poise with Nix, try it in a window, log in to it, update it, and get back to what you
had before.

- [What you need](#what-you-need)
- [Install](#install)
- [Check that it works](#check-that-it-works)
- [Your own config](#your-own-config)
- [Update](#update)
- [Go back or remove it](#go-back-or-remove-it)
- [Without NixOS](#without-nixos)

## What you need

- Linux on x86_64 or aarch64, with [Nix](https://nixos.org) and flakes turned on.
- A graphics driver with OpenGL ES 3. [HARDWARE.md](HARDWARE.md#support) says which graphics cards
  and platforms are covered by testing.
- systemd and logind, or seatd.
- Linux 6.8 or newer, if you want the picture to stay up during a crash or a [live
  switch](LIVE_SWITCH.md). On an older kernel the apps survive too, but the screens go dark for a
  moment.

Nix compiles Poise on your computer, as there is no binary cache. That takes about ten minutes on four
fast processor cores. An installed Poise takes 1.3 GB with everything it needs, most of it Mesa, which you
may have already. The compiler comes on top while it builds.

## Install

This is for NixOS. For another Linux with Nix, see [without NixOS](#without-nixos).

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

Poise is built with the nixpkgs that it is tested with. To build it with yours, so that both share their
libraries, add `inputs.poise.inputs.nixpkgs.follows = "nixpkgs";`. A test does that with NixOS 26.11 every
week. `overlays.default` adds the same as `pkgs.poise`, built with your packages and your other overlays.

GNOME, Plasma, COSMIC, sway, Hyprland or niri can be installed beside Poise, and keep their own settings.

You need no login screen setup for GDM or SDDM. Whichever you use, choose Poise there once.

There is no Home Manager module, and none is needed: Poise reads the sway config that Home Manager
writes.

### What you get

The package contains `poise`, its command line tool `poisectl`, the X11 support, and two programs
that the login session uses: `poise-session`, which the login screen starts, and `poise-host`, which
keeps your apps open while Poise is replaced. As with sway, the panel, launcher, lock screen and
terminal are up to you.

## Check that it works

### Try it in a window

Neither of these touches your session:

```sh
poise --check-config         # reads your config and names what has no effect in Poise
poise --nested --exec foot   # runs Poise in a window, with any terminal you have
```

Without a config of its own, Poise reads `~/.config/sway/config`. In a window it skips that file's
`exec` lines at the start, but a reload runs `exec_always`. The compositor you are in sees keys
first, so a binding that both have may never reach the window.

### Log in

**A login screen that lists sessions** (GDM, SDDM, tuigreet with `--sessions`) shows Poise once it
finds the package's `share/wayland-sessions/poise.desktop`. The NixOS module takes care of that, and you
choose Poise there once. On a NixOS without a login screen, add one:

```nix
services.greetd = {
  enable = true;
  settings.default_session.command =
    "${pkgs.tuigreet}/bin/tuigreet --sessions ${config.services.displayManager.sessionData.desktops}/share/wayland-sessions";
};
```

**No login screen at all:** log in on a text console and run `poise-session`.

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

### Screen sharing

On NixOS the module sets it up. When an app wants to share, `fuzzel` asks which screen or window to
show. To use another program, set `xdg.portal.wlr.settings.screencast.chooser_cmd` to its full path.

[SCREEN_CAPTURE.md](SCREEN_CAPTURE.md) has the details, and [GLOBAL_SHORTCUTS.md](GLOBAL_SHORTCUTS.md)
says how an app gets keys, such as push-to-talk.

## Your own config

Poise reads the sway config that you have, `~/.config/sway/config`, also when Home Manager writes it. That
is why there is no Home Manager module. For a config that sway does not see, use `~/.config/poise/config`:

```sh
mkdir -p ~/.config/poise
poise --default-config > ~/.config/poise/config     # the keys of a Poise without a config, as a start
```

Then change it, and press Super+Shift+C to load it. [SETTINGS.md](SETTINGS.md) says what there is.

**Password dialogs:** an app that needs an administrator's password asks through a polkit agent. A desktop such
as GNOME has one, and Poise leaves it to you, as sway does. Without one, no dialog shows. Install an agent, such
as `lxqt-policykit`, and start it with an `exec` line.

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

## Go back or remove it

| To get | Do |
| --- | --- |
| The previous build, in this session | `poise-host ctl back` |
| The previous build, from the next login | `sudo nixos-rebuild switch --rollback`, or `nix profile rollback` |
| A login without `poise-host` | `mkdir -p ~/.config/poise && touch ~/.config/poise/no-host` |
| No Poise at all | Choose another session, then remove the module or run `nix profile remove poise` |

## Without NixOS

On another Linux, Nix installs the programs. The login screen, the portals and the check of your password
stay your distribution's. These steps are tested on Ubuntu 24.04 with GDM. Other distributions are
unverified, and so is NVIDIA's own driver, because Poise then draws with the Mesa that Nix brings.

Install Poise, and try it [in a window](#try-it-in-a-window):

```sh
nix profile add github:meros/poise
```

To log in to it, get these programs from your distribution. The names are Ubuntu's:

<!-- dev/test-other-distribution.sh runs the commands between these two marks. -->

```sh
sudo apt install foot fuzzel swaylock grim slurp wl-clipboard brightnessctl \
  xdg-desktop-portal xdg-desktop-portal-wlr xdg-desktop-portal-gtk
```

A lock screen from Nix cannot check your password there, so take the distribution's.

Your login does not look into the Nix profile. Link what it needs from there; the links follow each upgrade:

```sh
from=~/.nix-profile/share
mkdir -p ~/.config/systemd/user ~/.config/xdg-desktop-portal \
  ~/.local/share/dbus-1/services
ln -sf $from/systemd/user/poise-session.target ~/.config/systemd/user/
ln -sf $from/xdg-desktop-portal/poise-portals.conf ~/.config/xdg-desktop-portal/
ln -sf $from/dbus-1/services/org.freedesktop.impl.portal.desktop.poise.service \
  ~/.local/share/dbus-1/services/
systemctl --user daemon-reload
```

Two files go outside your home folder, because nothing looks for them inside it:
`/usr/share/wayland-sessions/poise.desktop` for the login screen, and
`/usr/share/xdg-desktop-portal/portals/poise.portal` for global shortcuts:

```sh
sed "s|^Exec=.*|Exec=$HOME/.nix-profile/bin/poise-session|; /^TryExec=/d" \
  ~/.nix-profile/share/wayland-sessions/poise.desktop \
  | sudo tee /usr/share/wayland-sessions/poise.desktop
sudo cp -L ~/.nix-profile/share/xdg-desktop-portal/portals/poise.portal \
  /usr/share/xdg-desktop-portal/portals/
```

<!-- The second mark. -->

Log out, choose Poise in the login screen, and log in. `poise.desktop` names your own Nix profile, so other users
of the computer cannot start Poise with it.

To update, run `nix profile upgrade poise` and then `poise-host ctl switch`. To remove all of it:

```sh
sudo rm /usr/share/wayland-sessions/poise.desktop /usr/share/xdg-desktop-portal/portals/poise.portal
rm ~/.config/systemd/user/poise-session.target ~/.config/xdg-desktop-portal/poise-portals.conf \
  ~/.local/share/dbus-1/services/org.freedesktop.impl.portal.desktop.poise.service
nix profile remove poise
```
