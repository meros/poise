# Dogfooding Poise on real hardware

How to run Poise as a real session on the laptop (see [HARDWARE.md](HARDWARE.md)) without
risking a black-screen lockup, and how to get logs back out when something breaks.

## Safety nets

| What | How |
|---|---|
| **Emergency exit** | **Ctrl+Alt+Shift+Escape**, hard-wired in the DRM backend before the keymap, so it works with any config, client grab or wedged WM state. It is ignored while the session is locked, because it would bypass the lock. |
| **Black screen with HDR** | `hdr on` leaves this laptop's panel black ([HARDWARE.md](HARDWARE.md#hdr-on-the-built-in-panel)). From another screen: `poisectl output eDP-1 hdr off`. Otherwise Ctrl+Alt+F3, which turns HDR off before the console shows. |
| VT switch | Ctrl+Alt+F1..F12, even while locked. From another VT: `pkill -TERM poise` (a clean shutdown). |
| Signals | `SIGTERM`/`SIGINT`/`SIGHUP` shut down cleanly: KMS surfaces are dropped, then the libseat session. `SIGSEGV`/`SIGBUS`/`SIGILL`/`SIGFPE`/`SIGABRT` put the VT back in text mode with a working keyboard (`KD_TEXT`, `K_UNICODE`, `VT_AUTO`) before the default action. |
| Panics | The hook logs the panic with a backtrace, writes `$XDG_STATE_HOME/poise/crash-<unix-ts>.log`, restores the VT, then unwinds (DRM devices and the session drop normally). Exit code 101. |
| VT switch / session pause | On pause: input suspended, DRM master dropped, the emergency-chord state reset. On resume: DRM master regained, surfaces reset (full re-modeset), connectors rescanned, libinput re-armed, full redraw. Logged with the pause duration. |
| Suspend/resume | logind pauses and resumes the session's devices around sleep, which takes the same path as a VT switch. A flip lost across resume is caught by the flip watchdog. |
| Lost page flips | A page flip with no VBlank after 500 ms is reset and logged (`page flip never completed`). `DrmEvent::Error` is logged as an error with a running count. A GPU reset that loses the GL context is not recovered, and setting a mode blocks the main loop. |
| `dev/run-tty.sh` watchdog | Pings Poise over IPC every 5 s. After 3 failed pings it records a stack (`eu-stack`, if installed), sends `SIGTERM`, then `SIGKILL`, and puts the console back. |

## Logs

- **Journal:** `journalctl -t poise -b`, or follow live with `journalctl -t poise -f`.
- **Rotating file:** `$XDG_STATE_HOME/poise/poise.<date>.log` (default `~/.local/state/poise/`), daily, keeps 7.
- **run-tty runs:** `~/.local/state/poise/run-tty-latest.log` (stderr plus watchdog notes).
- **Crash reports:** `~/.local/state/poise/crash-*.log`.
- **Levels:** set `POISE_LOG` (tracing env-filter syntax; falls back to `RUST_LOG`). Example:
  `POISE_LOG=debug,smithay=info,poise_backend::drm=trace`.
  `POISE_LOG_FILE=0` and `POISE_LOG_JOURNAL=0` turn those sinks off.
- **Live state:** `poisectl debug dump` (with `SWAYSOCK` set, or `-s <socket>`) prints the tree,
  outputs and workspaces, plus for each GPU: its outputs (mode, CRTC, primary and cursor plane,
  swapchain format and modifiers, `vblank_pending`), every KMS plane with its bound CRTC and FB,
  and per-output frame stats (`frames_presented`, `direct_scanout_frames`, `vblanks`,
  `missed_vblanks`, `flip_timeouts`, `present_errors`, `avg/max/last_frame_ms`,
  `last_flip_latency_ms`).
- **Bundle everything:** `dev/collect-logs.sh` writes `~/.local/state/poise/poise-logs-<stamp>.tar.gz`.

## Library environment of launched apps

The Nix wrapper and the `nix develop` shell give Poise its own Mesa through `LD_LIBRARY_PATH` (the shell also sets `__EGL_VENDOR_LIBRARY_FILENAMES`). `dev/run-tty.sh` sets both to the system drivers, along with `GBM_BACKENDS_PATH` and `LIBGL_DRIVERS_PATH`. Poise does not pass these on: all three record the earlier value in `POISE_ORIG_<VAR>`, and Poise restores or removes the variable for every app it launches. Two limits:

