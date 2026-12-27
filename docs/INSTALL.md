# Install Poise

- [What you need](#what-you-need)
- [Install](#install)
- [Stay on a release](#stay-on-a-release)
- [Try it first](#try-it-first)
- [Log in](#log-in)
- [Screen sharing](#screen-sharing)
- [Update](#update)
- [Go back](#go-back)

## What you need

- Linux on x86_64 or aarch64, with [Nix](https://nixos.org) and flakes turned on. aarch64 builds
  from the same code, but has not been tested yet.
- Linux 6.8 or newer to keep the picture still during a crash or a switch. With an older kernel the
  apps survive too, but the screens go dark for a moment.
- A graphics driver with OpenGL ES 3. Poise is tested with Intel graphics (`xe`); others have not been
  tested yet.
- systemd and logind, or seatd.

On NixOS, Poise uses the system's graphics driver. On other distributions it uses the one that Nix
brings, which has not been tested yet.

## Install

There is no binary cache: Nix builds Poise on your computer.

### NixOS

Add Poise to the flake of your system, and turn it on:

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

After `nixos-rebuild switch`, Poise is a session in the login screen. The module also sets up screen
sharing, polkit and the password check of `swaylock`. It installs a terminal, a launcher, a screen
lock and the tools for screenshots, the clipboard and brightness; to choose them yourself, set
`programs.poise.extraPackages`.

### Any Linux with Nix

```sh
nix profile add github:meros/poise
```

From a checkout it is `git clone https://github.com/meros/poise && cd poise && nix profile add .`

### Stay on a release

`github:meros/poise` is the newest `main`. A tag from the [list of
releases](https://github.com/meros/poise/releases) keeps you on that version:

```nix
inputs.poise.url = "github:meros/poise/<tag>";
```

In a Nix profile, `nix profile add github:meros/poise/<tag>`. A tag never moves, so `nix flake update`
and `nix profile upgrade` change nothing then. To update, read "What you must do" in the [release
notes](RELEASE_NOTES.md). Then write the new tag in the flake and rebuild, or `nix profile remove poise`
and add the new one, and [switch](#update). Posture has tags of its own; the notes say which two were
tested together.

### What you get

`poise`, `poisectl` (its command line tool), `poise-host` and `poise-session` (what the login screen
starts), and the X11 support. Panels, launchers, lock screens and terminals are your own choice, as
with sway. There is no Home Manager module: Poise reads the sway config that Home Manager writes.

## Try it first

Nothing here touches your session:

```sh
poise --check-config              # reads your config and says what Poise does not support
poise --nested --exec alacritty   # Poise in a window
```

Without a config of its own, Poise reads `~/.config/sway/config`. In a window it does not run that
file's `exec` lines at the start; a reload runs `exec_always`. Your running compositor takes its own
key bindings first, so a binding that both have may never reach the window.

## Log in

**A login screen that reads session files** (GDM, SDDM, tuigreet with `--sessions`) shows Poise once
it finds `share/wayland-sessions/poise.desktop` from the package. On NixOS the module does this. For
a NixOS without a login screen:

```nix
services.greetd = {
  enable = true;
  settings.default_session.command =
    "${pkgs.tuigreet}/bin/tuigreet --sessions ${config.services.displayManager.sessionData.desktops}/share/wayland-sessions";
};
```

**A login screen that starts one command** (greetd without a list) should start `poise-session`.
With a log in the journal:

```sh
exec systemd-cat -t poise-session poise-session
```

At the login Poise runs your config's `exec` lines, gives the systemd user session its environment
and starts `poise-session.target`. Log out with `exit` (Super+Shift+E without a config).

**The first screen.** With a sway config you see your own desktop. Without any config the desktop is
empty, with a note that names the keys: Super+Return for a terminal, Super+D to start a program,
Super+Ctrl+L to lock. They start what is installed. [SETTINGS.md](SETTINGS.md#keys-without-a-config)
has all of them, and how to make a config of your own.

**Take a way back with you.** Keep the old session in the login screen. If Poise does not come up,
press Ctrl+Alt+F2, log in there and see [TROUBLESHOOTING.md](TROUBLESHOOTING.md).

## Screen sharing

On NixOS the module sets it up. A share asks with `fuzzel` which screen or window to show; for another
program, set `xdg.portal.wlr.settings.screencast.chooser_cmd`, with its full path.

Elsewhere, install `xdg-desktop-portal`, `xdg-desktop-portal-wlr` for the screen and
`xdg-desktop-portal-gtk` for the rest. `share/xdg-desktop-portal/poise-portals.conf` in the package
says which of them does what.

## Update

On NixOS, `nix flake update poise` in your system's flake and then `nixos-rebuild switch`. In a Nix
profile, `nix profile upgrade poise` (in a checkout, `git pull` first). Then, in the running session:

```sh
poise-host ctl switch
```

Your apps stay open. `ctl switch` answers after about ten seconds, when the new build has shown that
it runs. If it does not, the old one comes back without help. A login works too: the next one starts
the new build. `poise-host` itself is only replaced at a login. More in
[LIVE_SWITCH.md](LIVE_SWITCH.md).

**Have one Poise, not two.** With one in a Nix profile and one from the NixOS module, a login starts
the one that your shell finds first, which is usually the profile's. Then a `nixos-rebuild` seems to
change nothing. `type -a poise` shows what there is, and `nix profile remove poise` leaves the
module's; log in again after that. `poisectl report` says it too, and also when an update still waits
for `ctl switch`.

## Go back

| To | Do |
| --- | --- |
| The build before, now | `poise-host ctl back` |
| The build before, from the next login | `nixos-rebuild switch --rollback`, or `nix profile rollback` |
| A login without `poise-host` | `touch ~/.config/poise/no-host` |
| No Poise | Choose another session, then take the module out, or `nix profile remove poise` |
