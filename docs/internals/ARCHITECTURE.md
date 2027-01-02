# Architecture

This is the way into Poise's code: what the parts are, how a key press becomes a picture, and which
file to open for a given change. It is written for somebody who wants to read or change Poise.

Poise is built on [Smithay](https://github.com/Smithay/smithay), which provides the Wayland
protocols, libinput and libseat. The part of it that Poise uses is a copy in
[`vendor/smithay`](../../vendor/smithay/UPSTREAM.md). The window tree, the scene graph, the renderers' frame and the
look are Poise's own code.

| Page | Covers |
| --- | --- |
| [Engine and shell](ENGINE_AND_SHELL.md) | The contracts between the parts, the event loop, motion, the overview |
| [Layout engine](LAYOUT_ENGINE.md) | Where windows go, how they get there, and how to write a layout |
| [Rendering](RENDERING.md) | The render graph, GLES and Vulkan, direct scanout, slow frames |
| [Performance](PERFORMANCE.md) | The benchmark, and the counters of a running session |
| [Testing](TESTING.md) | What to run when, and how to run Poise without a screen |

## The parts

```mermaid
flowchart LR
    apps[Apps] <--> engine
    engine["<b>Engine</b><br/>clients, screens, input, drawing"]
    subgraph shell [Shell]
        wm["<b>Window manager</b><br/>which window goes where"] --> look["<b>Look</b><br/>frames, shadows, motion"]
    end
    engine -- events --> wm
    wm -- plan --> engine
    look -- scene --> engine
    engine --> screen[Screens]
```

The **engine** handles what is mechanically true: clients and their buffers, screens, devices,
drawing, the lock. It has no concept of a workspace or a title bar. The **window manager** decides
which windows exist where and computes rectangles, and draws nothing. The **look** draws those
rectangles and decides how they move, and has no say in where they are. A **shell** joins a window
manager with its looks and adds key bindings, configuration and IPC.

In a login session a fourth part, [`poise-host`](#poise-host), sits between the apps and Poise and
keeps the apps alive when Poise is replaced.

All of it is compiled into the program. Poise has no plugins and runs no scripts inside itself, so the
interfaces between crates can change freely.

## The crates

```text
crates/
│  the engine
├── poise-math          geometry, matrices, springs, colours; depends on nothing
├── poise-types         ids, output settings, materials
├── poise-buffer        pixels in GPU memory: formats, buffers, the swapchain, fences, the open card; depends on no other crate here
├── poise-kms           what a screen shows as a value, and what the kernel is told for it
├── poise-devices       the session and its devices: who has the seat, which cards there are, and input as plain events
├── poise-wayland       the protocol objects of the apps and their state; tells its host what an app did
├── poise-scene         the scene graph: nodes, damage, motion, clones
├── poise-shell         contract 1: World, Event, Effect, Plan, trait Shell
├── poise-input         keymap matching, gestures, hit-testing through transforms
├── poise-render        the render graph, GLES, Vulkan, text
├── poise-backend       Smithay: screens, devices, protocols, lock, the loop
├── poise-wire          the Wayland wire format and protocol tables; depends on no other crate here
├── poise-host          keeps apps alive over a switch or a crash
│  the shell
├── poise-desktop       contract 2: Desktop, Frame, LookMetrics, trait Look
├── poise-wm            sway's tree, workspaces, rules, layouts, commands, undo
├── poise-look-edge     the look "edge"
├── poise-look-retro    the look "retro"
├── poise-config        the config file: sway's syntax and TOML
├── poise-ipc           sway's IPC messages
├── poise-ai            snapshots, tools, rights and the MCP server for agents
├── poise-presence      how an agent shows on a window
├── poise-shell-i3      joins all of these: bindings, overlays, IPC, AI
├── poise-shell-float   a small second shell, on contract 1 alone
│  programs
├── poise-compositor    the binary `poise`
├── poisectl            the binary `poisectl`
├── poise-portal        global shortcuts for apps over D-Bus, which Poise itself does not speak
│  tests
├── poise-golden        reads and compares pictures, for tests
├── poise-testkit       the glue between window manager and look, for tests
├── poise-tiny          a very small compositor of the engine's parts, in memory: it shows that they are parts
├── poise-harness       a whole Poise without a screen, and test clients
├── fussy               the binary `fussy`: acts as the apps that are hard to please, on any compositor
├── poise-wlcs          what the conformance suite WLCS loads to test a headless Poise
└── poise-bench         the benchmark

vendor/
└── smithay             the part of Smithay that Poise uses, with fixes; not Poise's own code
```

Engine crates never depend on shell crates, and a window manager never depends on a look. The
[rules](ENGINE_AND_SHELL.md#crates) are checked by a script.

Smithay stays in `poise-backend`, `poise-tiny`, the harness and the benchmark, and the graphics libraries in `poise-render`;
the same script checks who uses Smithay. `poise-wayland` uses it until it has the surfaces
and the seat itself ([#265](https://github.com/meros/poise/issues/265)). The copy is no member of the workspace, so
clippy and `cargo fmt` leave it as upstream has it. Its [UPSTREAM.md](../../vendor/smithay/UPSTREAM.md)
says which version it is, what was left out, and how to work on it. The logic crates
(`poise-math`, `poise-types`, `poise-scene`, `poise-wm`, `poise-input`, `poise-ipc`, `poise-config`,
`poise-ai`) use none of them, so they build in moments and their tests need no screen. Nor do those of
`poise-kms`, which talk to a fake card. A whole Poise can run on that card too:
`poise-backend/src/drm/stage.rs`, behind the feature `fake`.

## From a key to a picture

```mermaid
flowchart LR
    key[Key] --> tree[Window tree changes]
    tree --> ask[Apps are told their new sizes]
    ask --> wait{All have drawn,<br/>or 50 ms passed}
    wait --> goals[The look sets new goals]
    goals --> frame[Render graph, draw, KMS]
    frame -- until nothing moves --> frame
```

1. libinput reports a key. The engine offers it to the shell first, and the shell finds a binding.
2. The window manager changes its tree, and the shell asks the engine to redraw.
3. The engine takes the shell's plan and tells the windows their new sizes.
4. The windows draw. Once all of them have answered, or after 50 ms, the change applies as a whole
   ([the settle rule](ENGINE_AND_SHELL.md#the-settle-rule)).
5. The look compares the new desktop with the one it drew last and gives the scene's nodes new goals.
6. For each screen a render graph is made from the scene, covering only what changed.
7. GLES or Vulkan draws it, and KMS shows it at the next refresh.
8. Steps 6 and 7 repeat until nothing moves. Then Poise sleeps.

## Which file to open

The first line of every source file says what it is about. A file with parts has a folder of the same
name beside it, and the file explains what the parts share. Paths here start in `crates/`.

| To change | Open |
| --- | --- |
| How a config line is read | `poise-config/src/sway/directive.rs`; a binding: `poise-config/src/sway/binding.rs` |
| What a setting takes, and its range | `poise-types/src/setting.rs`; for input devices `poise-shell/src/input_settings.rs` |
| What a command is called | `poise-wm/src/command/parse.rs` |
| What a command does | `poise-wm/src/exec/`: a file for `move`, `focus`, `resize`, `layout`, `floating` and the rest |
| Where a new window goes | `poise-wm/src/placement.rs` and `poise-wm/src/state/windows.rs` |
| A layout | `poise-wm/src/layout/` ([how to add one](LAYOUT_ENGINE.md#to-add-a-layout)); sway's tree: `poise-wm/src/tree_layout.rs` |
| What a command asks of a layout, tree or flat | `poise-wm/src/arrangement.rs`; what moves tiles: `poise-wm/src/arrangement/change.rs` |
| Which key does what | `poise-shell-i3/src/bindings.rs` (decides), `poise-backend/src/keys.rs` (reads and forwards) |
| What a key means, and which modifiers are on | `poise-backend/src/keys/xkb.rs` (the only place that asks xkb) |
| The keyboard: what an app is told | `poise-wayland/src/seat/keyboard.rs`; in which order when the focus changes: `FOCUS_STEPS` there; which keys are down and who hears them come up: `held.rs` beside it; apps that type: `virtual_keyboard.rs` |
| Shortcuts that apps register | `poise-shell-i3/src/app_shortcuts/` (decides), `poise-wayland/src/global_shortcuts.rs` (the protocol), `poise-portal/src/dbus.rs` (speaks with the portal) |
| Apps that take the desktop's shortcuts | `poise-wayland/src/shortcuts_inhibit.rs` (who asks), `poise-backend/src/input_protocols/inhibitor.rs` (who has them) |
| What devices can report | `poise-types/src/input.rs` (the events), `poise-devices/src/libinput.rs` (from libinput), `poise-backend/src/take_input.rs` (where they go) |
| Input methods: who writes to whom | `poise-wayland/src/seat/writing.rs`; the two protocols: `text_input.rs` and `input_method.rs` beside it; where what they offer shows: `poise-backend/src/input_protocols/ime.rs` |
| Pens: what an app is told | `poise-wayland/src/seat/pen.rs`; what is down and what comes up first: `poise-wayland/src/seat/pen/grip.rs`; which window has the pen: `poise-backend/src/state/pen.rs` |
| How the cursor looks over an app | `poise-wayland/src/cursor_shape.rs` (what the app asks for), `poise-backend/src/state/seat.rs` (whether it may) |
| What the pointer holds, and what ends that | `poise-shell-i3/src/hold.rs`; who gets a press: `poise-shell-i3/src/pointer_events.rs` |
| Moving a window with the pointer | `poise-shell-i3/src/carry.rs`; where a tile lands: `poise-wm/src/tiled_drop.rs` |
| Swipes on the touchpad | `poise-shell-i3/src/gesture.rs` and `poise-shell-i3/src/swipe.rs` |
| How the workspaces are shown | `poise-shell-i3/src/stage.rs`; from a workspace to the screen and back: `poise-desktop/src/camera.rs` |
| The overview | `poise-shell-i3/src/overview.rs` (what it does), `poise-look-edge/src/overview.rs` (how it looks) |
| Rings, title bars, tabs, colours | `poise-look-edge/src/edge.rs` and `poise-look-edge/src/edge/` |
| How windows move | `poise-look-edge/src/reconciler.rs`; the motions: `poise-scene/src/motion.rs`, `poise-scene/src/frame.rs` (a window's geometry), `poise-math/src/motion.rs` (the formula) |
| When a new layout shows | `poise-backend/src/transaction.rs` (the settle rule) |
| A Wayland protocol | `poise-wayland/src/`, a file for each ([how to add one](#protocols-and-sockets)), and what Poise does with it: `poise-backend/src/clients.rs`. Those that have not moved yet: `poise-backend/src/protocols/`, or by subject in `poise-backend/src/state/` |
| What is copied, who may copy and who hears of it | `poise-wayland/src/selection/board.rs`, and a file for each protocol beside it |
| Drag and drop | `poise-wayland/src/selection/drag.rs` (what the apps hear), `poise-wayland/src/selection/choice.rs` (what becomes of a drop), `poise-backend/src/app_drag.rs` (the pointer), `poise-backend/src/dnd_icon.rs` (its picture) |
| A tab dragged out of a browser | The same, `poise-wayland/src/selection/toplevel_drag.rs` (which window goes along), `poise-wm/src/tiled_drag.rs` (the window in the hand) |
| What an app says of its window, and what it is told | `poise-wayland/src/shell/toplevel.rs`; what Poise does with it: `poise-backend/src/state/toplevels.rs`; what of it goes to the app, and when its answer counts: `poise-wayland/src/shell/configures.rs` |
| A bar, a wallpaper, a launcher | `poise-wayland/src/shell/layer.rs` (what its app wants), `poise-types/src/layer.rs` (where it goes), `poise-backend/src/state/layers.rs` (the rest) |
| Where a menu or a tooltip goes | `poise-wayland/src/shell/positioner.rs` (the rules of its app), `poise-backend/src/popups.rs` (what it has to fit in) |
| What is in a screenshot or a recording, and when | `poise-backend/src/capture.rs`; the protocols: `poise-wayland/src/capture/`; private windows: `poise-backend/src/privacy.rs` |
| The session lock: whether it is locked and who can open it, and what the screens show then | `poise-wayland/src/lock.rs`, `poise-backend/src/state/lock.rs` and `poise-backend/src/session_lock.rs` |
| Screens, modes and scale | `poise-backend/src/outputs.rs`; on real hardware: `poise-backend/src/drm/connectors.rs` |
| When a real screen draws, and how the frame gets there | `poise-backend/src/drm/frames.rs` says when, and `poise-backend/src/drm/scanout.rs` joins the three parts of a frame. Which picture goes on which plane: `poise-render/src/frame_plan.rs`. Drawing it: `poise-backend/src/drm/drawing.rs`. Showing it: `poise-kms/src/showing.rs`, with `screen.rs` beside it. Which buffers wait for which frame: `poise-kms/src/in_flight.rs` |
| Graphics cards, VT switches, input devices | `poise-backend/src/drm/mod.rs` names the file for each |
| What is drawn, and in which order | `poise-render/src/graph/emit.rs`; what is left out: `poise-render/src/graph/culling.rs` |
| How it is drawn | `poise-render/src/gles/` and `poise-render/src/vulkan/`; the shaders of both: `poise-render/src/shaders.rs` |
| The GL context, uploads and imports of GLES | `poise-render/src/gles/device.rs` |
| What both renderers can do | `poise-render/src/renderer.rs` (the interface); who draws, and what a renderer has of the apps' pictures: `poise-backend/src/renderer.rs` |
| An answer to `swaymsg` | `poise-ipc/src/server.rs`; its JSON: `poise-ipc/src/types.rs` |
| What agents can do | `poise-ai/src/protocol/dispatch/` and `poise-shell-i3/src/ai/` |
| Which windows were used last, and Alt+Tab | `poise-wm/src/recent.rs`, `poise-shell-i3/src/window_switcher.rs` and, for its row of pictures, `poise-shell-i3/src/window_row.rs` |
| Pins | `poise-wm/src/pins.rs` (which there are) and `poise-shell-i3/src/pins.rs` (what you see) |
| The live switch | `poise-host/src/host/poise.rs`, and [LIVE_SWITCH.md](LIVE_SWITCH.md) |
| A test with a whole Poise | `poise-harness/tests/`, and [TESTING.md](TESTING.md) |
| What an awkward app does | `fussy/src/cases/`, and [FUSSY.md](FUSSY.md) |

`dev/check-files.py` fails when a page names a source file that does not exist, or when a source file
lacks its first line.

## Window management

`poise-wm` holds sway's model: outputs, workspaces, a tree of split, tabbed and stacked containers,
floating windows, the scratchpad, marks, rules and focus history. Tests run the same commands through
a real sway and compare the trees; [SWAY_PARITY.md](../SWAY_PARITY.md) lists the deliberate
differences.

A workspace can use another layout in place of sway's tree. The tree then still records which windows
there are, so marks, criteria and IPC work the same in every layout
([LAYOUT_ENGINE.md](LAYOUT_ENGINE.md)).

`poise-wm/src/desktop/` turns this state into the `Desktop` that the look draws.

## The scene

`poise-scene` keeps one graph of nodes for all screens. A node has a rectangle, a transform, an opacity
and a clip with round corners. Something that moves has a goal and a remaining distance, which is
[a function of time](ENGINE_AND_SHELL.md#motion-and-velocity).

- Window buffers live in a store beside the graph, so several nodes can show the same window live
  without a copy and without the client noticing. The overview, picture in picture and windows in a
  panel all rely on this.
- A node keeps the last good picture of its window for the time when the client has none.
- The graph records which part of each screen changed, and only that part is drawn.

## Input

Whatever reads devices, libinput's reader, the nested window or a test, turns them into the same plain events.
From there on nobody asks where input came from.

A nested Poise opens its window with winit (`poise-backend/src/nested/`), and GLES draws in it. With Vulkan the
frames are drawn as for a screen, and GLES copies them into the window.

Hit-testing walks the scene as last drawn and maps the pointer back through each node's transform. A
window that is drawn small, moved or cloned therefore takes clicks exactly where the user sees it.

The pointer's buttons have one owner at a time, and one function ends whatever that owner holds
([who has the pointer](ENGINE_AND_SHELL.md#who-has-the-pointer)). When workspaces are shown somewhere
else, during a swipe or in the overview, the [stage](ENGINE_AND_SHELL.md#the-overview-and-swipes) takes
the input. The window tree changes only when the user picks something.

## Drawing

`poise-render` turns the scene into a graph of passes for each screen and frame. A fullscreen window
goes [straight to the screen](RENDERING.md#direct-scanout) where the hardware allows it. Everything
else is drawn in linear light, only where something changed, and encoded for the screen in a last pass.

Two renderers run the same graph from the same shader source: Vulkan 1.3, preferred on a real graphics
card, and GLES 3 everywhere else. The rest of Poise sees one interface, `Renderer`. Text is shaped with
`cosmic-text` and the system's fonts, with Inter built in as the last resort. More in
[RENDERING.md](RENDERING.md).

## Colour and HDR

Clients describe the colours of their content with `wp-color-management-v1`. Poise converts them into
the scene and encodes the scene for the screen. ICC profiles are not supported.

With `wp_color_representation_manager_v1` they say how their YUV is coded: BT.601, BT.709 or BT.2020, in
narrow or full range. A video without that is read as BT.709 in narrow range, or BT.2020 when its image description
has those primaries. More in [RENDERING.md](RENDERING.md#buffers-and-synchronisation).

**HDR10** is set per output with `output <name> hdr on|off` and is off by default. It needs a connector
with `HDR_OUTPUT_METADATA` and `BT2020_RGB`, an EDID that announces PQ and 10 bits, and a 10-bit
scanout format. Without all of them the output stays SDR. Peak, frame average, black level and
primaries come from the EDID.

- **One scene for both.** The scene is linear sRGB on every output, and only the last pass differs. For
  HDR it gives SDR light the gamma 2.2 of an SDR panel, applies the gamma-control ramp, and encodes to
  BT.2020 PQ. Captures use the SDR encoding.
- **SDR white** is set with `sdr_brightness <nits>|auto`. `auto` follows a backlight that counts in
  cd/m², whose maximum is the EDID's frame average, and otherwise uses 203. Poise then dims the picture
  itself, because a panel may ignore its backlight in HDR. `poise_hdr_dimming panel` over IPC leaves
  the dimming to the panel.
- **Night light** is a part of what a screen shows, like its mode: the ramp goes to the kernel with the next
  frame, or alone when the picture stays. An app always sees 256 steps or what the kernel says for its old
  call, as it keeps the first number over a live switch; Poise stretches its ramp to the card's table. The
  last Poise's ramp stays on the screen until the apps are back.
- **The signal is a part of what a screen shows**, like its mode (`poise-kms`, `Signal`). The first frame
  in HDR brings it along: mode, metadata, colour space, bits, ramp and picture are one commit, so no frame
  is shown with the wrong encoding. `drm/hdr.rs` only decides when.
- **Switching** is asked of the kernel with that very frame, so a screen that cannot do it never blinks.
  Then the screen is turned off, and the commit lights it again. `poise_hdr_switch direct` over IPC leaves
  out the dark moment, for a panel that does not need it. A refusal at the test, the commit or the first
  frame returns the output to SDR until the `hdr` setting changes.
- **After a sleep** (`drm/sleep.rs`: `CLOCK_BOOTTIME` ran ahead of `CLOCK_MONOTONIC`) or another session,
  nothing is taken as known, and the first frame sends everything. With HDR on, the screen shows SDR for a
  second and then switches, because one panel stayed black when HDR came first; not with `direct`.
- **Before its own VT switch** Poise turns a screen in HDR off and has its connector carry SDR. After a
  crash the connector stays in PQ until the next compositor sets it.

Which hardware this works on is in [HARDWARE.md](../HARDWARE.md). The switching is tested
on a fake card: `poise-harness/tests/hdr_on_card.rs`.

## Protocols and sockets

- **Wayland, in `poise-wayland`.** Protocols move there one after the other
  ([#265](https://github.com/meros/poise/issues/265)). There are `xdg-activation`, content type,
  fractional scale, idle inhibit, idle notify, presentation time, security context, the screens (`wl_output`,
  `xdg-output`, output management, output power, gamma control), capture (`wlr-screencopy`, `ext-image-copy-capture`), the
  list of windows (`ext-foreign-toplevel-list`), window control for bars (`wlr-foreign-toplevel-management`),
  panels (`wlr-layer-shell`), colours (colour management, colour representation), the alpha modifier,
  tearing control, blur and glass (`ext-background-effect` and the shapes for it), and the virtual pointer.
  Two are Poise's own: `poise_window_view_v1` lets a panel
  [show a window live](ENGINE_AND_SHELL.md#windows-in-a-panel), and `poise_global_shortcuts_v1` lets a portal
  register [shortcuts for apps](ENGINE_AND_SHELL.md#shortcuts-of-apps).

  ```text
  app ── request ──► Clients ── ClientEvent ──► the host (PoiseState, or the one of the tests)
  app ◄── event ──── Clients ◄── command ────── the host
  ```

  `Clients` has every protocol object and its state. The host (`ClientHost`) hears what an app did as a
  plain value, in the order of the requests, and answers with commands. A command sends no event to the
  host: it returns what the host has to know. So no handler runs inside another. A surface is a
  `SurfaceId` everywhere, which is never used again. What an app says of a surface, such as its colours, is
  one value (`Said`) that counts from the surface's commit on. The crate has no clock and no loop. The rules, and how
  to add a protocol, are at the top of `poise-wayland/src/lib.rs`. Its tests speak as an app with a
  `Clients` and a host that writes down what it hears; each takes a few milliseconds and starts no Poise.
- **Wayland, the rest.** The adapters are in `poise-backend/src/protocols/` and `poise-backend/src/state/`. A
  client from a sandbox (`wp-security-context-v1`) does not see the protocols for capture, injected
  input, window lists and the settings of the screens. `ext-workspace`, `xdg-foreign`, `fifo` and `commit-timing` are not
  implemented.
- **`SWAYSOCK`** speaks sway's IPC, so `swaymsg`, bars and scripts work.
- **`POISE_AI_SOCK`** is JSON-RPC for agents ([AI_AGENTS.md](../AI_AGENTS.md)). A program that connects
  without a token has all rights, so any program of the same user can use it.

## X11 through xwayland-satellite

X11 apps run through [`xwayland-satellite`](https://github.com/Supreeeme/xwayland-satellite), which
Poise starts on demand (`poise-backend/src/xwayland.rs`). Satellite is a rootless X11 window manager
and a Wayland client in one process. It runs `Xwayland`, manages its windows, and presents each to
Poise as an ordinary `xdg_toplevel`; menus, tooltips and override-redirect windows arrive as
`xdg_popup`, and an app's own notifications as layer surfaces. Poise itself never speaks X11.

### Why satellite

Smithay has an X11 window manager of its own, `X11Wm`. It needs a focus target that can also be an X11
window, on every path that handles input, focus and the lock, and it brings X11's clipboard and window
rules into the compositor. Satellite keeps all of that in another process.

| | Smithay's `X11Wm` | xwayland-satellite |
| --- | --- | --- |
| A bug in the X11 part | can take Poise down | satellite or Xwayland ends; it starts again with the next X11 app |
| Clipboard and primary selection | code in Poise | built in |
| Sharp text on dense screens | code in Poise | built in |
| Window types, parents, size hints | X11's full detail | translated to Wayland's |
| Extra program | none | `xwayland-satellite`, part of the Nix package |

The price is the X11 detail that Wayland cannot express: Poise does not see `instance`, `window_role`
or `_NET_WM_WINDOW_TYPE`. `poise-wm/src/placement.rs` accepts all of these hints, so another source for
them would not change the rules.

### Starting it

Under `poise-host` the host runs satellite, so that X11 apps survive a switch. Without a host, Poise
does it:

1. At startup Poise reserves the first free X display: `/tmp/.X<n>-lock` (taken over when the process
   that wrote it is dead), the socket `/tmp/.X11-unix/X<n>` and its abstract twin.
2. `DISPLAY=:<n>` is set for every command that Poise starts and, on a real screen, exported to systemd
   and D-Bus activation.
3. The first X11 connection wakes the loop, which starts satellite with the listening sockets. That
   same connection is then served.
4. If satellite exits, the next X11 client starts it again. After an exit within 10 seconds of its
   start, the wait before the next attempt doubles from 1 s up to 60 s, so a broken install cannot loop.

Satellite gets the same cleaned environment as every launched app
(`poise-host/src/child_env.rs`), because Xwayland crashes when it loads against Poise's own Mesa. It
needs `XDG_RUNTIME_DIR`; in a session without one it gets a private `0700` directory.

`xwayland disable` reserves nothing and removes `DISPLAY` from children. `xwayland force` starts
satellite with Poise. `poisectl poise_xwayland` reports the display and, without a host, whether
satellite runs. The binary comes from `$POISE_XWAYLAND_SATELLITE` or `PATH`.

### Which windows are X11

Poise recognises satellite by the process id of its Wayland connection. A private `WAYLAND_SOCKET`
connection would not work: satellite starts Xwayland before it connects, and Xwayland inherits the
socket and takes it.

Every toplevel of that client is reported as sway reports an X11 window: `shell: "xwayland"`,
`app_id: null` and `window_properties: {class, instance, title}`, with the class from `WM_CLASS`.
`[class="..."]` matches X11 windows by class, `[shell="xwayland"]` matches all of them, and
`[app_id=...]` matches Wayland windows only.

### Placement

`poise_wm::placement::initial_placement` decides on the first commit of every toplevel, Wayland or X11:

| X11 hint | Through satellite | Placement |
| --- | --- | --- |
| Override-redirect, or a window type for a menu, tooltip, combo box, drag icon or notification | `xdg_popup` | Above the windows at its own position, never in the tree |
| The same with a type that takes no focus and no `WM_TRANSIENT_FOR`, while its app is not in use | a layer surface (`overlay`) | Where the app put it on the output, without the keyboard |
| `WM_TRANSIENT_FOR`, untyped transients, `_NET_WM_WINDOW_TYPE_DIALOG` | a parent | Floating |
| `WM_NORMAL_HINTS` with minimum equal to maximum | minimum and maximum size | Floating, centred at that size |
| Anything else | | Tiled |

The layer surface is for what an app shows by itself (`nix/patches/xwayland-satellite-unowned-on-a-layer.patch`).
An `xdg_popup` needs a parent, and the window in use may have nothing to do with a notification, or be on a
hidden workspace. "In use" means that the pointer or the keyboard is on a window of the same process. For a
menu or a tooltip any X11 window will do, because an input method draws them for other apps. While its app
is in use, a notification is a popup too: apps give menus the same type and place them by their own window.

`for_window` rules run afterwards and can override the result. Popups, Wayland and X11 alike, are placed
by `poise-backend/src/popups.rs`: kept inside the parent's output, drawn above windows and the `top`
layer, and closed by a click outside when they hold a grab.

Wayland does not tell a client where its window is, so X11 clients see every toplevel at the origin of
its output. Menus that a toolkit places relative to its own window land correctly. An app that positions
windows at absolute root coordinates, or reads the position of another app's window, sees these
coordinates and not Poise's layout.

### HiDPI

Satellite gives the X server one global scale, the smallest output scale in use. X11 clients render at
that many pixels per logical pixel, and Poise scales the result through `wp_viewporter`. Satellite also
publishes the matching `Xft/DPI` and `Gdk/WindowScalingFactor` over XSETTINGS, unless another XSETTINGS
manager runs.

An X11 app loads the pointer theme by itself, in `XCURSOR_SIZE` pixels, which is too small on a dense
screen. X11 has no scale to tell it, and not every toolkit names its pointer. So Poise reads all pictures of
the installed themes when the first X11 pointer shows (`poise-backend/src/xcursor/pictures.rs`, on a thread
of its own). A pointer that is exactly one of them is drawn from the theme, in the size of Poise's own
(`state/x11_pointer.rs`). Any other picture is the app's own and keeps its pixels.

GTK and Qt apps are sharp at integer scales. With screens of different density, text is sized for the
least dense one. An app that ignores the scale would be tiny, so satellite can give a single window scale 1
(`nix/patches/xwayland-satellite-apps-that-ignore-scale.patch`), and Poise enlarges it like any Wayland window
of scale 1. The size, the pointer, touch and popups follow; relative motion is passed on as it is.

- **Which apps:** those that have loaded Wine's X11 driver and whose prefix says 96 dpi, the default. Wine
  and Proton read neither XSETTINGS nor `Xft.dpi`, only `LogPixels` in the prefix. Satellite reads
  `/proc/<pid>/maps` and the registry files, once per process and for at most 100 ms. What it cannot read
  counts as an app that knows the scale. `POISE_X11_ENLARGE` in the app's environment decides before all
  this.
- **Which windows keep their pixels:** a fullscreen one, so that a game draws every pixel of the screen, and
  one that would not fit on any screen when enlarged. A popup or dialog of a normal window has the scale of
  its parent.
- **Pointers:** `state/x11_pointer.rs` compares the buffer of the window with its size on screen, and draws
  the app's own pointer as much larger, with its hot spot.

## poise-host

In a login session this small process owns the apps' connections, the sockets and the screens, so Poise
can be replaced or restarted under running apps. It has no graphics code and few dependencies, because
it must outlive every Poise. [Live switch, inside](LIVE_SWITCH.md) describes it. Without a host, Poise runs
like any other compositor.

## Building fast

- `mold` links, and debug information stays in separate files (`.cargo/config.toml`,
  `[profile.dev]`).
- Dependencies are optimised in debug builds too, so a debug Poise is usable.
- Heavy dependencies stay in `poise-backend` and `poise-render`.
- Nix builds the dependencies once with `crane`, and the checks share them.
