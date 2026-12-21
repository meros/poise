# Live switch: replace a running Poise while the apps stay open

Status: phase 1 is built (2026-12-21): `poise-host` with ledger and replay, for nested and
offscreen runs, opt-in. Phase 2 (the host owns libseat and the devices) is next, in its own thread.
The login session does not use the host. Results, numbers and what phase 2 must know are in
[Phase 1: what was built and measured](#phase-1-what-was-built-and-measured).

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

A throwaway Python host (deleted when phase 1 landed; it is in the git history) in front of the unmodified offscreen Poise (release build of 2026-12-19).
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
- In one run one connection failed to replay (broken pipe). Found in phase 1: GNOME Calculator (GTK4)
  opens short extra connections, and one closed while Poise was down. The spike noticed a closed app
  socket only in its main loop, not while it waited for the new Poise, so it replayed into a closed
  socket. The app was not affected. `poise-host` watches app sockets all the time and never replays an
  app that left (`an_app_that_leaves_while_poise_is_gone_is_not_moved`).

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

Tested in phase 1 (nested and offscreen; real screens are phase 2).

| Thing | At a switch |
| --- | --- |
| Wayland apps and GPU buffers | yes |
| X11 apps | yes: the host owns the X11 sockets and starts xwayland-satellite |
| swaypplet bar, launcher | yes; its IPC reconnects to the same socket path |
| Workspaces, tree, focus, marks, scratchpad | yes, by the WM snapshot |
| Clipboard | yes: the owning app stays, the host replays the selection |
| Undo history, timeline, AI sessions | lost |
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

1. **Host and replay, no hardware.** *Done 2026-12-21; see below.* `poise-host` in Rust with ledger and replay, opt-in for nested and
   offscreen runs; WM snapshot; harness tests that kill Poise under real clients, including an X11 app,
   swaypplet, popups, clipboard and lock. *Stop if* swaypplet, Chrome or X11 cannot be made reliable, or the
   extra hop shows in input latency.
2. **Real screen.** The host owns libseat and the devices; frozen frame instead of black. Checked on vkms, then by
   the owner in `poise-try`. The login session does not change.
3. **`poise-switch`.** One command, health check, automatic fallback. Used in `poise-try` first.
4. **Login session.** `poise-session` uses the host; crashes keep the apps. Then a shorter freeze.

## Phase 1: what was built and measured

### Run it

```sh
cargo build --release -p poise-compositor -p poise-host
dev/run-hosted.sh --exec alacritty     # nested in the current session, desktop of its own
target/release/poise-host -- target/release/poise --offscreen    # or by hand
poise-host ctl status                  # from an app inside; also switch, switch -- <cmd>, back
```

`poise-host` prints where it listens and logs to stderr. Options: `--socket`, `--admin-socket`,
`--hang-limit` (20 s), `--switch-limit` (20 s), `--probation` (10 s). Apps, `--exec` commands and
the config's `exec` lines get the host's `WAYLAND_DISPLAY`, `DISPLAY` and `SWAYSOCK`; `--exec` and
`exec` run only at the first start, not after a restart.

### How it works

- **Wire.** The host decodes messages with the protocol tables that Poise sends in its hello (all
  interfaces Poise knows, plus `crates/poise-host/src/rules.rs`: which requests make, destroy or
  change content, which events pair up, which carry serials). A new protocol in Poise needs no host
  change. "Down" is the app side, "up" the Poise side; each app has its own connection to Poise and
  its own id maps. Ledger keys are never reused.
- **Control socket** (`--host-fd`, u32 length + JSON, fds by `SCM_RIGHTS`, `PROTOCOL = 1`). Poise
  sends hello, ready, serial, WM snapshot, locked, pong, quit. The host sends welcome (generation,
  lock state, serial to continue from, last snapshot, X display), one `Client` per app (real pid,
  sandbox engine and app id, whether it is xwayland-satellite), surfaces, replayed, settled, ping.
  A sandboxed app (`wp_security_context_v1`) stays sandboxed in every new Poise and gets no
  privileged global.
- **Replay** in stages, each ended by `wl_display.sync`: globals, objects, content, live. App
  requests wait in their socket meanwhile. Serials continue above the old Poise's last one. Configures
  are acked by the host. Frame callbacks and buffer releases that the old Poise owed are sent by the
  host. Enter/leave, focus and pressed keys are let go with made-up events whose serials stay below the
  new Poise's first; Poise sends fresh ones after `settled`.
- **WM snapshot**: `poise_wm::WmSession`, `SESSION_FORMAT = 1`, sent at most every 16 ms (every 250 ms
  when only the pointer moved) and at a clean exit. Windows keep their `WindowId`, so workspaces,
  tree, floating, marks, scratchpad and focus come back. The engine gives the ids out
  (`poise_shell::World`); its counter travels in `next_window_id`, so a new window never takes the
  id of one that is gone. An unknown format gives the default layout.
  Outputs are matched by name.
- **Supervision.** Poise is restarted when it exits, crashes or stops answering pings for
  `--hang-limit`. A deliberate switch (`ctl switch`) must be ready within `--switch-limit` and live
  through `--probation`, or the host goes back to the build before. Four crashes in a row end the
  session (exit 1), as a crash ends it today. Only Poise's `quit` (logout) ends it on purpose.
- **Lock.** The host keeps the lock state. A new Poise starts locked (`Locked{owner: None}`), shows
  only lock surfaces or a solid colour, and a new lock client may take over. A switch is refused while
  locked.
- **X11.** The host owns the X display (lock file and sockets) and starts xwayland-satellite on the
  first X client; satellite is an app like any other and survives a switch.

### Tests

`crates/poise-harness/tests/live_switch*.rs` and `crates/poise-harness/tests/host_relay.rs` run the
real host and a headless Poise as processes (`test-host`, `test-poise`) and kill, hang and replace
it under strict raw clients:

| Area | Tests |
| --- | --- |
| Kills | windows keep places; many kills leak nothing (objects, fds); a kill at every moment of a move; an app that starts or leaves while Poise is gone; a hung Poise is replaced |
| Builds | switch and back; a bad build falls back (crash, hang, protocol 99, missing binary); a build that never works; crash loop ends the session; logout ends it; unknown snapshot format; `ctl` |
| Protocols | nothing announced twice; menus close and can reopen; menu opened while gone; clipboard; keys and pointer let go and come back; frame callbacks and buffer release; state before a commit; layer surfaces and subsurfaces (same pixels); pointer lock comes back; drag cancelled; text input and input method; a protocol the new build lacks |
| Lock | stays locked and can be unlocked; switch refused; unlock during the crash counts; a dead lock client does not unlock and a new one can take over; no other app takes the lock; pending lock kept or dropped. The screen is sampled throughout and never shows the window |
| Hostile | same globals direct and via host, also sandboxed; sandbox holds over switches; malformed messages end only their app; fd flood; an app that stops reading; 20 000 objects; bad admin requests; random sessions under random kills |
| Fuzz | `host_relay`: random apps against a strict fake Poise under random kills (`POISE_SEED`, `POISE_FUZZ`), garbage from apps and from Poise |

### Real apps (release build, offscreen Poise, `dev/isolated-session.sh`)

Three `kill -9` and one `ctl switch` each, twice: Alacritty, GNOME Calculator and Text Editor
(GTK4), Chrome on Wayland, Chrome on X11 through xwayland-satellite (same satellite pid throughout),
swaypplet (layer-shell bar), wl-copy. All stayed alive with the same windows in the same places;
the clipboard still pasted; text typed with `wtype` after each kill arrived in Alacritty; swaypplet's
bar stayed and it reconnected its sway IPC by itself (the `SWAYSOCK` path is named after the host and
does not change).

### Numbers

- **Extra hop:** `wl_display.sync` roundtrip, host and plain Poise running at the same time, measured
  alternately (5 000 samples each, release): median 26 µs via the host against 7 to 13 µs direct,
  p99 at most 53 µs. So an input event, which crosses the host once, costs about 7 to 10 µs more.
  Under heavy load from other processes, tails of 1 to 3 ms showed up in single runs, for the direct
  path too.
- **Freeze** (old Poise gone until apps are moved, release, with the apps above): 67 to 498 ms, most
  runs under 110 ms; Poise start is most of it. A debug build: 190 to 1060 ms. In the tests 13 to
  50 ms.

### Does not survive a switch

Runtime-only changes are lost: `gaps` commands, `output * bg`, the binding mode, WM undo history,
AI bridge state, workspace transforms, caps lock state, DPMS state. Open menus and popups are closed,
drags are cancelled, held keys are released. The pointer position of the last 250 ms and WM changes
of the last 16 ms before a crash are lost. A `zwp_linux_dmabuf_v1` v1 buffer (no `create_immed`)
shows only from the app's next frame. Screen recording and sharing stop. Animations jump to their
end. Seen once in three runs: the first line typed right after start was lost while Chrome opened
(not reproduced; likely Chrome taking focus).

### "Stop if"

Not met: swaypplet, Chrome (Wayland and X11) and the X11 path survived every kill, and the hop costs
microseconds.

### What phase 2 must know

- The host has no GPU code and must stay so; libseat goes into the host, devices go to Poise through
  the control socket (fds by `SCM_RIGHTS` already work there).
- Poise keeps its `WindowId`s and `OutputId`s only through the snapshot; outputs are matched by
  connector name. A new Poise must not switch outputs off at start (`DrmDevice::new(.., true)`).
- Frames are held until `settled` or 1.5 s, so a new Poise does not show a half-restored desktop.
- The lock rule holds for DRM too: a new Poise starts locked when the host says so and shows no
  content before the lock surface.
- Freeze today is mostly Poise start; on DRM add GPU setup and connectors (1.0 to 1.6 s measured).

## Sources

- [Qt 6.6 compositor handoffs](https://blog.davidedmundson.co.uk/blog/qt6_wayland_robustness/)
- [GTK draft merge request](https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/4073), [winit issue](https://github.com/rust-windowing/winit/issues/3427)
- [wl-restart](https://github.com/Ferdi265/wl-restart), [wlx](https://github.com/ascent12/wlx)
- [Arcan crash recovery](https://arcan-fe.com/2017/12/24/crash-resilient-wayland-compositing/), [wprs](https://github.com/wayland-transpositor/wprs)
- [river](https://codeberg.org/river/river), [wl-proxy](https://github.com/mahkoh/wl-proxy)
