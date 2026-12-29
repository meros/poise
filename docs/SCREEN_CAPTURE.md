# Screenshots and screen sharing

Screenshot tools, recorders and screen sharing made for sway work in Poise without changes. This
page shows how to take a screenshot, set up sharing on a system without the NixOS module, and which
protocols Poise offers.

## Screenshots

```sh
grim ~/shot.png                       # the whole desktop
grim -g "$(slurp)" ~/region.png       # a part of it
grim -c ~/with-cursor.png             # with the pointer
```

A picture taken while the session is locked is black: neither the desktop nor the lock screen can be
captured. To keep single windows out of shares and screenshots, see
[PRIVATE_WINDOWS.md](PRIVATE_WINDOWS.md).

## Screen sharing

Browsers, Teams, Meet and OBS share through PipeWire and the desktop portal. On NixOS, Poise's
module [sets this up](INSTALL.md#screen-sharing). On another Linux with Nix, the first two steps are
among [those for a login](INSTALL.md#without-nixos). Elsewhere:

1. **Install** PipeWire, `xdg-desktop-portal`, `xdg-desktop-portal-wlr` and
   `xdg-desktop-portal-gtk`.

2. **Choose the portals.** Poise's `poise-portals.conf` sends screenshots and screen sharing to
   `wlr` and most other requests to `gtk`. The Nix package has it in `share/xdg-desktop-portal`. If
   your portal does not find it there, copy it from a checkout:

   ```sh
   install -Dm644 dist/poise-portals.conf ~/.config/xdg-desktop-portal/poise-portals.conf
   ```

   On a NixOS without Poise's module, with `poise` as the package:

   ```nix
   xdg.portal = {
     enable = true;
     extraPortals = [ pkgs.xdg-desktop-portal-wlr pkgs.xdg-desktop-portal-gtk ];
     configPackages = [ poise ];
   };
   ```

3. **Choose how to pick a screen.** With more than one screen, the portal needs a program that asks
   which to share. In `~/.config/xdg-desktop-portal-wlr/config`:

   ```ini
   [screencast]
   chooser_type = simple
   chooser_cmd = slurp -f %o -or
   ```

4. **Restart the portals** after the first login to Poise, if they already ran for another session:

   ```sh
   systemctl --user restart xdg-desktop-portal xdg-desktop-portal-wlr
   ```

To check the result, open <https://mozilla.github.io/webrtc-landing/gum_test.html> and choose
"Screen": it should offer your Poise screen. `busctl --user tree org.freedesktop.portal.Desktop`
should list `/org/freedesktop/portal/desktop`.

### How the portal finds Poise

Poise sets `XDG_CURRENT_DESKTOP=poise:sway:wlroots` for everything it starts. In a login session it
also exports `WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_TYPE`, `SWAYSOCK` and `I3SOCK`,
and `DISPLAY` and `XDG_SESSION_ID` when they are set, to D-Bus and systemd, then starts
`poise-session.target`. `POISE_SYSTEMD_SESSION=0` turns that off. Poise in a window exports nothing,
so it does not take over the portals of the session around it.

## Protocols

| Protocol | Used by |
| --- | --- |
| `zwlr_screencopy_manager_v1`, version 3, with shared memory and DMA-BUF, damage, pointer and regions | `grim`, `wf-recorder`, `xdg-desktop-portal-wlr` |
| `ext-image-copy-capture-v1`, with shared memory and DMA-BUF, damage and pointer | `grim`, OBS `wlrobs`, `xdg-desktop-portal-wlr` 0.8 and later |
| `ext-image-capture-source-v1`, for screens and for windows from `ext-foreign-toplevel-list` | The same |

With DMA-BUF, Poise draws straight into the program's buffer, so sharing needs no extra copy.

A picture of a window holds that window alone, on a transparent background, also when it is covered
or on a hidden workspace. Its popups and the pointer are not in it. The separate stream for the
pointer, `create_pointer_cursor_session`, is not supported and stops at once.

Programs in a sandbox, such as Flatpak apps, do not see these protocols. They capture through the
portal.
