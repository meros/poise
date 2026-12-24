# Live switch: replace a running Poise while the apps stay open

Status: phases 1, 2 and 4 are built. The login session (`poise-session`) runs Poise under
`poise-host --seat`: after `nix profile upgrade poise`, `poise-host ctl switch` changes the build
with every app and session service still running, and a crash keeps them too. See
[Phase 4](#phase-4-the-login-session). Checked in VMs and on vkms; the check on the owner's screens
is in [DOGFOODING.md](DOGFOODING.md). Phase 3 (`poise-switch`, from a working tree) is not built.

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
| What commands and clients set since the config was read | yes, see below |
| Clipboard | yes: the owning app stays, the host replays the selection |
| Undo history, timeline, AI sessions | lost |
| Open menus, drags, held keys | cancelled |
| Screen recording and sharing | interrupted; the app must start it again |
| Animations | jump to their end |

**Settings:** the snapshot carries what differs from the config, and nothing else, so an edited config
still counts after an upgrade. The same goes for a switch, a crash and a fallback.

| Set at run time | Kept |
| --- | --- |
| `output`: bg, mode, scale, position, transform, adaptive_sync, sdr_brightness, hdr off, enable/disable, power (also by `wlr-output-management` and switch bindings) | yes; set before the screens light up |
| `poise_look`, `client.*`, `gaps`, `floating_snap`, `hide_lone_tab`, `for_window`, `layer_effects` | yes |
| `poise_hdr_dimming` | yes |
| `output ... hdr on` | over a switch only. After a crash, a hang or a fallback HDR starts off, also when the config asks for it, and the log says why; a command or a reload that changes outputs turns it on. A host from before `after_switch` cannot tell, so HDR then starts off after a switch too |
| Binding mode | yes, if the config still has a binding for it; `mode` subscribers hear the active one |
| Keyboard layout, Caps Lock, Num Lock | yes |
| Layout engine and its state, `workspace_transform` | yes, with the workspace |
| `blur`, `shadows`, `poise_window_scale`, `border`, `title_format`, marks | yes, with the window |
| `input`, `corner_radius`, `blur_*`, `shadow_*`, `default_border` over IPC | these do nothing at run time, only in the config |
| Night light (`wlr-gamma-control`) | no: the client hears `failed` and must ask again |

A config reload does what it does without a switch: the output settings and `client.*` go back to the
config, others when their part of the config changed. `poisectl debug dump` shows what is carried
(`set_at_runtime`, `layer_effects` in `poise_inspect_glass`). A value that another build wrote
differently is left out by itself. The engine keeps its settings in `settings`, the i3 shell in
`wm_settings`; a snapshot of a build before these keys reads as "nothing was set".

**A slow end:** a Poise that ends closes its apps' sockets first and may take seconds until the
process is gone. The host drops an app that Poise closed only when Poise answers a ping after that;
otherwise the app goes to the next Poise. The clients of `SWAYSOCK` are treated the same.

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
installed `poise`. The flake's package holds `poise-host` next to `poise`. After
`nix profile upgrade poise`, `poise-host ctl switch` starts the new build without a logout: a
switch without a command looks up the path the host was started with again (a profile path such
as `~/.nix-profile/bin/poise` names the new store path now), while a crash restarts the store path
that ran. `ctl status` shows both: `command` is what runs, `given` the path it was started by
(proved by the `host-upgrade` VM check, `nix/host-upgrade-test.nix`).

### Another look

`--look` is read at start, so a switch is also the way to another look with the apps open. Take the
command that runs and add `--look win31`:

```sh
mapfile -t cmd < <(poise-host ctl status | jq -r '.command[]')
poise-host ctl switch -- "${cmd[@]}" --look win31     # the Windows 3.1 look
poise-host ctl back                                   # the look from before
```

These lines are for bash; `ctl` finds the host from `$WAYLAND_DISPLAY`. It needs Poise to run under
`poise-host` (`ctl status` says so); without the host, a look needs a new login or `poise --nested
--look win31` in a window. Tiles, floating windows, workspaces and focus stay. What a switch loses
is in the table above, open menus among them. A crash meanwhile comes back in the 3.1 look, and so
does a `ctl switch` without a command: only `ctl back` returns, and it goes back one step, so do it
before the next switch. Checked headless
(`a_switch_to_the_31_look_and_back_keeps_the_desktop`) and on vkms (`dev/run-vkms-hosted.sh`), not
yet on the real screen.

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
   the owner in `poise-try`. *Built*; see
   [Phase 2](#phase-2-the-host-owns-the-seat-design-being-built).
3. **`poise-switch`.** One command, health check, automatic fallback. Used in `poise-try` first.
4. **Login session.** `poise-session` uses the host; crashes keep the apps. *Built*; see
   [Phase 4](#phase-4-the-login-session). Then a shorter freeze.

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

WM undo history and AI bridge state are lost (settings are kept, see "What survives"). Open menus and popups are closed,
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

## Phase 2: the host owns the seat (built; checked on vkms)

On the real DRM backend `poise-host --seat` opens the libseat session and the devices, and Poise
gets them over the control socket (`PROTOCOL = 2`). A killed or replaced Poise leaves its last
frame on the screen; the apps stay as in phase 1. The login session uses it since phase 4.

### Two files per card, so a kill leaks nothing

The spike kept the frame because old and new Poise share one open DRM file. But framebuffers, GEM
buffers and the driver's contexts belong to the open *file*, not the process: if Poise rendered on
the shared file, every kill would leak all of its GPU memory until logout. So:

- **D, the KMS file**: the card opened by the host through libseat and kept for the session; every
  Poise gets a copy of it. Used only for KMS: atomic commits, `AddFB2`, reading planes and CRTCs.
  DRM master stays on it; logind or seatd drop and set it at VT switches.
- **F, the render file**: Poise's own. The render node (`/dev/dri/renderD128`) when the card has
  one: no master, no authentication. Otherwise (vkms) a private open of the card authenticated
  through D (`drmAuthMagic`). GBM, EGL, the renderer, swapchains and the GPU-memory helper live on F,
  and the kernel frees all of it when Poise dies.
- **Framebuffers**: a buffer from F or a client's dmabuf (direct scanout) is imported into D with
  PRIME, gets `AddFB2`, and the GEM handles on D are closed at once, so the framebuffer holds the
  only reference. The cursor is a dumb buffer on D, closed the same way. No GBM device is ever made
  on D: its driver screen (buffers, on xe a VM) would stay there after a kill. Explicit-sync
  timelines of clients are imported into F. Framebuffers stay cached per buffer.
- **Takeover**: a new Poise lists the framebuffers already on D when it starts (only D's own are
  listed, and the host makes none): the dead Poise's. Before it creates its DRM device it closes
  each with `DRM_IOCTL_MODE_CLOSEFB` (Linux 6.8): the framebuffer leaves D's list but stays on the
  screen, and the kernel frees it when the new Poise's first flip replaces it. They must go before
  Smithay starts: it reads the properties of every framebuffer of the file, framebuffers have none,
  and the call fails (`EINVAL`; this stopped every takeover on vkms). A kernel without `CLOSEFB`
  removes them instead: the apps survive, but the screen loses the frozen frame until the first
  flip, and Poise logs a warning.
- **Left behind per kill**: property blobs (mode, gamma, HDR metadata), a few KB.
- Poise without the host keeps one file and does not change.

Rejected: DRM leases (the lessee's framebuffers are removed when it dies, so the screen goes dark,
and a lease is a fixed set of objects); `DRM_IOCTL_MODE_CLOSEFB` after every flip of a running
Poise (a new framebuffer per frame, and Smithay's framebuffer drop would remove a reused id; at a
takeover it is used once, see above); removing the dead Poise's framebuffers once no plane shows
them (Smithay cannot start beside them); closing GEM handles
by number (cannot reach the driver's contexts).

### Seat, VT switch and input

- `crates/poise-host/src/seat.rs`: the host opens only `/dev/dri/card*` and `/dev/input/event*`;
  `--allow-device` limits the cards, `--udev-seat` limits everything to one udev seat (vkms tests:
  `seat-vkms`, so card0 and the owner's input are never opened). A card stays open for the next
  Poise; input devices belong to one Poise and are closed through libseat when it ends, so the next
  one starts with fresh descriptors and no stale key events (held keys come back released).
- Poise opens devices through `drm::host_session::HostSession`, Smithay's `Session` over the
  control socket (`OpenDevice` → `DeviceOpened` with the descriptor), so libinput and the DRM code
  work as with libseat.
- **VT away**: libseat disables the seat; the host sends `Pause` and waits for `Paused` (at most
  1 s, at once when no Poise runs), then acknowledges. logind or seatd drop master on D and revoke
  the input files. **Back**: the host sends `Activate`; Poise takes master again, libinput reopens
  through the host, and the GPU-memory helper brings memory back as without the host.
- A Poise that ends while the session is away is restarted when it comes back; that is not counted
  as a failure. Ctrl+Alt+Fn in Poise asks the host (`SwitchVt`). With libseat's noop backend
  (vkms), `poise-host ctl session away|back` stands in for a VT switch.

### A kill on the screen

- A flip in flight completes in the kernel; its event waits on D. The next Poise reads and drops
  every event waiting on D before it creates its DRM device, so no stale flip is taken for its own.
- The first commit names every plane on its CRTC: the cursor plane with or without a buffer, and
  planes the dead Poise left there (overlays) are turned off in the same commit.
- Until then the old cursor image stays where it was.
- **No modeset**: a takeover creates the DRM device without turning outputs off; Smithay reads
  the kernel's mode as current, so the same mode gives a plain flip. Each output keeps the CRTC its
  connector already uses (a free one only for a new connector).
- **Screens the new Poise does not drive** (left off by a new config, or that it failed to enable)
  are switched off once its outputs are set up, so the last Poise's frame never stays on one,
  also under a lock. A changed mode (another config)
  sets it as usual. A `modesets` count per output is in the debug dump.
- **Screens that are off stay off**: power-off disables the CRTC fully, so the kernel cannot tell
  it from an unused one. The WM snapshot carries the connector names that are off
  (`outputs_off`, unplugged ones too); the next Poise takes those outputs over with power off, until
  `power on` (or input wakes them).

### Measured on vkms (`dev/run-vkms-hosted.sh`)

Release build, two vkms outputs, Alacritty twice and gnome-calculator, `kms-watch` sampling the
card every millisecond. Each run: 10 `kill -9`, 2 `ctl switch`, a VT switch (noop seat), a kill
with one output powered off, a kill with the lock pending and one while locked.

| | quiet machine | loaded machine |
|---|---|---|
| Freeze at a kill (old frame until the new Poise's first flip) | 147 to 342 ms, median ~180 | 0.4 to 2.2 s |
| Freeze at `ctl switch` | 11 to 15 ms | 33 to 75 ms |
| Modesets at a takeover | 0 | 0 |
| Dark moments outside the pending lock, the VT switch and power off | 0 | 0 |
| Apps and windows back | 3/3 and 3/3 at every step | same |

The freeze at a kill is mostly the new Poise starting (GPU init, fonts, the first frame); under
load even loading fonts took up to 250 ms. At the pending lock the planes went off 27 ms after the
kill and the next Poise drew the lock colour.

### Lock

- A Poise started while the lock was `Pending` or `Locked` starts locked (`Locked{owner: None}`):
  its first frame is a solid colour and never the desktop, drawn at once: a locked Poise holds no
  frames for `Settled`. On DRM
  `Locked` is reported only after the lock frame was presented, so a frozen frame of a locked
  session is the lock screen.
- **Ending while the lock is pending** (asked for, not yet shown): the frozen frame could show the
  desktop for the whole freeze, seconds with a fallback. The host takes every plane off with one
  atomic commit on D (`crates/poise-host/src/kms.rs`): no buffer, no drawing, no modeset; the CRTCs
  stay lit, and the next Poise draws the lock colour on them. No input reaches apps meanwhile.
- The host waits for the killed Poise to have ended first, so a flip it had already started cannot
  land after the commit. It blanks before giving the devices back when the session is just going
  away (a VT switch at that moment).
- **What can still be seen**: a driver that refuses a lit CRTC without a plane (amdgpu) gets its
  CRTCs switched off instead: dark too, and the next Poise sets the mode again. If both commits
  fail, the desktop of the frozen frame stays until the next Poise draws; the host logs it. If
  the host itself dies, the session ends, as a crash does today, and logind gives the VT back to
  the greeter.

## Phase 4: the login session

`poise-session` starts `poise-host --seat -- ~/.nix-profile/bin/poise --drm`. Proved by the
`login-session` and `login-fallback` VM checks (`nix/login-session-test.nix`): greetd, Home Manager's startup line,
session services, an app; upgrade, switch, back, kill, builds that crash or hang, log-out, sway
login, and every way in which the host can fail at a login.

### What a login session needs besides windows

- **The profile path.** The host looks up the command it was given again at a switch, so it must not
  be a store path. `poise-session` takes the first directory (its own, `PATH`, `~/.nix-profile/bin`)
  whose `poise` is the very build it belongs to, and the store path when there is none.
- **`SWAYSOCK` connections.** Home Manager's startup line for sway runs
  `swaymsg -mt subscribe '[]'` and stops `sway-session.target`, with the bar, idle manager, lock and
  polkit agent, when that returns; `exec` lines do not run again after a switch. So the host has
  the socket and relays (`crates/poise-host/src/ipc.rs`): Poise listens on `<SWAYSOCK>.poise`, each
  client gets a connection there, and at the next Poise the host subscribes again for it and
  sends `workspace`/`reload`, `output` and `mode` events, so that a bar reads the state anew.
  Requests that come while Poise is away wait. One that Poise took and did not answer is not
  repeated, as it may have ended Poise: that client is disconnected. `shutdown` is only sent when
  the session ends. The control protocol stays at version 2: a Poise or a host without the
  relay works with the other as before, without this.
- **The systemd session.** Poise stops its targets and clears the systemd environment at a log-out,
  and leaves both alone when the host stops it for the next one. After a crash, a dead host or a
  SIGTERM from the greeter `poise-session` does it.
- **Startup commands** run once per login. "Ready" now means that the first frame is out and they
  have been started, so a Poise that dies on its first frame is not taken for one that ran them.
- **`POISE_AI_SOCK`** is not relayed: its clients connect again.

### Never without a desktop

| What fails | What happens |
| --- | --- |
| The host cannot start (exit 2), or dies within 60 s of the login | `poise-session` starts plain `poise --drm` |
| No Poise runs well under the host: four crashes, or not ready in 30 s (exit 3) | the same |
| Poise crashes later | the host restarts it; after four crashes in a row, the build before; then the greeter |
| The new build of a switch crashes, hangs or is not ready in 20 s | the host goes back to the old one by itself |
| The new build does not run or rejects the config (`--check-config`) | `ctl switch` refuses; nothing stops |
| The config breaks during the session, then Poise crashes | the next Poise starts with the defaults; `reload` reads the file again |
| The host dies later | the greeter; Poise dies with the host, so the devices are free |

Opt-out: `touch ~/.config/poise/no-host` (or `POISE_HOST=0` in the environment) starts plain Poise
from the next login.

A new `poise-host` or `poise-session` needs a new login. The first upgrade to a package with this
phase does too, as the session before it has no host.

## Sources

- [Qt 6.6 compositor handoffs](https://blog.davidedmundson.co.uk/blog/qt6_wayland_robustness/)
- [GTK draft merge request](https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/4073), [winit issue](https://github.com/rust-windowing/winit/issues/3427)
- [wl-restart](https://github.com/Ferdi265/wl-restart), [wlx](https://github.com/ascent12/wlx)
- [Arcan crash recovery](https://arcan-fe.com/2017/12/24/crash-resilient-wayland-compositing/), [wprs](https://github.com/wayland-transpositor/wprs)
- [river](https://codeberg.org/river/river), [wl-proxy](https://github.com/mahkoh/wl-proxy)
