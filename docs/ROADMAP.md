# Roadmap

What is being worked on, what comes next, and what is parked. What Poise does today is in the
[README](../README.md); what is new is in the [release notes](RELEASE_NOTES.md).

Update this page when a branch lands. Take finished work out: git has the history.

## Now

**Poise and Posture on other people's computers.** The working list is [Poise and Posture for other
people](history/for-other-people-2026-12.md); it goes away when that work is done.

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
| HDR was black at times on one laptop's built-in screen, and works there now | See [HARDWARE.md](HARDWARE.md#hdr). Off by default |
| A graphics reset is not repaired with the GLES renderer | Vulkan, the default, starts itself again |
| After a crash or a switch, a screen recording has to be started again | By design: see [LIVE_SWITCH.md](LIVE_SWITCH.md) |

## Parked

- **HDR** on by default, once the black picture is explained or stays away. See [HARDWARE.md](HARDWARE.md#hdr).
- **More than one graphics card.** Poise uses the first and ignores the others.
- **Protocols that are missing:** `ext-workspace`, `xdg-foreign`, `fifo`, `commit-timing`,
  `ext-background-effect`.
- **Zoom and screen readers.** Nothing is built.
- **Colour profiles (ICC).**
- **Speed work, stopped on 25 Dec 2026 because the speed is good enough now.** The goals of 10 times
  less CPU and 5 times less memory than 0.8 are not reached. A workspace switch with 40 windows
  takes about 1.9 times the instructions of 0.8 (7.26 M against 3.84 M),
  mostly for the ring's fade. Memory against 0.8 is not measured. Three steps are parked:
  - **A WM revision counter** (kept outside this repository). The desktop cache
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
