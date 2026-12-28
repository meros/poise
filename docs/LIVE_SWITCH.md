# Live switch

Replace the running Poise with another build, or let a crashed one start again, while every app
stays open.

- [Use it](#use-it)
- [When a switch is refused](#when-a-switch-is-refused)
- [What survives](#what-survives)
- [A bad new build, and a crash](#a-bad-new-build-and-a-crash)
- [How it works](#how-it-works)
- [Tests and numbers](#tests-and-numbers)

## Use it

The login session runs Poise under a small process, `poise-host`. After an update:

```sh
nix profile upgrade poise
poise-host ctl switch     # the build that the profile has now
poise-host ctl back       # the build before; once more goes forward again
poise-host ctl status     # what runs, as JSON
```

The screens keep their last picture until the new build draws. Before that, `ctl` reads the new
build into memory, for 3 seconds at most, so that a busy disk does not hold the picture.
`ctl switch` and `ctl back` answer when the new build has run for 10 seconds; `freeze_ms` in the
answer says how long the picture stood still. The exit status is 0 when the asked build runs, 1 when
the switch was refused or the old build came back, and 2 when there is no host, the command is
wrong, or the new build does not run or does not accept the config.

`ctl` finds the host through `$WAYLAND_DISPLAY`. From a text console, name its socket:
`poise-host --admin-socket $XDG_RUNTIME_DIR/wayland-1.host ctl switch`.

`poise-host` itself, `poise-session` and the login screen are replaced at the next login only. A
host from version 0.9.0 or before refuses a switch while the screen is locked.

To log in without the host, `touch ~/.config/poise/no-host`. Then a crash ends the session, as in
sway.

**A command of your own.** `ctl switch -- <poise> <arguments>` starts exactly that. A later
`ctl switch` without a command, and a restart after a crash, use the same arguments again.

**In a window**, to try it: `dev/run-hosted.sh --exec alacritty`, in a checkout, after
`cargo build --release -p poise-compositor -p poise-host`.

## When a switch is refused

Nothing stops, and `ctl` says why:

- the screen is about to be locked: the lock was asked for and does not hold yet. Once it holds, a
  switch works, and the screen stays locked;
- another switch, or a start, is not finished;
- the new build cannot run, or it does not accept the config (`poise --check-config`; only
  `ctl switch` checks this);
- `back` when there is no earlier build.

## What survives

| Thing | A switch or a crash |
| --- | --- |
| Wayland and X11 apps, panels, launchers | Stay open |
| Workspaces, window tree, floating windows, focus, marks, scratchpad | Stay |
| Layout engine and its columns or ratios, `workspace_transform` | Stay |
| Clipboard | Stays |
| `swaymsg` and other clients of `SWAYSOCK` | Stay connected. They hear that workspaces, outputs and mode changed. A panel can [ask again what this build can do](PANELS.md#when-to-ask-again) |
| Session services, such as the bar and the idle manager | Not restarted |
| Keyboard layout, Caps Lock, Num Lock, binding mode | Stay |
| A locked screen | Stays locked, and shows no window at any moment. The lock screen stays connected, also right after a change of scale or mode |
| Screens that are off | Stay off |
| Apps that were told that nobody sees them | Sleep on |
| Windows that [wait for their command](SETTINGS.md#windows-that-open-at-once) | Stay ready |
| `exec` lines of the config | Do not run again |
| Open menus, drags | Close |
| Held keys and buttons | Are let go |
| Touch and pen | A finger or pen stroke ends. Apps keep the old pen device, which stays silent, beside the new one, and touch stays available to them: GTK 4 (4.24.1) crashes when either goes away at the wrong moment |
| [Pins](PINS.md) | Stay, with their place |
| Undo history, agents' sessions | Lost. Clients of `POISE_AI_SOCK` connect again |
| Screen recording and sharing | Stop. The app has to start again |
| Animations | Jump to their end |
| Night light (`wlr-gamma-control`) | The program is told, and has to set it again |

**From a build before 0.9, with a pen or a touchscreen:** keep pen and fingers off the screen during
the first switch. Afterwards, `ctl back` to such a build, or a fallback to it, still crashes the GTK
4 programs that were open during that switch.

**Settings.** What you set with a command since the config was read is kept, and nothing else: an
edited config counts after a switch.

| Set with a command | Kept |
| --- | --- |
| `output`: `bg`, `mode`, `scale`, `position`, `transform`, `adaptive_sync`, `sdr_brightness`, `hdr off`, `enable`, `disable`, `power` | Yes, also when a program such as kanshi set them |
| `output ... hdr on` | Over a switch. After a crash or a fallback HDR starts off, also when the config turns it on |
| `poise_look`, `client.*`, `gaps`, `floating_snap`, `hide_lone_tab`, `poise_pin_size`, `poise_pin_corner`, `for_window`, `layer_effects` | Yes |
| `blur`, `shadows`, `poise_window_scale`, `poise_window_zoom`, `border`, `title_format`, marks | Yes, with the window |

A `reload` takes all of these back to the config, as it does without a switch, but for
[what stays](SETTINGS.md#when-a-line-is-wrong). A switch back to 0.10.0 or older loses
`floating_snap` and `hide_lone_tab` of a command. After a `workspace <name> gaps` command it has the
gaps of such commands only, and those of its config again after a `reload`.

## A bad new build, and a crash

| What fails | What happens |
| --- | --- |
| The new build crashes, hangs, or is not ready within 20 seconds | The old one comes back by itself |
| The new build crashes within 10 seconds after it was ready | The same |
| Poise crashes later | The same build starts again at once. When a start fails within 10 seconds: again after 200 ms, then 1 s, then 2 s |
| Four starts in a row fail | The build before, if there is one; else the login screen |
| Poise does not answer for 20 seconds | It is stopped and started again |
| The config broke meanwhile | Poise starts with its defaults. `reload` reads the file again |
| One app cannot be moved within 15 seconds | That app is disconnected. The others stay |
| `poise-host` does not start at the login, crashes in the first minute, or no Poise runs under it | `poise-session` starts Poise without it |
| `poise-host` crashes later | The session ends at the login screen |

## How it works

```text
apps, panels, xwayland-satellite
        │  Wayland, X11 and sway IPC sockets that never close
   poise-host    a ledger of every app's objects · the last window state · screens and input devices
        │  one connection for each app, and a control socket
      poise      any build
```

`poise-host` has no graphics code and knows little: it must change rarely, since a bug in it ends
the session.

- **The ledger.** The host reads the Wayland messages between each app and Poise, and keeps a list
  of the objects that are alive. For the next Poise it makes them again: globals, objects, content,
  and then live messages. An app's requests wait in its socket meanwhile. Poise sends its own
  protocol tables when it connects, so a new protocol needs no new host. The exceptions are in
  `crates/poise-host/src/rules.rs`.
- **Serials** keep rising from one Poise to the next. The host answers the configures it caused, and
  sends the frame callbacks and buffer releases that the old Poise owed.
- **Earlier pictures.** The host replays the last few buffers with explicit sync, as the old Poise may
  owe their release. Those that are smaller than the crop of the newest one, as after a resize, are
  given back at once and not shown.
- **The window state.** Poise sends a snapshot after changes, at most every 16 ms (250 ms while only
  the pointer moves). A new Poise takes it over before the windows come back. A snapshot in a format
  it does not know is ignored: the apps stay, in a fresh layout.
- **The screens.** The host opens each graphics card once and keeps that file for the whole session.
  Poise uses its copy only to show pictures. It draws through a file of its own, so the kernel frees
  its memory when it dies. A new Poise takes the screens over without setting a mode, and the last
  picture stays until its first frame.
- **The lock.** The host remembers that the session is locked. A new Poise then starts locked, after
  a switch, a crash and a fallback alike. If
  Poise dies while a lock was asked for but not yet shown, the host turns the picture off first.
  After a change of scale, mode or transform the picture that the host replays can have the size from
  before it. Poise takes such pictures from a lock screen until that has answered the new Poise
  itself; by the protocol it would have to disconnect the lock screen.
- **`SWAYSOCK` and X11.** The host owns both sockets and starts xwayland-satellite.

The code: `crates/poise-host/src/`, on Poise's side `crates/poise-backend/src/host.rs` and
`drm/host_session.rs`.

**Why two processes, and why here.** What the apps would lose is the state of their protocol objects,
which sits in Smithay beside the window manager: a process that kept it would hold most of Poise. So
the cut is at the Wayland wire, and the host replays what it wrote down. Turned down: starting the
new build in the same process (the same replay, and a crash still ends the session), apps that
connect again by themselves (only Qt can), and loading the window manager as a library (covers too
little, and a bad one ends the session).

## Tests and numbers

`crates/poise-harness/tests/live_switch*.rs` and `host_relay.rs` stop, hang and replace Poise under
real clients, at random moments too. `dev/run-vkms-hosted.sh` does it on the kernel's virtual
screens. Three VM checks in `nix flake check` go through a login, an update, a switch, a crash and a
log-out.

| Measured | Result |
| --- | --- |
| Seven switches in real login sessions with Intel graphics, 23 and 24 December 2026 | 472 to 1077 ms, no fallback |
| Virtual screens, switch | 11 to 15 ms |
| Virtual screens, crash | 147 to 342 ms |
| The cost of the host for one input event | 7 to 10 µs |

The first row comes from the logs. How it looked was not written down.
