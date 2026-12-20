# Live switch: replace a running Poise while the apps stay open

Status: direction accepted by the owner 2026-12-20 (host + ledger). Not built yet; phase 1 is next. The spike is in `docs/live-switch-spike/`.

## Recommendation

Split Poise in two processes, but at the Wayland wire and not at the renderer:

- **`poise-host`** (small, rarely changes) owns the client connections, a ledger of live protocol
  objects, the libseat session with its DRM and input devices, and the IPC and X11 listening sockets.
- **`poise`** (everything we work on: protocols, WM, scene, input, rendering, KMS) connects to the host
  and can be stopped, killed or replaced at any time. The host replays the ledger into the new one.

```text
apps, swaypplet, xwayland-satellite
        │  Wayland sockets (never close)
   poise-host   ledger · WM snapshot · DRM/input fds · IPC + X11 sockets · last good build
        │  one connection per app + a control socket
      poise     restartable: any build
```

The renderer cannot be the boundary. The protocol state (objects, buffers, configures) sits in
Smithay next to the window manager, so a "process part" that kept it would contain most of
`poise-backend`, the crate that changes most: it is in nearly every one of the 66 commits so far.

## What the spike showed

A throwaway Python host in front of the unmodified offscreen Poise (release build of 2026-12-19).
Poise was killed with `kill -9` three times per run, and a new one started.

| App | Result after 3 kills |
| --- | --- |
| Alacritty (GL, dma-buf) | same shell PID, typed commands answered after each kill |
| GNOME Calculator (GTK4) | typed `12+30` + Enter gives 42 |
| Chrome (Ozone) | keeps rendering, page clock advances |
| all three together | all alive, all redrawn |

None of these toolkits can reconnect by itself. Replay was 27 to 86 requests per app, with generic rules
plus a special case for surfaces and configures. It took 0.15 to 1.0 s in interpreted Python on a busy
machine, so that is not a number for the real thing.

KMS, on the vkms card (`drmhold.py`): when another process holds the same DRM handle, `kill -9` of the
process that set the mode leaves its framebuffer on the CRTC, and the next process sets a new one on the
same handle. So the screen freezes on the last frame; it does not go black.

**Not tested:** real Intel hardware, X11 apps, swaypplet (layer-shell), session lock, popups,
clipboard, drag and drop, explicit sync, several outputs, screen sharing, the cost of the extra hop.

What the spike taught (rules for the real one):

- Serials must keep rising across a switch. Chrome logged a failed check when they restarted at 1.
- The host acks the replayed configures itself and drops late acks; a duplicate ack is a fatal error.
- Global names need a stable mapping, or a new global in the new build breaks late binds.
- Frame callbacks and buffer releases that the old process owed must be sent by the host.
- A parent that the app destroyed (shm pool, dmabuf params) must be recreated while a child lives.
- Window order changed at one switch: the tree needs the WM snapshot, replay order is not enough.
- In one run one connection failed to replay (broken pipe). All three apps survived; I did not find
  which connection it was.

## Alternatives

| Option | Apps survive | Survives a crash of the new build | Verdict |
| --- | --- | --- | --- |
| **Host with ledger** | all, by replay | yes | recommended |
| Re-exec in place | all, but needs the same replay | no: the state dies with the process | same work, less gain |
| Only keep the socket, apps reconnect | Qt 6.6+ with `QT_WAYLAND_RECONNECT=1` | Qt only | does not cover this desktop |
| Hot-reload a dylib for WM or scene | all | no, a bad dylib kills the session | covers too little |
| Separate WM process (river) | all, for WM changes only | WM part only | does not cover rendering or protocols |

- **Re-exec:** file descriptors survive `execve`, but `wayland-backend` keeps its object map private and has
  no import, and Smithay's per-surface state has none either. The new binary would have to replay
  requests into itself. Its advantage is no extra hop per message.
- **Reconnect:** KWin relies on this. GTK's merge request is a draft from 2021, winit's issue is open, and
  the Qt author says GL state has no general solution in other toolkits.
- **Dylib:** Rust has no stable ABI, and few commits touch only WM or scene.
- **Prior art for replay:** Arcan's bridge rebuilds clients from the last known state; wprs does it for remote
  sessions (shm only). `wl-proxy` (MIT/Apache) has generated bindings for nearly every protocol we use
  and may serve as the base, but it has no support for changing servers.

## What survives

"Expected" follows from the design and is untested.