- The dev shell cannot see what you had set before entering it, so there the variables are removed, not restored.
- A shell entered before this change has no markers. Leave and re-enter `nix develop` (or `direnv reload`) before `dev/run-tty.sh`. Check from a terminal inside Poise with `env | grep LD_LIBRARY_PATH`.

## Recipe: run on a spare TTY

1. Keep the normal session (sway on VT1) running as the fallback.
2. Press Ctrl+Alt+F3 and log in on the text console.
3. Run `~/git/personal/poise/dev/run-tty.sh`. It builds a release binary, runs `poise --check-config`,
   then starts `poise --drm` with the watchdog. Pass extra args through, e.g. `dev/run-tty.sh --exec foot`.
   Set `POISE_BIN=/path/to/poise` to skip the build.
4. To get out: Ctrl+Alt+Shift+Escape, the `exit` binding (Super+Shift+E by default), or Ctrl+Alt+F1
   back to sway. Poise keeps running on VT3, paused.
5. When Poise exits, the script resets the console and prints the exit status, the last log lines
   and any new crash report.

### With swaypplet, beside sway: `dev/poise-try`

`poise-try` is the recipe above with the owner's sway config and desktop in it: bar, launcher,
notifications, OSD and a terminal come up by themselves, and the keybindings reach them.
`~/.local/bin/poise-try` is a link to `dev/poise-try`. `POISE_TRY_PANEL=0 poise-try` leaves
swaypplet out.

Sway and Poise share one user, so one session bus and one runtime directory, and a second swaypplet
there would clash with the first. Two scripts keep them apart:

- `dev/isolated-session.sh <command>` runs a command with a private session bus and a private
  `XDG_RUNTIME_DIR` (`/run/user/<uid>/poise-session.*`, removed on exit). PipeWire, PulseAudio, the
  systemd user manager and the SSH agent are linked in; the bus, compositor sockets, the keyring and
  swaypplet's files are not.
- `dev/trial-desktop.sh` runs inside Poise and starts elephant and swaypplet.

What differs from a real login:

- No idle manager or polkit agent: those act on the whole login, which is sway's.
- The lock key, the lid and swaypplet's Lock button run `loginctl lock-session`, which only the idle
  manager answers. The trial has its own `loginctl` (`dev/trial-bin/`) that starts `swaypplet lock`
  on Poise instead. Sway's session is not locked by it, so lock that too before walking away.
- swaypplet's **Log out** (`swaymsg exit`) exits Poise cleanly. Its own `PATH` puts
  `dev/trial-panel-bin/` first (`systemctl` read-only, `systemd-run` no-op), so Suspend, Restart,
  Shut down and the tiles that control user services (No Sleep, video wallpaper, updates) still do
  nothing.
- Clipboard history is missing from the launcher.
- An app that keeps one instance per profile, such as Chrome, opens its window in sway when it
  already runs there.
- `poisectl` and `swaymsg` from sway need the socket path:
  `poisectl -s /run/user/1000/poise-session.*/poise-tty.*.sock ping`.

To test swaypplet without a screen, use `dev/isolated-session.sh poise --offscreen --ipc-socket
<path> --config <config without exec lines> --exec "dev/trial-desktop.sh alacritty"`. Never pass the
sway config with its `exec` lines: they point the real session's services at the test.

### With swaypplet, as the only session

Nothing extra starts it: the login session in "Adding Poise to the greeter" runs the sway config's
startup lines, which start swaypplet, the idle manager, the lock screen and the polkit agent as
systemd user services.

Check a config without starting anything: `poise --check-config [--config <path>]` (exit 0 = OK).
It prints a warning, with file and line, for every setting Poise ignores or applies differently;
warnings do not change the exit code. The same warnings go to the log at start and on reload.

## Recipe: apps survive a Poise restart (`poise-host`, nested)

Live switch phase 1 ([LIVE_SWITCH.md](LIVE_SWITCH.md)): Poise runs nested in sway under
`poise-host`, which keeps the apps open when Poise is killed or replaced. Build into the checkout only while `poise-try` is not running:

```sh
cargo build --release -p poise-compositor -p poise-host
dev/run-hosted.sh --exec alacritty
```

In the Alacritty in the nested window (`poise-host` is on its `PATH`; `H=poise-host` below):

1. Start apps: `gnome-calculator &`, `google-chrome-stable --ozone-platform=wayland &`, an X11 app
   (`google-chrome-stable --ozone-platform=x11 --user-data-dir=/tmp/x11 &`), `swaypplet &`; copy
   some text; open a few workspaces and a floating window.
