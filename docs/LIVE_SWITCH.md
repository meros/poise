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
| Layouts with their columns and ratios | Stay |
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
| [Shortcuts of apps](GLOBAL_SHORTCUTS.md) | Go on working. One that is held is let go |
| Open menus and drags | Close. A tab that is dragged out of a browser stays a window, or goes back, as the browser decides |
| Held keys and buttons | Are let go |
| A touch or pen stroke | Ends. Touch and pen go on working |
| Animations | Jump to their end |
| Screen recording and sharing | Stop. Start them again in the app |
| Night light (`wlr-gamma-control`) | Stays |
| Screens that are off | Stay off |
| Undo history, sessions of AI agents | Lost. Clients of `POISE_AI_SOCK` connect again |

### Settings

The new Poise reads your config again, so an edited file counts after a switch. On top of that it
keeps what you changed with commands since the config was last read:

| Set with a command | Kept |
| --- | --- |
| `output`: `bg`, `mode`, `scale`, `position`, `transform`, `adaptive_sync`, `sdr_brightness`, `overlays`, `hdr off`, `enable`, `disable`, `power` | Yes, also when a program such as kanshi set them |
| `output ... hdr on` | Over a switch. After a crash or a fallback HDR starts off, even if the config turns it on, and a box on the screen says so. A `reload` turns it on again. One hang does not turn it off if HDR had worked for 10 seconds; a second hang within 10 minutes does |
| Other settings, such as `input`, `gaps`, `corner_radius`, `poise_look`, `client.*`, `for_window` and `layer_effects` | Yes |
| `blur`, `shadows`, `poise_window_scale`, `poise_window_zoom`, `border`, `title_format`, `inhibit_idle`, marks | Yes, with the window |

A `reload` goes back to the config, with [a few exceptions](SETTINGS.md#what-a-reload-keeps).

An older build may not know a setting or a layout that a newer one saved. It ignores what it does
not know. In the worst case the apps stay open, but the windows are laid out afresh.

## When a build is bad

A new build is watched for its first 10 seconds. If it fails, the old one takes over again without your
help.

| What fails | What happens |
| --- | --- |
| The new build crashes, hangs, or is not ready within 20 seconds | The old one comes back |
| The new build crashes within 10 seconds after it was ready | The old one comes back |
| Poise crashes later | The same build starts again at once. If a start fails within 10 seconds, the next attempts wait 200 ms, 1 s and 2 s |
| Four starts in a row fail | The build before starts, if there is one. Otherwise the session ends at the login screen |
| Poise says nothing for 20 seconds | It is stopped and started again. If it waits for the graphics driver, a disk or memory, it gets up to a minute, because a loaded computer can need that after a sleep. Time asleep does not count |
| The config has mistakes when Poise starts again | Poise leaves out the wrong lines, and uses its defaults only if it cannot read the file at all. `reload` reads it again |
| One app does something that ends Poise, and ends the next one too when it comes back | That app is disconnected, and the log names it. The others stay |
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

The host keeps three things for that:

- **A ledger of protocol objects.** An app and its compositor share numbered objects, such as surfaces,
  buffers and windows. The host reads the messages between them and notes which objects are alive. For a
  new Poise it makes them again, and then lets live messages through. The app notices at most that a
  frame took long.
- **The window state.** Poise sends the host a snapshot of workspaces, sizes and focus as they change, and
  the next Poise starts from the latest.
- **The screens and the lock.** The host holds the graphics cards open, so the last picture stays up, and
  it remembers that the session is locked, so every new Poise starts locked.

[How live switch works inside](internals/LIVE_SWITCH.md) has the details, and why it is built this way.
