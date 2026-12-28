# Performance

Poise is measured against its own earlier numbers. The benchmark runs a whole Poise without a
screen, and fails when a count gets more than 10 % worse.

**No number here comes from a real screen,** and there is no tool here that measures one. Power,
missed frames and delay there are not known, nor how Poise does beside other compositors.

- [Run it](#run-it)
- [What it measures](#what-it-measures)
- [Is motion smooth on a real screen?](#is-motion-smooth-on-a-real-screen)
- [When it fails](#when-it-fails)
- [A new baseline](#a-new-baseline)
- [What is not covered](#what-is-not-covered)

## Run it

```sh
just baseline --runs 3                        # about 47 minutes; compares with docs/baselines/v0.9.json
just baseline --scene workspace_switch        # one kind of scene, to look at; decides nothing
cargo bench -p poise-bench --bench baseline -- --quick    # one short run; decides nothing
```

`just baseline` alone does 5 runs. The kernel must allow instruction counters (`perf_event_paranoid`
2 or lower); `--without-instructions` goes without them.

| Option | What it does |
| --- | --- |
| `--windows 1\|10\|40` | One number of windows only |
| `--renderer recording\|gles\|vulkan\|both\|compare` | Who draws. `both`, the default, is recording and GLES. `compare` puts GLES and Vulkan side by side |
| `--device software` | Draw with Mesa's software drivers |
| `--rest <seconds>` | Also the most graphics memory during the scenes, and what is left this long after them |
| `--soak <minutes>` | Ten windows in mixed use. Fails when memory grows more than 5 % in the second half |

## What it measures

One thread runs Poise with the loop of the real session. Real Wayland clients on another core open
windows, answer configures and send input. The windows lie in a grid at 1920x1080 with gaps, round
corners, blur, shadows and animations, in the look `edge`.

| Scene | One step |
| --- | --- |
| `pointer_1000hz` | The pointer moves, a thousand times a second |
| `tiled_resize_40hz` | A held resize key |
| `workspace_switch` | To another workspace and back |
| `client_commit_60hz` | One window draws |
| `fullscreen_in_out` | A window goes fullscreen and back |
| `floating_drag`, `floating_drag_1000hz` | A window dragged by the pointer |
| `tiled_drag`, `tiled_drag_1000hz` | A tile carried over the others ([TILED_DRAG.md](TILED_DRAG.md)) |
| `open_close` | A window opens (`window_open`) and closes (`window_close`), with its animation |
| `overview` | The overview opens, or closes ([STEP_BACK.md](STEP_BACK.md)) |
| `overview_live` | A frame in the overview, for which every window has a new picture |
| `overview_video` | The same, but one window has a new picture |
| `overview_drag` | A tile carried over the pictures of the overview |
| `pin_video` | A panel shows a hidden window live ([its protocol](ENGINE_AND_SHELL.md#windows-in-a-panel)), and the window has a new picture |
| `pin_videos` | The same with ten windows, and each has a new picture |
| `pinned`, `pinned_ten` | The same two with a [pin](PINS.md) of Poise's own in place of the panel |
| `idle` | Nothing happens for 30 s |

For each step: instructions, allocations, times the look drew the desktop, frames, configures and
CPU time. Also the delay from an input to its result, the memory on the heap, and with a real
renderer the memory on the graphics card.

- **The recording renderer** makes the render graph and draws nothing. Its metrics have no prefix.
- **GLES** draws every frame on the graphics card. Its metrics start with `gles_`, and count the
  work of the driver on Poise's thread.
- **Vulkan,** the default renderer, has metrics that start with `vulkan_`. `just baseline` does not
  measure them. `--renderer vulkan` does, and its counts then decide as the others do;
  `--renderer compare` shows GLES and Vulkan side by side.

## Where 0.9 costs more

Three things in the baseline of 25 December 2026 got worse, or are worse with Vulkan. The causes are
known, and the fixes come in the next version. None of the three has been measured on a real screen.

| What | Compared with | 0.9 |
| --- | --- | --- |
| Instructions for each event of a 1000 Hz mouse, 10 and 40 windows (`pointer_1000hz`) | v0.8: 74 k and 302 k | 506 k and 1.54 M: 7 and 5 times more. While something is animated, such as a fade, each motion works through the whole scene. Without a screen it also draws a frame each time; on a screen only the work is there. When nothing moves it does not happen |
| From the focus key to the frame that shows it (`latency_focus_key_to_frame`, median) | v0.8: 0.5 ms with 10 windows, 1.0 ms with 40 | 17.4 and 17.7 ms. The fade of the focus ring starts at its old colour, so the first change is seen one frame later: about 17 ms at 60 Hz, 8 ms at 120 Hz |
| CPU time for each frame of a held resize key, 40 windows (`tiled_resize_40hz`) | GLES: 3.1 ms | Vulkan: 3.6 to 3.7 ms, 16 to 18 % more, about 0.5 ms. The setting that saves 30 to 50 MB of graphics memory sends about 11 small buffers for each frame through the kernel. Nothing at rest, and nothing with GLES: see [VULKAN.md](VULKAN.md#why-vulkan-is-the-default) |

A workspace switch also takes 2.6 times more instructions than in v0.8 with 10 or 40 windows,
because it is animated now.

## Videos in the overview

What each frame costs, with Vulkan on the Intel Core Ultra 7 258V, 26 December 2026, median of 3
runs. The computer did other work, so the times are rough.

| Windows | One has a new picture (`overview_video`) | Every one has (`overview_live`) |
| --- | --- | --- |
| 1 | 1.3 ms CPU, 0.7 ms GPU | 1.4 ms CPU, 1.2 ms GPU |
| 10 | 0.7 ms CPU, 0.6 ms GPU | 2.4 ms CPU, 1.6 ms GPU |
| 40 | 1.6 ms CPU, 0.9 ms GPU | 6.6 ms CPU, 2.2 ms GPU |

The windows share a 1920x1080 screen there. A window of 3840x2160 with a new picture costs a frame
about 2 ms more, and 8 of them 14 ms (`crates/poise-render/tests/copy_cost.rs`, by hand). It was 8 to
12 ms for one before its small copy was made at half size in one step.

Two ideas are open. They matter only with very many videos at once, as the overview is open for
seconds and one video costs under 2 ms of CPU a frame:

- **Make only the changed part of a small copy again.** Now a new picture costs a copy of the whole
  window, also when a small part of it changed.
- **Patch the render graph when only a picture changed.** Now it is made anew for each such frame
  (`graph_patched` is 0). With 40 new pictures a frame takes 27 million instructions, with one of 40
  it takes 3.9 million. How much of that is the graph is not measured.

## Is motion smooth on a real screen?

`poisectl debug dump` counts it for each output, and the log has a line every 30 s
(`output health`):

| Count | What it says |
| --- | --- |
| `gpu_late_flips` (`gpu_late`) | The GPU was not done by the next refresh, so the screen showed the frame before once more. A 120 Hz screen that moves at 60 shows here. Up to 0.9 these frames were counted as `late_events` |
| `missed_vblanks` (`missed`) | The frame was done in time and still came a refresh late |
| `late_flip_events` (`late_events`) | Poise was told or woken late; the frame before was on time |
| `motion.skipped` | Refreshes in the middle of an animation that got no new frame, whatever the cause |
| `motion.skipped_poise`, `_gpu`, `_other` | The same by cause: Poise committed too late, the GPU was not done, or the frame was ready and still came later |
| `motion.error_us` / `frames` | How much further, or less far, a frame moved an animation than the time that passed on the screen |

To tell lost frames from an app that draws 60 times a second on a 120 Hz screen, compare `frames` with
`moving` in a log line: the frames beyond `moving` were drawn for an app, the pointer or a fade, and
only `skipped` counts what an animation lost. A colour or opacity that fades is not counted as motion.

Animations step from refresh to refresh by the kernel's times, so a loop that is woken late moves
nothing too far. A frame that is begun too late for the next refresh moves on to the one after it.
How long the frame will take is not guessed: replayed over recorded frames, the guess was wrong so
often that motion was less even with it.

**Two screens that move share one GPU,** which draws in the order it gets the frames. A 4K frame begun
right before the refresh of a 120 Hz screen can make that one's next frame late. So a frame steps
aside for one that is due sooner, when that saves the other and its own refresh looks safe, by what
the frames before it cost (`drm/turns.rs`); `gave_way` counts it for each output. Measured in a GPU
test, not in Poise on real screens, on the Intel Core Ultra 7 258V on 27 December 2026: frames of
2880x1800 at 120 Hz and 3840x2160 at 60 Hz through one queue, both moving all the time:

| GPU clock | Refreshes with a new frame, 120 Hz | 60 Hz |
| --- | --- | --- |
| 750 MHz (out of power) | 59.5 to 63 % | 98.5 to 97.8 % |
| 1950 MHz | no difference: both fit | no difference |

At 750 MHz the frames are more work than fits, and no order changes that. In a calculation with the
frame times at 950 MHz the 120 Hz screen goes from 80 to 99 %. `POISE_URGENT_FIRST=0` in the
environment of Poise draws each frame at its own refresh again.

Poise asks for the lowest real-time priority for its drawing thread. That needs a limit of 1 for
`rtprio` for the user, which NixOS sets with its sway module; the log says whether it got it.

## Videos in a panel

A panel that lets Poise draw a window ([how](ENGINE_AND_SHELL.md#windows-in-a-panel)) against one that
captures it. Posture's pins, 1920x1080 videos in graphics memory on a workspace out of sight, Poise
offscreen at 60 Hz on the Intel Core Ultra 7 258V, 26 December 2026, one run of three seconds each.
"GPU" is the busy share of the render engine, Poise + the panel.

| Videos | Captured: pictures, copies | GPU | Drawn by Poise: pictures, copies | GPU |
| --- | --- | --- | --- | --- |
| One at 30 a second | 72, 72 | 6.0 + 1.8 % | 93, 0 | 8.2 + 0 % |
| One at 60 | 68, 68 | 5.9 + 1.8 % | 182, 0 | 16.3 + 0 % |
| Ten at 30 | 628, 625 | 23.8 + 54.3 % | 920, 0 | 20.8 + 0 % |
| Ten at 60 | 797, 793 | 24.1 + 47.6 % | 1107, 0 | 24.8 + 0 % |

**One video uses more of the GPU than before, because now every picture of it is shown.** For each
picture it uses less. The panel does nothing while a video plays. A video at 60 in a panel costs what
it costs on its own workspace (17.6 %).

Poise's own part, from `pin_video` and `pin_videos` with `--renderer vulkan --windows 10`: a frame
with one new picture takes 0.7 ms of the GPU and 0.7 million instructions, and a frame with ten takes
1.5 ms and 4.3 million.

## When it fails

Only counts decide: instructions, allocations, redraws, configures, wakeups and memory. They do not
depend on how busy the computer is. **Times never decide:** on a laptop that does other work they
vary by 20 % to several hundred per cent.

- A count fails when it is more than 10 % above the baseline (very small ones have a little room
  beyond that), and its own runs agreed within 5 % when the baseline was recorded. The others are
  printed as `noisy, not gated`.
- `idle` has 0 wakeups in the baseline. More than 3 in 30 s fail.
- `gles_memory/10/gpu_bytes` takes one of two values without a change in the code. It is printed and
  does not decide.

Do not run it again until it passes. Find the cause, or say why the new cost is right.

## A new baseline

Record one when a change is meant to cost more, or the scenes change. The computer must be at rest:

```sh
cargo bench -p poise-bench --bench baseline -- --runs 3 --save docs/baselines/v0.9.json
```

`--save` refuses a recording whose runs do not agree. In the same commit, say which numbers moved
and why.

`docs/baselines/v0.9.json` is the one that gates. It was recorded on 25 December 2026 on an Intel
Core Ultra 7 258V, at commit `931bb3e6`, on a calm computer on mains: the recording renderer and
GLES, then Vulkan added with `--renderer vulkan --merge`, 3 runs each, without a wallpaper. Compare
only with numbers from the same machine and the same graphics driver. `latency_open_to_frame` is no
comparison with earlier files: before `580fa027` it often measured its own 2 s timeout.

`docs/baselines/v0.9-wallpaper.json` is the same commit with a picture behind the windows, GLES and
Vulkan in turn, and the memory at rest (`--renderer compare --rest 12 --wallpaper`). It gates
nothing. The picture is made by `dev/bench-wallpaper.py` (3840 x 2560, seed 9); its hash is in the
file.

## What is not covered

The code for real screens (`drm/`), several screens, X11 apps and panels. The tests in `crates/poise-render/tests/` count GL calls, graphics memory and what is drawn
again. In a running session `poisectl debug dump` counts the frames of each screen, and the log names
what a slow frame waited for.

**Without a graphics driver** Poise draws with Mesa's llvmpipe on 2 threads instead of all (on a
screen or in a window), because each thread wakes up for every frame. `LP_NUM_THREADS` changes it.
