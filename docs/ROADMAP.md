# Roadmap

What is being worked on, what comes next, and what is parked. What Poise does today is in the
[README](../README.md); what landed when is in [HISTORY.md](HISTORY.md).

Update this page when a branch lands. Move finished work out; do not let the page grow.

## Now: version 0.9

What is ready goes to `main` in groups, each after one run of all checks.

| Group | What is in it | State |
| --- | --- | --- |
| I (`train/i`) | Window motion stops at its last invisible half pixel; a wake from dark screens brings back only what it draws; a still frame keeps its Vulkan target; dev scripts put back the screen settings they found; a drag check on the virtual card that a busy machine does not fail | Landed, `7d8974b3` |
| J (`train/j`) | The look `fx` goes away; `edge` and `retro` stay; the baseline is recorded in `edge`; a window without a shadow casts none | Landed, `da40876f` |
| K (`train/k`) | The AI features shrink to a core: read the desktop, run commands, take pictures, type, approvals. A token gives only the rights it names. Settings without effect say so. Code and scripts that nothing uses go away. These pages, and the [release notes](RELEASE_NOTES.md) | Landed, `30392ef3` |
| L (`train/l`) | Drag a tiled window with the mouse ([how](TILED_DRAG.md)); touchscreen and pen; the keyboard is back in the right window after an unlock; less graphics memory with Vulkan; a faster wallpaper and background; an old login's services stop before Poise starts; the test on giving back graphics memory is repaired; rings and titles follow when a panel turns light or dark; apps hear their size and scale before the next frame | Landed, `8f83a1d0` |
| M (`train/m`) | A switch reads the new Poise into memory first, so a busy disk does not lengthen it; `poise-host` lets go of a graphics card that is unplugged; Vulkan's small allocations hold no large blocks, which puts its graphics memory below that of GLES; the benchmark reads the time to an opened window right; tests share their helpers | Landed, `580fa027` |
| N (`train/n`) | Vulkan is the default, with GLES where it cannot draw and a file that chooses GLES; a live switch with a pen or a finger down no longer crashes GTK 4 programs; Waybar and swayr work, as Poise answers in sway's exact words; `transform 90` and `270` turn as in sway; a login without 3D graphics shows a picture; the log says what a slow frame waited for | Landed, `931bb3e6` |

Version 0.9.0 is `4d19ebd7`. After it:

