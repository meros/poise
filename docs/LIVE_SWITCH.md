# Live switch

Poise can be replaced while your apps run. You update, switch to the new build, and every window is
where it was. The same mechanism brings Poise back after a crash. This page covers how to use it,
what survives, and how it works.

- [Switch and go back](#switch-and-go-back)
- [What survives](#what-survives)
- [When a build is bad](#when-a-build-is-bad)
- [When a switch is refused](#when-a-switch-is-refused)
- [How it works](#how-it-works)

## Switch and go back

The login session runs Poise under a small process called `poise-host`, which you control with
`ctl`:

```sh
poise-host ctl switch     # to the build that is installed now
poise-host ctl back       # to the build before; again to go forward
poise-host ctl status     # what runs, as JSON
```

So an update with a Nix profile is `nix profile upgrade poise` followed by `poise-host ctl switch`.
[INSTALL.md](INSTALL.md#update) has the steps for NixOS too.

The screens keep their last picture until the new build draws. To keep that moment short, `ctl`
first reads the new build into memory, for at most 3 seconds.

`switch` and `back` answer once the new build has run for 10 seconds. `freeze_ms` in the answer says
how long the picture stood still. For scripts, the exit status is:

| Status | Meaning |
| --- | --- |
| 0 | The build you asked for runs |
| 1 | The switch was refused, or the new build failed and the old one is back |
| 2 | There is no host, the command is wrong, or the new build does not run or rejects the config |

**From a text console,** `ctl` cannot find the host through `$WAYLAND_DISPLAY`. Name its socket:

```sh
poise-host --admin-socket $XDG_RUNTIME_DIR/wayland-1.host ctl switch
```

**To run another build or other arguments,** give the whole command:
`poise-host ctl switch -- <poise> <arguments>`. A later `ctl switch` without a command, and a
restart after a crash, use the same arguments again.

**To log in without the host,** run
`mkdir -p ~/.config/poise && touch ~/.config/poise/no-host`. A crash then ends the session,
as it does in sway.

A switch does not replace `poise-host` itself, `poise-session` or the login screen. Those change at
the next login.

## What survives

| | After a switch or a crash |
| --- | --- |
| Wayland and X11 apps, panels, launchers | Stay open |
| Workspaces, window tree, floating windows, focus, marks, scratchpad | Stay |
| Layouts with their columns and ratios, `workspace_transform` | Stay |
| Clipboard | Stays |
| Keyboard layout, Caps Lock, Num Lock, binding mode | Stay |
| A locked screen | Stays locked, with the lock screen connected. No window shows at any moment |
| Screens that are off | Stay off |
| Apps that were told that nobody sees them | Sleep on |
| Windows that [wait for their command](SETTINGS.md#windows-that-open-at-once) | Stay ready |
| `swaymsg` and other clients of `SWAYSOCK` | Stay connected, and hear that workspaces, outputs and mode changed. A panel can [ask again what this build can do](PANELS.md#when-to-ask-again) |
| Session services, such as the bar and the idle manager | Not restarted |
| `exec` lines of the config | Do not run again |
| [Pins](PINS.md) | Stay, in their place |
| Open menus and drags | Close |
| Held keys and buttons | Are let go |
| A touch or pen stroke | Ends. Touch and pen go on working |
| Animations | Jump to their end |
| Screen recording and sharing | Stop. Start them again in the app |
| Night light (`wlr-gamma-control`) | The program is told, and has to set it again |
| Undo history, sessions of AI agents | Lost. Clients of `POISE_AI_SOCK` connect again |

### Settings

The new Poise reads your config again, so an edited file counts after a switch. On top of that it
keeps what you changed with commands since the config was last read:

| Set with a command | Kept |
| --- | --- |
| `output`: `bg`, `mode`, `scale`, `position`, `transform`, `adaptive_sync`, `sdr_brightness`, `hdr off`, `enable`, `disable`, `power` | Yes, also when a program such as kanshi set them |
| `output ... hdr on` | Over a switch. After a crash or a fallback HDR starts off, even if the config turns it on |
| Other settings, such as `input`, `gaps`, `corner_radius`, `poise_look`, `client.*`, `for_window` and `layer_effects` | Yes |
| `blur`, `shadows`, `poise_window_scale`, `poise_window_zoom`, `border`, `title_format`, marks | Yes, with the window |

A `reload` goes back to the config, with [a few exceptions](SETTINGS.md#what-a-reload-keeps).

An older build may not know a setting or a layout that a newer one saved. It ignores what it does
not know. In the worst case the apps stay open, but the windows are laid out afresh.

## When a build is bad

A new build has to prove itself. If it does not, the old one takes over again without your help.

| What fails | What happens |
| --- | --- |
| The new build crashes, hangs, or is not ready within 20 seconds | The old one comes back |
| The new build crashes within 10 seconds after it was ready | The old one comes back |
| Poise crashes later | The same build starts again at once. If a start fails within 10 seconds, the next attempts wait 200 ms, 1 s and 2 s |
| Four starts in a row fail | The build before starts, if there is one. Otherwise the session ends at the login screen |
| Poise does not answer for 20 seconds | It is stopped and started again |
| The config has mistakes when Poise starts again | Poise leaves out the wrong lines, and uses its defaults only if it cannot read the file at all. `reload` reads it again |
| One app cannot be moved within 15 seconds | That app is disconnected. The others stay |
| `poise-host` does not start at login, crashes in the first minute, or no Poise runs under it | `poise-session` starts Poise without it |
| `poise-host` crashes later | The session ends at the login screen |

## When a switch is refused

Nothing stops, and `ctl` says why:

- **The screen is about to be locked.** The lock was asked for but does not hold yet. Once it holds,
  a switch works and the screen stays locked.
- **Another switch or start** is not finished.
- **The new build cannot run, or rejects the config.** `ctl switch` runs `poise --check-config`
  first; `ctl back` does not.
- **There is no earlier build** to go `back` to.

## How it works

```text
   apps, panels, xwayland-satellite, IPC clients
                        │
                        │  Wayland, X11 and sway IPC sockets that never close
                        ▼
   ┌──────────────── poise-host ───────────────┐
   │  a ledger of every app's protocol objects │
   │  the latest window state                  │
   │  open graphics cards and input devices    │
   └────────────────────┬──────────────────────┘
                        │  one connection for each app, and a control socket
                        ▼
                      poise     any build
```

Apps connect to `poise-host`, not to Poise. The host passes their messages on, so when Poise goes
away no app sees its connection close. When the next Poise starts, the host brings it up to date.

### Replaying the Wayland connection

A Wayland app and its compositor share a set of numbered objects: surfaces, buffers, windows, input
devices. An app cannot continue with a compositor that does not know them.

So the host reads the messages between each app and Poise, and keeps a ledger of the objects that
are alive and what describes them. For a new Poise it makes them again, in order: the globals, the
objects, their content, and then live messages. The app's own requests wait in its socket meanwhile.
The app notices at most that a frame took long.

A few things need extra care:

- **Protocol tables come from Poise.** Each build sends its own when it connects, so the host does
  not have to be updated for every new protocol.
- **Serials keep rising** from one Poise to the next. Apps use them to match answers to events.
- **Debts are paid.** The host sends the frame callbacks and buffer releases that the old Poise
  owed, and answers the configures that the replay caused. Otherwise an app could wait for ever.
- **Buffers with explicit sync** are replayed for the last few frames, since the old Poise may owe
  their release. Those too small for the newest crop, as after a resize, are given back without
  being shown.

### The window state

The ledger makes the windows exist again, but does not say where they were. Poise sends the host a
snapshot of its window state after every change, at most every 16 ms, or every 250 ms while only the
pointer moves. The next Poise takes over the latest snapshot before the windows come back. If it
does not know the format, it ignores it: the apps stay, in a fresh layout.

### The screens

The host opens each graphics card once and keeps that file open for the whole session. A new Poise
takes the screens over without setting a mode, and the last picture stays up until its first frame.
Poise draws through a file of its own, so the kernel frees its graphics memory when it dies.

### The lock

The host remembers that the session is locked, and every new Poise then starts locked, whether after
a switch, a crash or a fallback. If Poise dies after a lock was asked for but before it was shown,
the host first turns the picture off.

After a change of scale, mode or transform, the replayed picture of the lock screen can have the old
size. By the protocol, that is an error that disconnects the program. Poise accepts such pictures
from a lock screen until it has answered the new Poise itself.

### Why at the Wayland wire

What an app loses in a crash is the state of its protocol objects. In Poise that state sits in
Smithay, right beside the window manager, so a process that kept it directly would hold most of
Poise. At the wire the same state can be written down as messages, and the process that does so
stays small. `poise-host` has no graphics code. It must be simple and change rarely, because a bug
in it ends the session.

The alternatives fall short:

- **Starting the new build in the same process** needs the same replay, and a crash still ends the
  session.
- **Apps that reconnect by themselves** would be the clean way, but only Qt can do it.
- **Loading the window manager as a library** covers too little of Poise, and a bad one ends the
  session.

The host is the crate `crates/poise-host`. [internals/ARCHITECTURE.md](internals/ARCHITECTURE.md)
shows where it fits, and [internals/TESTING.md](internals/TESTING.md) how to run a switch in a
window or on virtual screens.
