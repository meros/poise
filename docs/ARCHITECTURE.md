# Architecture

Poise is a Wayland compositor in Rust, built on [Smithay](https://github.com/Smithay/smithay).
Smithay gives it the protocols, KMS, libinput and libseat. The window tree, the scene, the
renderer's frame and the look are Poise's own.

This page says which part does what. The contracts between the parts are in
[ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md), and the principles behind layouts, input and motion in
[PUT_PLACE_FOLLOW.md](PUT_PLACE_FOLLOW.md).

- [The crates](#the-crates)
- [Which file to open](#which-file-to-open)
- [From a key to a picture](#from-a-key-to-a-picture)
- [Window management](#window-management)
- [The scene](#the-scene)
- [Input](#input)
- [Drawing](#drawing)
- [Colour and HDR](#colour-and-hdr)
- [Protocols and sockets](#protocols-and-sockets)
- [X11 apps: xwayland-satellite](#x11-apps-xwayland-satellite)
- [poise-host](#poise-host)
- [Building fast](#building-fast)

## The crates

```text
crates/
│  the engine
├── poise-math          geometry, matrices, springs, colours; depends on nothing
├── poise-types         ids, output settings, materials
├── poise-scene         the scene graph: nodes, damage, motion, clones
├── poise-shell         contract 1: World, Event, Effect, Plan, trait Shell
├── poise-input         keymap matching, gestures, hit-testing through transforms
├── poise-render        the render graph, GLES, Vulkan, text
├── poise-backend       Smithay: screens, devices, protocols, lock, the loop
├── poise-host          the process that keeps apps alive over a switch or a crash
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
│  tests
├── poise-testkit       the glue between WM and look, for tests
├── poise-harness       a whole Poise without a screen, and test clients
└── poise-bench         the benchmark
```

The crates above `poise-desktop` know nothing of those below. `poise-math`, `poise-types`,
`poise-scene`, `poise-wm`, `poise-input`, `poise-ipc`, `poise-config` and `poise-ai` use no Smithay,
no Wayland and no graphics library, so they build in moments and their tests need no screen.

## Which file to open

The first line of every file says what it is about. A file with parts has a folder of the same name
beside it: the file says what the parts share. Paths here start in `crates/`.

| To change | Open |
| --- | --- |
| How a config line is read | `poise-config/src/sway/directive.rs`; a binding: `poise-config/src/sway/binding.rs` |
| What a setting takes, and its range | `poise-types/src/setting.rs`; for input devices `poise-shell/src/input_settings.rs` |
| What a command is called | `poise-wm/src/command/parse.rs` |
| What a command does | `poise-wm/src/exec/`: a file for `move`, `focus`, `resize`, `layout`, `floating` and the rest |
| Where a new window goes | `poise-wm/src/placement.rs` and `poise-wm/src/state/windows.rs` |
| A layout | `poise-wm/src/layout/`, and [LAYOUTS.md](LAYOUTS.md); sway's tree: `poise-wm/src/tree_layout.rs` |
| What a command asks of a layout, tree or not | `poise-wm/src/arrangement.rs`; what moves tiles: `poise-wm/src/arrangement/change.rs` |
| Which key does what | `poise-shell-i3/src/bindings.rs` (decides), `poise-backend/src/keys.rs` (reads and forwards) |
| What the pointer holds, and what ends that | `poise-shell-i3/src/hold.rs`; whose a press is: `poise-shell-i3/src/pointer_events.rs` |
| Moving a window with the pointer | `poise-shell-i3/src/carry.rs`; where a tile lands: `poise-wm/src/tiled_drop.rs` |
| Swipes on the touchpad | `poise-shell-i3/src/gesture.rs` and `poise-shell-i3/src/swipe.rs` |
| How the workspaces are shown | `poise-shell-i3/src/stage.rs`; from a workspace to the screen and back: `poise-desktop/src/camera.rs` |
| The overview | `poise-shell-i3/src/overview.rs` (what it does), `poise-look-edge/src/overview.rs` (how it looks) |
| Rings, title bars, tabs, colours | `poise-look-edge/src/edge.rs` and `poise-look-edge/src/edge/` |
| How windows move | `poise-look-edge/src/reconciler.rs`; the motions: `poise-scene/src/motion.rs`, `frame.rs` (a window's geometry), `poise-math/src/motion.rs` (the formula) |
| When a new layout shows | `poise-backend/src/transaction.rs` (the settle rule) |
| A Wayland protocol | `poise-backend/src/protocols/`, or by subject in `poise-backend/src/state/` |
| The session lock | `poise-backend/src/state/lock.rs` and `poise-backend/src/session_lock.rs` |
| Screens, modes and scale | `poise-backend/src/outputs.rs`; on real hardware: `poise-backend/src/drm/connectors.rs` |
| When a real screen draws, and how the frame gets there | `poise-backend/src/drm/frames.rs`, then `poise-backend/src/drm/scanout.rs` |
| Graphics cards, VT switches, input devices | `poise-backend/src/drm/mod.rs` says which file |
| What is drawn, and in which order | `poise-render/src/graph/emit.rs`; what is left out: `poise-render/src/graph/culling.rs` |
| How it is drawn | `poise-render/src/gles/` and `poise-render/src/vulkan/`; the shaders of both: `poise-render/src/shaders.rs` |
| An answer to `swaymsg` | `poise-ipc/src/server.rs`; its JSON: `poise-ipc/src/types.rs` |
| What agents can do | `poise-ai/src/protocol/dispatch/` and `poise-shell-i3/src/ai/` |
| Pins | `poise-wm/src/pins.rs` (which there are), `poise-shell-i3/src/pins.rs` (what you see), and [PINS.md](PINS.md) |
| The live switch | `poise-host/src/host/poise.rs`, and [LIVE_SWITCH.md](LIVE_SWITCH.md) |
| A test with a whole Poise | `poise-harness/tests/`, and [TESTING_AND_HARNESS.md](TESTING_AND_HARNESS.md) |

`dev/check-files.py` fails when a page here names a file that is gone, or a file has no first line.

## From a key to a picture

1. libinput reports a key. The engine asks the shell first, and the shell finds a binding.
2. The WM changes its tree. The shell asks the engine to redraw.
3. The engine takes the shell's plan, and tells the windows their new sizes.
4. The windows draw. When all have answered, or after 50 ms, the change applies ([the settle
   rule](ENGINE_AND_SHELL.md#the-settle-rule)).
5. The look compares the WM's new desktop with what it drew last, and gives the scene's nodes new
   goals.
6. The render graph is made from the scene, for each screen and only for what changed.
7. GLES or Vulkan draws it, and KMS shows it at the next refresh.
8. Steps 6 and 7 go on until nothing moves. Then Poise sleeps.

## Window management

`poise-wm` holds sway's model: outputs, workspaces, a tree of split, tabbed and stacked containers,
floating windows, the scratchpad, marks, rules and focus history. It is compared with a real sway in
tests: see [SWAY_PARITY.md](SWAY_PARITY.md). Each workspace may use another layout: see
[LAYOUTS.md](LAYOUTS.md). `src/desktop/` turns the state into the `Desktop` that the look draws.

## The scene

`poise-scene` keeps one graph of nodes for all screens. Each node has a rect, a transform, an
opacity and a clip with round corners. What moves has a goal and the rest of the way to it, a formula of
the scene's clock: see [Motion and velocity](ENGINE_AND_SHELL.md#motion-and-velocity).

- A window's buffers live in a store beside the graph. Several nodes can show the same window
  without a copy, and the client does not notice.
- A node keeps the last good picture of its window, for the time when the client has none.
- The graph says which part of each screen changed, and only that is drawn.

## Input

Hit-testing walks the scene as last drawn and turns the pointer's place back through each node's
transform. So a window that is drawn small, moved or cloned takes clicks where it is seen.

The stage (`poise-shell-i3/src/stage.rs`) shows the workspaces in other places, for a swipe or the
overview. The rest of the shell asks it one thing, whether this is the desktop, and hands it the input
when it is not. The window tree changes only when the user picks something.

The buttons of the pointer have one owner at a time, and one function ends what it holds
([who has the pointer](ENGINE_AND_SHELL.md#who-has-the-pointer)).

## Drawing

`poise-render` makes a graph of passes for each screen and frame:

1. **Direct scanout.** A window that covers the screen, is opaque and has nothing above it goes to
   the screen without being drawn. The pointer has a plane of its own. More planes for single
   windows exist in the code and are used where the driver accepts them. More:
   [DIRECT_SCANOUT.md](DIRECT_SCANOUT.md).
2. **Damage.** What changed grows by the reach of a blur over it. Nothing else is drawn. Windows
   hidden behind opaque ones are left out.
3. **Blur, glass and shadows** are drawn into targets that are made when needed, and freed after 10
   seconds without use. The blur of a still wallpaper is kept.
4. **The scene** is drawn in linear light: sRGB with 8 bits, and half floats while HDR or wide-gamut
   content is on the screen and for 10 seconds after. See-through client content is blended in sRGB,
   as clients expect.
5. **The last pass** encodes for the screen and applies the night light.

There are two renderers for the same graph. **Vulkan 1.3** is what `auto` means where a real
graphics card can do it. **GLES 3** draws elsewhere, after it failed twice within a minute, and when
it is asked for: see [VULKAN.md](VULKAN.md). Text is shaped with `cosmic-text` and the system's
fonts; Inter is built in as the last resort.

On a computer without a graphics driver Poise draws with Mesa's llvmpipe, on two threads (not with
`--headless` and `--offscreen`).

## Colour and HDR

Clients can say which colours their content has (`wp-color-management-v1`). Poise converts it into
the scene and encodes for the screen. There are no ICC profiles.

**HDR10 outputs** (`output <name> hdr on|off`; unset: off, `HDR_BY_DEFAULT` in `outputs.rs`). What
is known of it on real screens: [HARDWARE.md](HARDWARE.md#hdr). `on` needs a connector with `HDR_OUTPUT_METADATA` and
`BT2020_RGB`, an EDID that says PQ and 10 bits, and a 10-bit scanout format; else the output stays
SDR. Peak, frame average, black and primaries come from the EDID.

- *Same scene as on an SDR output*: the scene is linear sRGB, and only the last pass differs. It
  gives SDR light the gamma 2.2 of an SDR panel, applies the gamma-control ramp, and encodes to
  BT.2020 PQ. The scene target is `RGBA16F` only while HDR or wide-gamut content is shown and for 10
  s after it (`RenderGraph::needs_float_scene`, `scene_format_for`). Captures use the SDR encoding.
- *SDR white*: `sdr_brightness <nits>|auto`. `auto` follows a backlight that counts in cd/m² (its
  maximum is the EDID's frame average), else 203. Poise dims the picture itself then: the one
  panel tried ignores its backlight in HDR. `poise_hdr_dimming panel` over IPC is for one that does not.
- *Switching*: the connector is switched only while its CRTC is dark, after a test commit, so no
  frame is shown with the wrong encoding. A refusal at the test, the switch or the first frame goes
  back to SDR and stands until the `hdr` setting changes. Poise's own VT switch turns HDR off first.
  After a crash the connector keeps PQ until the next compositor sets it.
- *Check*: `dev/run-vkms-hdr.sh`. vkms has no HDR, so `POISE_TEST_HDR` pretends it and refuses it at
  one step.

## Protocols and sockets

- **Wayland.** The adapters are in `crates/poise-backend/src/`. A client from a sandbox
  (`wp-security-context-v1`) does not see the protocols for capture, injected input and window
  lists. Not built: `ext-workspace`, `xdg-foreign`, `fifo`, `commit-timing`,
  `ext-background-effect`. Poise's own is `poise_window_view_v1`: a panel shows a window live, and
  Poise draws it ([ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md#windows-in-a-panel)).
- **`SWAYSOCK`** speaks sway's IPC, so `swaymsg`, bars and scripts work.
- **`POISE_AI_SOCK`** is JSON-RPC for agents: see [AI_NATIVE_GUIDE.md](AI_NATIVE_GUIDE.md). A
  program that connects without a token has all rights, so any program of the same user can use it.

There are no plugins and no scripts inside Poise.

## X11 apps: xwayland-satellite

X11 apps (Steam, older Electron builds, Java/Wine tools) run through
[`xwayland-satellite`](https://github.com/Supreeeme/xwayland-satellite), which Poise starts on
demand (`crates/poise-backend/src/xwayland.rs`). Satellite is a rootless X11 window manager and
Wayland client in one process: it runs `Xwayland`, manages its windows, and shows each one to Poise
as an ordinary `xdg_toplevel` (menus, tooltips and override-redirect windows as `xdg_popup`). Poise
never speaks X11 itself.

**Why not Smithay's own `X11Wm`?** It needs a focus target that can also be an X11 window, through
every path that handles input, focus and the lock, and it would bring X11's clipboard and window
rules into Poise. Satellite keeps all of that in another process:

| | Smithay `X11Wm` | xwayland-satellite (chosen) |
| --- | --- | --- |
| A bug in the X11 part | can take Poise down | satellite or Xwayland ends; Poise starts it again at the next X11 app |
| Clipboard and primary selection | code in Poise | built in |
| Sharp text on dense screens | code in Poise | built in (see below) |
| Window types, parents, size hints | all of X11's detail | translated to Wayland's (see below) |
| Extra program | none | `xwayland-satellite`, in the Nix package |

The price is the X11 detail that does not survive: Poise cannot see `instance`, `window_role` and
`_NET_WM_WINDOW_TYPE`. `poise-wm/src/placement.rs` still takes all hints, so another source would
change only where they come from.

**Lazy start.** Under `poise-host`, as in the login session, the host does this part, so that X11
apps live through a switch; `poise_xwayland` then tells only the display. Without a host, at startup
Poise reserves the first free X display: `/tmp/.X<n>-lock` (taken over when its owner pid is dead),
the `/tmp/.X11-unix/X<n>` socket and its abstract twin. `DISPLAY=:<n>` is set for every spawned
command (`exec`, `exec_always`, bindings) and, on bare metal, exported to systemd and D-Bus
activation with the other session variables (`start_systemd_session`). Nothing else runs: the first
X11 connection wakes a calloop source, which starts
`xwayland-satellite :<n> -listenfd <unix> -listenfd <abstract>` with the listening sockets
inherited, so satellite (and the Xwayland it launches) accepts that same connection. If satellite
exits, the sources are re-armed and the next X11 client starts it again; if it exits within 10 s of
starting, re-arming backs off (1 s doubling to 60 s) so a broken install cannot crash-loop.
Satellite needs `XDG_RUNTIME_DIR`; when the session has none (CI sandboxes), Poise gives it a
private `0700` directory. Satellite gets the same sanitized environment as every launched app
(`crates/poise-host/src/child_env.rs`): Xwayland loaded against Poise's Mesa build segfaults at
startup. `xwayland disable` (Sway syntax, also `xwayland = "disable"` in TOML) reserves nothing and
removes `DISPLAY` from children; `xwayland force` starts satellite at startup.
`poisectl`/`swaymsg poise_xwayland` reports the display and whether satellite runs. The binary is
taken from `$POISE_XWAYLAND_SATELLITE` or `PATH`; the Nix package wraps `xwayland-satellite` and
`Xwayland` onto `PATH`.

**Which windows are X11.** Poise recognises satellite by the peer pid of its Wayland connection (the
process Poise spawned). A private `WAYLAND_SOCKET` connection does not work: satellite starts
Xwayland before it connects itself, and Xwayland inherits and steals it. Every toplevel of that
client gets `shell: "xwayland"` in the tree. Its `app_id` is the X11 `WM_CLASS` class, which Poise
reports as Sway does: `app_id: null`, `window_properties: {class, instance, title}`, and matches
with `[class="..."]` criteria and `for_window [class="..."]` rules (`[app_id=...]` matches Wayland
windows only; `[shell="xwayland"]` matches all X11 windows).

**Placement.** `poise_wm::placement::initial_placement` decides on the first commit of every
toplevel, Wayland or X11:

| Hint (X11 source -> what Poise sees through satellite) | Placement |
| --- | --- |
| override-redirect; `_NET_WM_WINDOW_TYPE` menu, dropdown, popup menu, tooltip, combo, DnD, notification -> `xdg_popup` | unmanaged: drawn above windows at its own position, never in the tree |
| `WM_TRANSIENT_FOR`, untyped transients, `_NET_WM_WINDOW_TYPE_DIALOG` -> `xdg_toplevel.set_parent` | floating |
| `WM_NORMAL_HINTS` min == max -> `xdg_toplevel` min/max size | floating, centred at that size |
| everything else | tiled |

`for_window` rules run afterwards and can override the result. `xdg_popup`s (Wayland and X11 alike)
are placed by `crates/poise-backend/src/popups.rs`: positioner geometry unconstrained against the
parent's output, a scene node above windows and the `top` layer, and dismissal of grabbing popups on
a click outside them.

**X11 coordinates.** Wayland never tells a client where its window is, so to X11 clients every
toplevel sits at its output's origin. Menus that toolkits place relative to their own window land
correctly; an X11 app that positions windows at absolute root coordinates, or reads the position of
another app's window, sees these coordinates and not Poise's layout.

**HiDPI policy.** Poise does not scale X11 windows itself. Satellite gives the X server one global
scale: it picks the scale of the *smallest* output scale in use, renders X11 clients at that many
physical pixels per logical pixel and has Poise scale the buffers through `wp_viewporter`, and
publishes the matching `Xft/DPI` / `Gdk/WindowScalingFactor` through its XSETTINGS manager (it steps
aside if another XSETTINGS manager runs). GTK and Qt X11 apps come out sharp at integer scales; on
mixed-DPI setups text is sized for the lowest-DPI output, and apps that ignore XSETTINGS (Wine, some
Java) need per-app settings (`GDK_SCALE`, `QT_SCALE_FACTOR`, Wine's DPI setting).

## poise-host

In a login session a small process, `poise-host`, stands between the apps and Poise. It keeps the
apps' connections, the sockets and the screens, so that Poise can be replaced or start again. See
[LIVE_SWITCH.md](LIVE_SWITCH.md). Without it, Poise runs as any compositor.

## Building fast

- `mold` links, and debug information stays in its own files (`.cargo/config.toml`,
  `[profile.dev]`).
- Dependencies are optimised also in a debug build, so a debug Poise is usable.
- Heavy dependencies stay in `poise-backend` and `poise-render`.
- Nix builds the dependencies once (`crane`), and the checks share them.