| Group | What is in it | State |
| --- | --- | --- |
| O (`train/o`) | A mouse that moves during a fade, and a focus ring that started a frame late, cost no extra pass; Vulkan keeps its small memory for the next allocation, so a resize makes 300 kernel objects instead of 3203; the lock screen stays when Poise crashes after a scale change; apps with explicit sync whose picture has grown survive a switch | Landed, `3cb0a749` |
| O2 (`train/o2`) | Pinned windows and Super+Tab show the window itself, live; a mark on the focus ring shows where the next window opens, when asked, with a shader of its own | Landed, `d0e07864` |
| P (`train/p`) | A drag step and a workspace switch take a fraction of the work: the scene patches the paint order where windows changed, the render graph is kept between frames and patched there, also over x-ray tiles ([how](history/efficiency.md#the-drag-shortcut-paint-order-and-damage-diff-patched-perfdrag-shortcut)); a ring that fades out of sight costs nothing; damage follows what is drawn in another order | Landed, `3112e3ea` |
| Settings of `edge` | sway's gaps, borders and `opacity`, SwayFX's effects and dimming, and `poise_edge`; all of them commands too, with warnings that name the range ([how](SETTINGS.md#the-look-edge)) | Landed |
| Monitors (`fix/monitor-identity-and-modes`) | Workspaces follow the monitor to another connector; another monitor on a connector that stayed connected is read again; a lower mode when the best one is refused ([how](HARDWARE.md#screens)) | Landed |
| Focus on request (`feat/focus-on-request`) | An app comes forward only when a click, key, touch or pen action stands behind it, and is marked urgent otherwise; an app opens on the workspace where it was started ([how](SWAY_PARITY.md#who-comes-forward-and-where-apps-open)) | Landed |
| Private windows (`feat/private-windows`) | A rule keeps a window out of screen sharing ([how](PRIVATE_WINDOWS.md)) | Pull request |

Work now lands as pull requests. The latest: **Step back**, an overview of all workspaces as small live
pictures ([design](STEP_BACK.md)). All eight steps are done: it can be used, and its small pictures are
clear and cheap. Windows are dragged in it to any workspace and screen, and to an empty
place that makes a new one. Typing finds a window. The wallpaper stays put, and only the windows shrink.

## Next

1. **Use Vulkan for some normal days,** with sleep, lock and replug, and find why a frame after an
   unlock can take up to 0.9 s: see [VULKAN.md](VULKAN.md#why-vulkan-is-the-default).
2. **Check on the real screen what no test can see:** variable refresh rate under a fullscreen
   window, a return after a long suspend, and the dock: a monitor that comes back under another
   connector name, one swapped during sleep, and a mode that the dock has no bandwidth for.

After 0.9:

- **Keep sway's protocol to what sway has.** The commands for looking inside Poise
  (`poise_debug_dump`, `poise_inspect_*`) move out of it. What does nothing gives an error, and
  Poise's own commands get the prefix `poise_`: see the [two rules](SWAY_PARITY.md#two-rules).
- **Layouts that you describe in the settings.** An idea, not decided.

## Known problems

| Problem | What is known |
| --- | --- |
| HDR gives a black picture on one laptop's built-in screen | See [HARDWARE.md](HARDWARE.md#hdr). Off by default |
| A graphics reset is not repaired with the GLES renderer | Vulkan, the default, starts itself again |
| After a crash or a switch, a screen recording has to be started again | By design: see [LIVE_SWITCH.md](LIVE_SWITCH.md) |

## Parked

- **HDR** on screens where it stays black. [HARDWARE.md](HARDWARE.md#hdr) says what to try next.
- **More than one graphics card.** Poise uses the first and ignores the others.
- **Protocols that are missing:** `ext-workspace`, `xdg-foreign`, `fifo`, `commit-timing`,
  `ext-background-effect`.
- **Zoom and screen readers.** Nothing is built.
- **Colour profiles (ICC).**
- **Speed work, stopped on 25 Dec 2026 because the speed is good enough now.** The goals of 10 times
  less CPU and 5 times less memory than 0.8 are not reached. A workspace switch with 40 windows
  takes about 1.9 times the instructions of 0.8 (7.26 M against 3.84 M, measured with group P),
  mostly for the ring's fade. Memory against 0.8 is not measured. Three steps are parked:
  - **A WM revision counter** (kept outside this repository, on top of group P). The desktop cache
    and the window styles skip their deep comparison when the WM has not changed. Debug builds still
    compare and fail when a change has no new revision. By a count of its calls it saves about 4 to
    8 % of a commit, a drag step or a fade frame. It is written and its tests pass, but it is not
    merged.
  - **Client commits and pointer frames reuse the kept render graph.** A commit would patch only its
    damage, and a frame that moves only the ring would patch the ring. Not started.
  - **Fewer allocations when the render graph is compiled in full** (kept outside this repository).
    Such a frame allocates more since graphs are kept: per event against v0.9, a drag with one
    window 35 → 45, a client commit at 10 windows 94 → 106 and at 40 202 → 226. With the branch: 30,
    98 and 210. Instructions are not worse. Written and tested, not merged.

## Missing, on purpose

Left out of 0.9 so that it gets finished. What people miss most comes first afterwards.

| Missing | Why |
| --- | --- |
| Apps are not told a whole-number scale (`preferred_buffer_scale`) | An app opened with it could lose its windows when `poise-host` goes back to an older Poise. The host has to change first |
| Settings and commands that are read and do nothing | Marked in [SETTINGS.md](SETTINGS.md), so that a config from sway still loads |
| Some answers and events of sway: a change of the keyboard layout (Waybar shows the old one), a new workspace, and fields in the lists | Listed with the programs that were checked, in [SWAY_PARITY.md](SWAY_PARITY.md#programs-for-sway) |
| `bar` and swaybar | Not built. Waybar works |
| Buttons, rings and strips on drawing tablets | Not built |
| Drag and drop with a finger | Not built |
| Gestures on a touchscreen, for the overview and the workspaces | Not built |
| A keyboard on the screen | Not built |
| Moving a window by the app's own title bar with a finger or a pen | Not built |

## Before something lands

`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo nextest run --workspace` and `nix flake check`. See
[TESTING_AND_HARNESS.md](TESTING_AND_HARNESS.md).
