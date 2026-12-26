# Screenshots and screen sharing

Poise implements the wlroots-style capture protocols, so the usual tools work unchanged:

| Protocol | Used by |
| --- | --- |
| `zwlr_screencopy_manager_v1` v3 (shm + DMA-BUF, `copy_with_damage`, `overlay_cursor`, output regions) | `grim`, `wf-recorder`, `xdg-desktop-portal-wlr` |
| `ext-image-capture-source-v1` (output and `ext-foreign-toplevel-list` window sources) | newer `grim`, OBS `wlrobs`, `xdg-desktop-portal-wlr` ≥ 0.8 |
| `ext-image-copy-capture-v1` (shm + DMA-BUF, damage, `paint_cursors`) | same |

Captures are drawn by the renderer that draws the screen, GLES or Vulkan (`crates/poise-backend/src/protocols/screencopy.rs`):
SHM buffers via an offscreen texture + readback, DMA-BUF buffers by rendering straight into the
client's buffer (zero-copy into PipeWire). While the session is locked every capture is an opaque black frame:
neither the desktop nor the lock screen leaves the compositor. Window (toplevel) captures contain only the window's
own buffer, on a transparent background; popups and subsurfaces are not included yet, and the cursor-only
`create_pointer_cursor_session` hands out a stopped session.

Private windows (`poise_private`) are covered in shares and refused alone. Who asks decides:
[PRIVATE_WINDOWS.md](../docs/PRIVATE_WINDOWS.md). `crates/poise-backend/src/privacy.rs` has the rule, and
`crates/poise-harness/tests/private_windows.rs` reads the pictures that other programs get.

Sandboxed (Flatpak, `wp_security_context_v1`) clients do not see these globals; they capture through the portal below.

## Screenshots

```sh
grim ~/shot.png                       # whole output
grim -g "$(slurp)" ~/region.png       # region
grim -c ~/with-cursor.png             # include the pointer
```

## Screen sharing (browsers, Teams, Meet, OBS)

Needs PipeWire, `xdg-desktop-portal` and `xdg-desktop-portal-wlr` running in the user session.

1. **Environment.** Poise sets `XDG_CURRENT_DESKTOP=poise:sway:wlroots` for everything it spawns, and on the DRM
   backend exports `WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE SWAYSOCK I3SOCK` (and `DISPLAY` and
   `XDG_SESSION_ID` when they are set) with
   `dbus-update-activation-environment --systemd` and starts `poise-session.target` at startup
   (`PoiseState::start_systemd_session`; `POISE_SYSTEMD_SESSION=0` opts out), so D-Bus-activated portals find the
   compositor. The nested backend does not export: it must not take over the host session's portals.
2. **Portal selection.** `dev/session/poise-portals.conf` routes `Screenshot` and `ScreenCast` to `wlr` and everything
   else to `gtk`. The Nix package installs it to `share/xdg-desktop-portal/poise-portals.conf`.
   - NixOS:
     ```nix
     xdg.portal = {
       enable = true;
       extraPortals = [ pkgs.xdg-desktop-portal-wlr pkgs.xdg-desktop-portal-gtk ];
       configPackages = [ poise ];
     };
     ```
   - Elsewhere: `install -Dm644 dev/session/poise-portals.conf ~/.config/xdg-desktop-portal/poise-portals.conf`.
3. **Output chooser.** With more than one output xdpw asks which one to share; configure a chooser in
   `~/.config/xdg-desktop-portal-wlr/config`, e.g.
   ```ini
   [screencast]
   chooser_type = simple
   chooser_cmd = slurp -f %o -or
   ```
4. **Restart the portals after logging in to Poise the first time** if they were already running from another session:
   `systemctl --user restart xdg-desktop-portal xdg-desktop-portal-wlr`.

Check: `busctl --user tree org.freedesktop.portal.Desktop` lists `/org/freedesktop/portal/desktop`, and
https://mozilla.github.io/webrtc-landing/gum_test.html → "Screen" offers the Poise output.

## Tests

`crates/poise-harness/tests/screencopy.rs` drives a real `zwlr_screencopy` / `ext-image-copy-capture` client
(`poise_harness::capture::CaptureClient`) against the headless llvmpipe compositor: pixel equality with the
compositor's own render plus a golden frame (`crates/poise-harness/tests/goldens/`), regions, `copy_with_damage`,
toplevel sources and the session-lock blackout. Regenerate goldens with
`POISE_UPDATE_GOLDENS=1 cargo nextest run -p poise-harness screencopy::`.