| Thing | At a switch |
| --- | --- |
| Wayland apps and GPU buffers | yes, tested |
| X11 apps | expected: satellite is a Wayland client. The host must own the X11 sockets and start it |
| swaypplet bar, launcher | expected; the IPC client already reconnects, so the socket path must stay the same |
| Workspaces, tree, focus, marks, scratchpad | with a WM snapshot: the parts already derive serde, `WmSnapshot` itself does not |
| Clipboard | expected: the owning app stays, the host replays the selection |
| Undo history, timeline, AI sessions | lost at first |
| Open menus, drags, held keys | cancelled |
| Screen recording and sharing | interrupted; the app must start it again |
| Animations | jump to their end |

**Lock:** the host keeps a "locked" flag outside Poise. A new Poise starts locked when it is set and shows
nothing but the lock surface or a solid colour. A deliberate switch is refused while locked; a crash while
locked restarts locked.

## Screen and timing

On this laptop Poise needs 1.0 to 1.6 s from start to ready (logs of 2026-12-20): about 0.5 s for
GPU setup and 0.6 to 0.9 s for connectors. That is the first version's freeze. Later the new process can
set up its GPU state before the old one stops; the connector part needs the device, but not a modeset.
Today `DrmDevice::new(.., true)` switches all outputs off at start (`drm/mod.rs:530`); it must become
`false` for a takeover. libseat stays in the host because logind ties the devices to that connection.
Smithay's `Session` trait is public, so Poise can get its devices from the host through it.

## A bad new version

1. Before the switch: `--check-config`, then an offscreen start of the new build.
2. The old build and the WM snapshot are kept. If the new one crashes or is not healthy within 10 s, the
   host starts the old one and replays again.
3. A snapshot with an unknown version is ignored: apps stay, windows are tiled by default.
4. If the old build fails too, the host goes back to the greeter, as a crash does today.
5. An app whose replay fails is disconnected; the others stay.

The same path covers ordinary crashes: Poise restarts and the apps stay.

A bug in `poise-host` still ends the session. That is why it must stay small and have no GPU code.

## Daily use

`poise-switch` builds the working tree, runs the checks, switches and prints the result;
`poise-switch --back` returns to the previous build. `poise-session` starts `poise-host`, which starts the
installed `poise`. After `nix profile upgrade poise` a switch replaces the next login.

| Change | Needs |
| --- | --- |
| WM, scene, input, rendering, shaders, KMS, config, IPC, new protocols | a switch |
| Removing a protocol that an app uses | a switch, and that app may have to restart |
| Environment of running apps | restart the app |
| `poise-host` itself, `poise-session`, the greeter | a new login |

New protocols need no host change if Poise gives the host its protocol tables when it connects.

## Plan

Each phase is useful alone and has a point to stop at.

1. **Host and replay, no hardware.** `poise-host` in Rust with ledger and replay, opt-in for nested and
   offscreen runs; WM snapshot; harness tests that kill Poise under real clients, including an X11 app,
   swaypplet, popups, clipboard and lock. *Stop if* swaypplet, Chrome or X11 cannot be made reliable, or the
   extra hop shows in input latency.
2. **Real screen.** The host owns libseat and the devices; frozen frame instead of black. Checked on vkms, then by
   the owner in `poise-try`. The login session does not change.
3. **`poise-switch`.** One command, health check, automatic fallback. Used in `poise-try` first.
4. **Login session.** `poise-session` uses the host; crashes keep the apps. Then a shorter freeze.

## Run the spike

`docs/live-switch-spike/` has paths of this machine in it and is deleted when phase 1 lands. It needs `poise`
and `poisectl` binaries beside `run.sh`:

```sh
dev/isolated-session.sh docs/live-switch-spike/run.sh alacritty alacritty
```

## Sources

- [Qt 6.6 compositor handoffs](https://blog.davidedmundson.co.uk/blog/qt6_wayland_robustness/)
- [GTK draft merge request](https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/4073), [winit issue](https://github.com/rust-windowing/winit/issues/3427)
- [wl-restart](https://github.com/Ferdi265/wl-restart), [wlx](https://github.com/ascent12/wlx)
- [Arcan crash recovery](https://arcan-fe.com/2017/12/24/crash-resilient-wayland-compositing/), [wprs](https://github.com/wayland-transpositor/wprs)
- [river](https://codeberg.org/river/river), [wl-proxy](https://github.com/mahkoh/wl-proxy)
