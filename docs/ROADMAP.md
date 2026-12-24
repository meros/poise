# Roadmap

What is being worked on, what comes next, and what is parked. What Poise does today is in the
[README](../README.md); what landed when is in [HISTORY.md](HISTORY.md).

Update this page when a branch lands. Move finished work out; do not let the page grow.

## Now: version 0.9

| Work | Branch |
| --- | --- |
| The old `fx` look goes away; `edge` and `win31` stay | `chore/remove-fx-look` |
| Drag a tiled window to another place with the mouse ([plan](TILED_DRAG.md)) | `feat/tiled-drag` |
| Touchscreen and pen | `feat/touch-and-pen` |
| Apps hear their size and scale before the next frame | `feat/target-size-first` |
| The AI features shrink to a core: read the desktop, run commands, take pictures, type, approvals | `chore/ai-core` |
| Code and scripts that nothing uses go away | `chore/dead-ends` |
| Settings without effect say so | `fix/settings-that-do-nothing` |
| These pages, and the [release notes](RELEASE_NOTES.md) | `docs/first-nice-version` |

## Next

1. **Measure on the real screen.** Everything measured so far ran without a screen, or on the
   kernel's virtual one. Power, missed frames and delay on a laptop screen are not known. The tools
   are ready: [`dev/perf-session`](../dev/perf-session/README.md), about 45 minutes, and the
   comparison with sway, niri and Hyprland in [COMPARE.md](COMPARE.md), about 5 hours.
2. **Decide the default renderer.** GLES or [Vulkan](VULKAN.md), after some days of normal use and
   with numbers from the step before.
3. **Check on the real screen what no test can see:** variable refresh rate under a fullscreen
   window, a return after a long suspend, a monitor that comes back under another connector name.

After 0.9:

- **Keep sway's protocol to what sway has.** The commands for looking inside Poise
  (`poise_debug_dump`, `poise_inspect_*`) move out of it. What does nothing gives an error, and
  Poise's own commands get the prefix `poise_`: see the [two rules](SWAY_PARITY.md#two-rules).
- **Window colours while Poise runs.** `client.focused` and the others work in the config only. As a
  command they do nothing, so a panel that turns light or dark cannot change the rings.
- **Layouts that you describe in the settings.** An idea, not decided.

## Known problems

| Problem | What is known |
| --- | --- |
| The test `release_frees_gpu_memory` fails now and then | The cause is not known |
| HDR gives a black picture on one laptop's built-in screen | See [HARDWARE.md](HARDWARE.md#hdr). Off by default |
| `edge` opens, closes and drags windows with 20 to 32 % more instructions than the old `fx` look | The goal was 10 %. See [PERFORMANCE.md](PERFORMANCE.md) |
| A graphics reset is not repaired with the GLES renderer | Vulkan starts itself again |
| After a crash or a switch, a screen recording has to be started again | By design: see [LIVE_SWITCH.md](LIVE_SWITCH.md) |

## Parked

- **HDR** on screens where it stays black. [HARDWARE.md](HARDWARE.md#hdr) says what to try next.
- **More than one graphics card.** Poise uses the first and ignores the others.
- **Protocols that are missing:** `ext-workspace`, `xdg-foreign`, `fifo`, `commit-timing`,
  `ext-background-effect`.
- **Zoom and screen readers.** Nothing is built.
- **Colour profiles (ICC).**

## Missing, on purpose

Left out of 0.9 so that it gets finished. What people miss most comes first afterwards.

| Missing | Why |
| --- | --- |
| Apps are not told a whole-number scale (`preferred_buffer_scale`) | An app opened with it could lose its windows when `poise-host` goes back to an older Poise. The host has to change first |
| Settings and commands that are read and do nothing | Marked in [SETTINGS.md](SETTINGS.md), so that a config from sway still loads |
| Buttons, rings and strips on drawing tablets | Not built |
| Drag and drop with a finger | Not built |
| Gestures on a touchscreen, for the overview and the workspaces | Not built |
| A keyboard on the screen | Not built |
| Moving a window by the app's own title bar with a finger or a pen | Not built |

## Before something lands

`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo nextest run --workspace` and `nix flake check`. See
[TESTING_AND_HARNESS.md](TESTING_AND_HARNESS.md).