2. `$H ctl status` shows Poise's pid and the apps. `kill -9 <poise_pid>`: the window freezes for a
   moment (`last_freeze_ms` in `ctl status`), then every app is back in its place; paste still works;
   swaypplet's bar and workspaces still update; typing works.
3. `$H ctl switch` (the same build again) and `$H ctl back` behave the same.
4. Lock with swaypplet, then `kill -9` Poise: the screen stays locked and shows no window; unlocking
   works; `$H ctl switch` is refused while locked.
5. Report anything that closed, flickered, lost its place or got stuck keys. The host logs to the
   terminal it was started from; Poise logs as usual (`journalctl -t poise`).

## Recipe: the first live switch in the login session

The login session runs under `poise-host` ([LIVE_SWITCH.md](LIVE_SWITCH.md#phase-4-the-login-session)).
A session that was started by an older package has no host, so the first time takes a log-out:

1. `nix profile upgrade poise`, log out, log in. Way back if the login misbehaves:
   `touch ~/.config/poise/no-host` on tty2 and log in again.
2. `poise-host ctl status` in a terminal: `given` is `~/.nix-profile/bin/poise` in full, `seat.active` is
   true.
3. Open what you work with: Chrome, a terminal, an X11 app. Note
   `systemctl --user status sway-session.target`.
4. `poise-host ctl switch`. Every screen keeps its picture for a moment, then everything is where it
   was; it prints `freeze_ms` after 10 s of the new build running. No black screen, no resync.
5. The bar still follows workspaces, the lock key locks and unlocks, a password prompt (`pkexec true`)
   shows, and `sway-session.target` is active since the login, not since the switch.
6. `poise-host ctl back` does the same. From then on `nix profile upgrade poise && poise-host ctl
   switch` is the whole upgrade.
7. Log out, and log in to sway or Poise once: the greeter comes back and nothing is left behind.

If something is wrong: `journalctl -t poise-session -t poise -b`, `poise-host ctl status`, and the time.

## Recipe: apps survive a Poise crash on the real screens (`POISE_HOST=1 poise-try`)

Live switch phase 2 ([LIVE_SWITCH.md](LIVE_SWITCH.md#phase-2-the-host-owns-the-seat-built-checked-on-vkms)):
`poise-host` owns the seat and the screens, and Poise gets the devices from it. A killed or replaced
Poise leaves its last frame on the screens, and every app stays open. Plain `poise-try` runs without
the host.

**Before you start**
- Sway stays on VT1 as the way back.
- Which build runs: with `poise-host` in the profile (`nix profile add ~/git/personal/poise` once,
  `nix profile upgrade poise` for later builds; the package holds `poise-host` next to `poise`),
  `POISE_HOST=1 poise-try` runs the installed `poise-host` and `poise`. Without it, the checkout's
  `target/release`; build that while `poise-try` is not running:
  `cargo build --release --bin poise --bin poisectl --bin poise-host`. `POISE_BIN=<path>` picks the
  Poise either way.
- Linux 6.8 or newer (`uname -r`): older kernels lose the frozen frame at a kill (Poise logs
  `the kernel has no CLOSEFB`). Apps still survive.
- Ctrl+Alt+F3, log in, then: `POISE_HOST=1 poise-try`. The host's control socket is
  `$XDG_RUNTIME_DIR/wayland-poise-host.host` inside the trial's runtime directory; in the trial's
  Alacritty: `H="poise-host --admin-socket $XDG_RUNTIME_DIR/wayland-poise-host.host"` (with the
  checkout's build: `$HOME/git/personal/poise/target/release/poise-host` instead of `poise-host`),
  then `$H ctl status` shows `seat.active: true`, Poise's pid and the apps. `command` is the
  store path of the Poise that runs, `given` the profile path it was started by.

**Apps to open first:** Alacritty (already there), a GTK4 app (`gnome-calculator &`), Chrome
(`google-chrome-stable --ozone-platform=wayland --user-data-dir=/tmp/poise-try-chrome &`: its own
profile, or it opens in sway), an X11 app (`google-chrome-stable --ozone-platform=x11
--user-data-dir=/tmp/poise-try-x11 &`), swaypplet (already there). Copy some text in Chrome; put
a window on a second workspace and one floating.

| Step | Command (in the trial's Alacritty) | What you should see |
|---|---|---|
| Crash | `pkill -9 -x poise` (only the trial runs a process named `poise`) | Every screen keeps its last picture; the cursor stays where it was and does not move. On vkms the new Poise's first frame came 150 to 350 ms later (up to 2 s on a loaded machine); on the laptop it may differ, note it. Then every window is back in place, typing works, paste gives the copied text, swaypplet's bar still shows the workspaces. No black screen, no mode change (no flicker or monitor resync). |
| Deliberate switch | `$H ctl switch`, then `$H ctl back` | The same, with a freeze of a few tens of ms; `ctl switch` answers with `freeze_ms`. |
| Upgrade without a logout | `nix profile upgrade poise` (here or in sway), then `$H ctl switch` | The new build takes over like a switch: `$H ctl status` shows the new store path in `command` and the old one in `previous`. `$H ctl back` returns to the old build. A switch looks up the profile path again; a crash restarts the build that ran. `poise-host` itself stays the one the trial started until the next trial. |
| Locked | Lock with swaypplet (or the lock key) and wait for the lock screen. Ctrl+Alt+F1, in sway `pkill -9 -x poise`, then Ctrl+Alt+F3 | The lock screen stays; no window shows at any moment; unlocking works afterwards. `$H ctl switch` is refused while locked. |
| VT away and back | Ctrl+Alt+F1 (sway), then Ctrl+Alt+F3 | Sway shows normally; back on VT3 Poise draws again and every app is there. A Poise killed while you are away (`pkill -9 -x poise` in sway) comes back when you return. |
| Screen off | `swaymsg output <name> power off` in the trial (its `SWAYSOCK` is Poise's), then `pkill -9 -x poise` | That screen stays off after the crash; `power on` brings it back. |

**If it goes wrong**
- Frozen: the host restarts a Poise that does not answer for 20 s. After 4 Poises in a row that
  die within 10 s it gives up, and the trial ends on the text console. Ctrl+Alt+Shift+Escape quits
  Poise and, with it, the trial.
- Keyboard dead: Ctrl+Alt+F1 still works (the kernel does it); from sway,
  `pkill -TERM poise-host` ends the trial cleanly.
- Black screens that stay: Ctrl+Alt+F1, then back; if they are still black, `pkill -TERM poise-host`.

**Logs to keep** (`dev/collect-logs.sh` bundles the Poise ones):
- `~/.local/state/poise/run-tty-latest.log`: the host's lines (`poise-host: ...`) and every
  Poise's, in order. The interesting ones: `took the last Poise's framebuffers off the shared file`,
  `apps moved to the new Poise, N ms after the old one ended`, `lock pending at the end of Poise`.
- `~/.local/state/poise/crash-*.log`, and `$H ctl status` right after a step that went wrong.
- For a flicker or a dark moment: what you saw, on which screen, and the time.

## Recipe: test the DRM backend on virtual KMS (agents, no screen)

`dev/run-vkms.sh` runs the real `poise --drm` path (udev, libseat, DRM/KMS atomic commits, GBM,
EGL/GLES, page flips, vblank) against the kernel's virtual KMS driver. It needs no VT, no screen,
no root, and never touches the real GPU or the running sway session. Run it before handing a
bare-metal change to the owner.

One-time setup (root), either:

- persistent: import the flake's NixOS module and rebuild:
  ```nix
  imports = [ poise.nixosModules.vkms ];
  services.poise-vkms = { enable = true; owner = "meros"; };
  ```
- until reboot: `sudo dev/vkms-setup.sh` (`--teardown` removes it).

Both create one vkms card (`/dev/dri/cardN`, 2 connected virtual connectors, 2 CRTCs that both
encoders can drive, cursor planes, a writeback connector on CRTC 0). A udev rule written *before*
the card exists puts it on its own udev seat (`ID_SEAT=seat-vkms`, no `seat`/`master-of-seat`
tags), so logind makes no seat of it and sway (seat0) ignores the hotplug; access is by group
`video`, mode 0660. The setup tears the card down again if it ever lands on seat0.

Run:

```sh
dev/run-vkms.sh              # build (debug), start, check, screenshot, stop; exit 0 = pass
dev/run-vkms.sh --keep       # keep it running; prints WAYLAND_DISPLAY / SWAYSOCK for clients
dev/run-vkms.sh -- --exec alacritty
```

What keeps it away from the owner's session: only the card on `seat-vkms` is passed, as
`--seat seat-vkms --drm-device /dev/dri/cardN` (Poise opens no other DRM node);
`LIBSEAT_BACKEND=noop` (no logind session, no VT, no DRM master taken from anyone); `--no-libinput`
(the owner is in group `input`; libinput on seat0 would read the real keyboard); `--no-startup`,
`POISE_SYSTEMD_SESSION=0`, a private `XDG_RUNTIME_DIR`, an empty config and `setsid` (no
controlling terminal, so no VT handling).

Checks (from `poisectl debug dump`), artifacts (log, dumps, PNGs) in the printed directory:

- the only GPU is the vkms card;
- one output per connected connector, each on its own CRTC (shakedown bug: two connectors in one
  scan took the same CRTC, the second replaced the first and an output went missing);
- every output presented a frame and its primary plane scans out a framebuffer;
- on an idle desktop, pointer motion alone presents new frames (shakedown bug: motion marked the
  output dirty but nothing rendered an idle output). Motion comes from the Sway command
  `seat - cursor move <dx> <dy>` (also `cursor set <x> <y>`), which on `--drm` takes the same
  path as libinput motion;
- no flip timeouts, present errors or DRM errors; no panic in the log;
- a screenshot of each output through screencopy (`grim -o <output>`).

Not covered by vkms: real hardware quirks (Intel Xe modifiers and CCS, eDP panel timing, the
actual GPU driver), VT switching, suspend, libinput devices. Rendering is llvmpipe (Mesa
`kms_swrast`, vkms has no render node). Those stay in the owner's shakedown below.

## Adding Poise to the greeter (this host)

This host logs in through **greetd + `swaypplet greet`** (`/etc/nixos/modules/nixos/desktop/wayland.nix`),
not a display manager that reads `wayland-sessions/*.desktop`. greetd runs a single
`SWAYPPLET_GREET_CMD`, the `session-dispatch` script, which picks the desktop per user. Poise is
opt-in there by flag file, so sway stays the default:

```sh
if [ "$(id -un)" = meros ] \
  && [ -e "$HOME/.config/poise/use-poise-session" ] \
  && command -v poise-session >/dev/null; then
  exec systemd-cat -t poise-session poise-session
fi
```

The package holds everything the session needs: `poise`, `poisectl`, `poise-session`,
`poise-host` (which the session runs Poise under),
`poise-session.target`, the portal preferences, and xwayland-satellite + Xwayland on Poise's PATH.
This repo has no remote, so it is installed in the user profile instead of as a NixOS flake input:

```sh
nix profile add ~/git/personal/poise      # first time
nix profile upgrade poise                 # later builds ...
poise-host ctl switch                     # ... now, with every app open; or from the next login
poise-host ctl back                       # the build before
mkdir -p ~/.config/poise && touch ~/.config/poise/use-poise-session   # next login is Poise
rm ~/.config/poise/use-poise-session                                  # next login is sway
touch ~/.config/poise/no-host             # next login is Poise without poise-host (no live switch)
```

- **After changing the dispatcher:** reboot. NixOS does not restart greetd on a switch, so until then
  the greeter keeps the old dispatcher and ignores the flag file.
- **Log in:** the sway config's startup lines run. The Home Manager line imports the environment
  into systemd and starts `sway-session.target`, so swaypplet, the idle manager and the other user
  units start as under sway. Poise starts `poise-session.target` next to it.
- **Log out:** `swaymsg exit`, which is what swaypplet's log-out button runs. Both targets stop, the
  session variables leave the systemd user manager, and greetd shows the greeter. Poise also stops
  `graphical-session.target` by name: xdg-desktop-portal's `Requisite=` on it keeps it running
  after both targets stop. Every service that is PartOf it would then keep the old login's
  `XDG_SESSION_ID`, and a polkit agent with a stale id can't register, which breaks pkexec. `poise-session`
  also stops a `graphical-session.target` left over from an earlier login before it starts Poise,
  which covers a sway log-out (Home Manager's line stops only `sway-session.target`). For sway
  to Poise and sway to sway, end `wayland.windowManager.sway.systemd.extraCommands` with
  `systemctl --user stop sway-session.target graphical-session.target`.
- **Config that does not parse:** Poise logs why and starts with the built-in defaults.
- **Poise crashes:** `poise-host` starts it again and the apps stay. After four crashes in a row the
  session ends at the greeter, and `poise-session` stops the session units. When it is the host
  that does not work, the login goes on without it (`journalctl -t poise-session` says
  `starting Poise without it`).
- **Poise does not work:** log in on tty2 (Ctrl+Alt+F2), remove the flag file, and log in again.
- **Logs:** `journalctl -t poise` and `journalctl -t poise-session`.

On NixOS the packaged binary uses the system Mesa under `/run/opengl-driver` (`nix/system-gl.sh`),
the same as `dev/run-tty.sh`. The flow above is tested in a VM by the `login-session` flake check
(`nix/login-session-test.nix`). Switch over only after the TTY shakedown below passes.

`share/wayland-sessions/poise.desktop` in the package is for a display manager that does read
session files (GDM, SDDM, tuigreet `--sessions`).

## What is confirmed on the laptop

From the owner's login sessions on the real screens, 2026-12-21 to 23 (the last one with build
`d1176ce`): their answers, the logs and `poisectl debug dump`. "Log" alone means that nobody was
asked how it looked.

| What | Result | Proof |
|---|---|---|
| Login, screens lit, swaypplet, X11 apps | Works | Log: 8 logins, every connected screen lit (the external one was not connected at the first), xwayland-satellite started in each |
| Lock and unlock | Works | Log: every lock was confirmed and unlocked, once right after a VT switch |
| Screens off after the idle lock | Works | The owner; log: both off for 51 min on 2026-12-23, 4 frames counted in that time, both lit again before the unlock |
| Fullscreen video covers the bar and comes back | Works | The owner |
| Blur, shadows and glass as in sway | Works | The owner |
| VT switch away and back | Works after 1.5 s away | The owner; log: back in 1.6 s, no GPU memory had been evicted |
| Direct scanout | Used | `direct_scanout_frames` 359 on DP-3 |
| Pings to apps | No false alarm | 626 sent, 626 answered |
| Unplug and replug the external screen | Works since 23 December | swaypplet #110: when its display profile is cancelled, it sends it again (19 ms later in the replug at 13:50; the owner saw the right place and scale). The screen kept its connector name that time; a replug that comes back under another name (DP-3 as DP-4, as seen before the fix) is not tried again yet |
| Refresh rate in `get_outputs` | **Wrong** | It said 120 Hz while the kernel and the debug dump said 60 Hz, after a mode change at runtime |

Not confirmed yet: a return after a long absence (the freeze of 2026-12-20 needed GPU memory in
swap), suspend (the owner saw no trouble, but the kernel logged no suspend that day), the drag icon,
the keyboard lights by eye, Chrome's menus, text sharpness on both screens, pasting a screenshot,
links that open in Chrome, idle inhibitors of hidden windows, kanshi and gammastep, HDR, VRR, and a
live switch on the real screens.

## Shakedown checklist

Run it from `dev/run-tty.sh` on VT3. Note the time and what you did whenever something goes wrong.

1. **Boot:** `dev/run-tty.sh --exec alacritty` (foot is not installed on this host). Expect both eDP-1 and DP-3 lit, a cursor, and a terminal.
2. **Input:** type in the terminal; move the pointer across both outputs; scroll on the touchpad;
   tap to click.
3. **Apps:** open a browser (`firefox` or `chromium --ozone-platform=wayland`) and play a video.
   Check `poisectl debug dump` to see whether `direct_scanout_frames` grows when it is fullscreen.
4. **Tiling:** open 3 or more windows; split horizontally and vertically; change focus and move
   windows with the keyboard; switch workspaces; go fullscreen and back.
5. **Multi-monitor:** move a window to DP-3 and back. Unplug the dock or monitor and plug it in
   again. Windows should survive and the outputs should come back.
6. **VT switch:** Ctrl+Alt+F1 (sway), wait 10 s, then Ctrl+Alt+F3. Poise should redraw, and input
   should still work. Do it 3 times.
7. **Suspend/resume:** `systemctl suspend` from a Poise terminal (or close the lid), then wake.
   Both outputs should be back and the frame counters still moving.
8. **Lock:** lock the session with the usual locker (e.g. `swaypplet lock`), unlock, and check
   that Ctrl+Alt+Shift+Escape is ignored while locked.
9. **Screen power:** `poisectl output eDP-1 power off`: the panel goes black with no backlight and
   DP-3 stays lit; `poisectl output eDP-1 power on` brings it back with the same mode, colours and
   windows. Then lock, wait for the idle timeout to turn both off,
   and press a key: only the lock screen may appear. Do it once across a suspend and once
   with the DP-3 cable pulled while it is off.
10. **Quit:** Super+Shift+E (or `poisectl exit`). The console should come back clean on VT3.
11. **Emergency:** run once more and press Ctrl+Alt+Shift+Escape. The console should come back clean.
12. **Collect:** `dev/collect-logs.sh` prints the tarball path to hand back.
