# Install Poise

- [What you need](#what-you-need)
- [Install](#install)
- [Try it first](#try-it-first)
- [Log in](#log-in)
- [Screen sharing](#screen-sharing)
- [Update](#update)
- [Go back](#go-back)

## What you need

- Linux on x86_64 or aarch64, with [Nix](https://nixos.org) and flakes turned on. aarch64 is built
  from the same code, but nobody has run it.
- Linux 6.8 or newer to keep the picture still during a crash or a switch. With an older kernel the
  apps survive too, but the screens go dark for a moment.
- A graphics driver with OpenGL ES 3. Poise is used on Intel graphics (`xe`); others have not been
  tried.
- systemd and logind, or seatd.

On NixOS, Poise uses the system's graphics driver. On other distributions it uses the one that Nix
brings, and that has not been tried.

## Install

```sh
nix profile add github:meros/poise
```

There is no binary cache: Nix builds Poise on your computer. From a checkout it is
`git clone https://github.com/meros/poise && cd poise && nix profile add .`

This gives you `poise`, `poisectl` (its command line tool), `poise-host` and `poise-session` (what
the login screen starts), and the X11 support. Panels, launchers, lock screens and terminals are
your own choice, as with sway.

There is no NixOS module for the login session, and no Home Manager module. To add the package to a
NixOS configuration, use this flake's `packages.<system>.default` or its overlay.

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

**A login screen that reads session files** (GDM, SDDM, tuigreet with `--sessions`) needs
`share/wayland-sessions/poise.desktop` from the package. On NixOS:

```nix
services.displayManager.sessionPackages = [ poise ];   # the package from this flake
```

**A login screen that starts one command** (greetd without a list) should start `poise-session`.
With a log in the journal:

```sh
exec systemd-cat -t poise-session poise-session
```

At the login Poise runs your config's `exec` lines, gives the systemd user session its environment
and starts `poise-session.target`. Log out with `exit` (Super+Shift+E without a config).

**Take a way back with you.** Keep the old session in the login screen. If Poise does not come up,
press Ctrl+Alt+F2, log in there and see [TROUBLESHOOTING.md](TROUBLESHOOTING.md).

## Screen sharing

Install `xdg-desktop-portal`, `xdg-desktop-portal-wlr` for the screen and `xdg-desktop-portal-gtk`
for the rest. The package says which portal does what, so add it too. On NixOS:

```nix
xdg.portal = {
  enable = true;
  extraPortals = [ pkgs.xdg-desktop-portal-wlr pkgs.xdg-desktop-portal-gtk ];
  configPackages = [ poise ];
};
```

## Update

```sh
nix profile upgrade poise      # in a checkout, `git pull` first
poise-host ctl switch
```

Your apps stay open. `ctl switch` answers after about ten seconds, when the new build has shown that
it runs. If it does not, the old one comes back without help. A login works too: the next one starts
the new build. `poise-host` itself is only replaced at a login. More in
[LIVE_SWITCH.md](LIVE_SWITCH.md).

## Go back

| To | Do |
| --- | --- |
| The build before, now | `poise-host ctl back` |
| The build before, from the next login | `nix profile rollback` |
| A login without `poise-host` | `touch ~/.config/poise/no-host` |
| No Poise | Choose another session, then `nix profile remove poise` |
