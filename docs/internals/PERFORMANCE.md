# Performance

Poise is measured against its own recorded baseline. This page is for somebody whose change may cost
something: how to run the benchmark, what to do when it fails, and how to read the counters of a running
session.

The benchmark runs a whole Poise without a screen, serves real Wayland clients, and fails when a count gets
more than 10 % worse. It decides by counts (instructions, allocations, redraws, configures, wakeups, memory)
and never by times. Counts stay the same on a busy computer, while times vary by more
than most regressions.

`workspace_switcher` and `window_row_open` are an exception. They play an animation, and a very busy computer drops
some of its frames. Their counts are then too low, never too high.

## Run it

```sh
just baseline --runs 3                        # compares with the recorded baseline; under an hour
just baseline --scene workspace_switch        # one kind of scene, to look at; decides nothing
cargo bench -p poise-bench --bench baseline -- --quick    # one short run; decides nothing
```

`just baseline` without `--runs` does 5 runs. The kernel must allow instruction counters
(`perf_event_paranoid` 2 or lower); `--without-instructions` goes without them.

| Option | What it does |
| --- | --- |
| `--windows 1\|10\|30\|40` | One number of windows only |
| `--renderer recording\|gles\|vulkan\|both\|compare` | Who draws. `both`, the default, is recording and GLES. `compare` puts GLES and Vulkan side by side |
| `--device software` | Draw with Mesa's software drivers |
| `--wallpaper <file>` | A picture behind the windows, for a comparison by hand |
| `--rest <seconds>` | Also the most graphics memory during the scenes, and what is left this long after them |
| `--soak <minutes>` | Ten windows in mixed use. Fails when memory grows more than 5 % in the second half |

## What it measures

Poise runs on one thread with the loop of the real session. On another core, real clients open windows, answer
configures and send input. The windows lie in a grid at 1920x1080 with gaps, round corners, blur, shadows and
animations, in the look `edge`. The benchmark spells its config out, so a new default does not move the
baseline.

| Scene | One step |
| --- | --- |
| `pointer_1000hz` | The pointer moves, a thousand times a second |
| `tiled_resize_40hz` | A held resize key |
| `workspace_switch` | To another workspace and back |
| `client_commit_60hz` | One window draws |
| `fullscreen_in_out` | A window goes fullscreen and back |
| `floating_drag`, `floating_drag_1000hz` | A window dragged by the pointer |
| `tiled_drag`, `tiled_drag_1000hz` | A tile [carried over the others](LAYOUT_ENGINE.md#dragging-a-tile) |
| `open_close` | A window opens (`window_open`) and closes (`window_close`), with its animation |
| `overview` | [The overview](ENGINE_AND_SHELL.md#the-overview-and-swipes) opens, or closes |
| `overview_live` | A frame in the overview for which every window has a new picture |
| `overview_video` | The same, but one window has a new picture |
| `overview_typed_live`, `overview_typed_video` | The same two while something is typed that finds every window. `--windows 30` measures thirty matches |
| `overview_drag` | A tile carried over the pictures of the overview |
| `workspace_swipe` | Four fingers move the workspaces to the side and back, with 10 windows or more |
| `workspace_switcher` | [The workspace switcher](../OVERVIEW.md#the-workspace-switcher) opens, or is left again, with 10 windows or more |
| `window_row_open` | The same with [the row of windows](../OVERVIEW.md#the-window-switcher) |
| `pin_video` | [A panel shows](ENGINE_AND_SHELL.md#windows-in-a-panel) a hidden window live, and the window has a new picture |
| `pin_videos` | The same with ten windows, each with a new picture |
| `pinned`, `pinned_ten` | The same two with a [pin](../PINS.md) of Poise's own in place of the panel |
| `tiny_commit`, `tiny_motion` | A commit with its frame, and a motion of the pointer, in [`poise-tiny`](ARCHITECTURE.md). There is no desktop around them, so a count that grows comes from the parts |
| `idle` | Nothing happens for 30 s |

For each step it counts instructions, allocations, how often the look drew the desktop, frames, configures and
CPU time. It also reports the delay from an input to its result, the heap, and with a real renderer the
graphics memory.

- **The recording renderer** makes the render graph and draws nothing. Its metrics have no prefix. They show
  Poise's own work without the driver's.
- **GLES** draws every frame on the graphics card. Its metrics start with `gles_` and include the driver's
  work on Poise's thread.
- **Vulkan** has metrics that start with `vulkan_`. `just baseline` does not measure them. `--renderer vulkan`
  does, and its counts then decide like the others.

`--scene window_row` is for a look by hand and not a part of the baseline, which has `window_row_open`: it times
each frame while the row of `Alt+Tab` opens and steps, with eleven windows that fill the screen. `--size
3840x2160` gives any scene another screen. Take times only on a computer with nothing else to do. For each frame
that came late it says why: the work of the CPU, the work of the GPU, and how long Poise was ready to run while
other programs had the cores.

`frame_ms_most` is the longest frame, from its start until the GPU has drawn it. The run fails when that is more than
the 8.3 ms of a refresh at 120 Hz. The parts of the scene:

| Name | What it is | The limit holds |
| --- | --- | --- |
| `window_row` | The row shows, with new pictures of all windows | Yes |
| `window_row_ever` | The same, for the first time after a start | Yes |
| `window_row_step` | The row moves by one window | Yes |
| `window_row_ready`, `window_row_ever_ready` | What is done before the row shows, while nothing moves | No |
| `window_row_at_once` | `next stay`: apps that lose the focus draw in the same frames | No |
| `window_row_tap` | A tap: no row, but two workspaces change places | No |

The longest frame at 2880x1800, on a calm laptop with an Intel Core Ultra 7 258V. Each number is one run, with six
openings, or one for the first:

| Name | GLES | Vulkan |
| --- | --- | --- |
| `window_row` | 7.7 and 7.3 ms | 7.4 ms |
| `window_row_ever` | 10.4 and 6.6 ms | 7.9 ms |
| `window_row_step` | 5.9 and 5.6 ms | 7.0 ms |
| `window_row_at_once` | 10.9 and 11.2 ms | 14.3 ms |

So there is little room, and one frame of a first opening was too long. The two things that make a frame long are an
app's upload of a picture that fills the screen, 2 to 3 ms, and new memory from the kernel, now and then 20 ms.

## When it fails

- A count fails when it is more than 10 % above the baseline, with a little extra room for very small ones. It
  decides only if its runs agreed within 5 % when the baseline was recorded. The others are printed as
  `noisy, not gated`.
- A scene that does not do what it measures (a pin that does not play, a panic) is `FAILED` with its reason. The
  others go on, and all results are kept, but the run fails and `--save` refuses it.
- `idle` has 0 wakeups in the baseline, and more than 3 in 30 s fail.
- GLES counts depend on the driver, so they decide only against a baseline from the same GL renderer.
- A few metrics never decide, because they vary without a change in the code. They are listed with their
  reasons in `crates/poise-bench/src/lib.rs`.

Do not run it again until it passes. Find the cause, or say why the new cost is right.

The [budgets](ENGINE_AND_SHELL.md#budgets) say what a step may do. Work done for every window where only one
changed shows as a count that grows from 1 to 10 to 40 windows.

## Is motion smooth on a real screen?

The benchmark cannot tell, since it has no screen. A running session counts it for each output in
`poisectl debug dump`, and writes a line (`output health`) to the log every 30 s. Names in brackets are those
of the log line.

| Count | What it means |
| --- | --- |
| `gpu_late_flips` (`gpu_late`) | The GPU was not done by the next refresh, so the screen showed the previous frame once more. A 120 Hz screen that moves at 60 shows here |
| `missed_vblanks` (`missed`) | The frame was done in time and still came a refresh late |
| `late_flip_events` (`late_events`) | Poise was told or woken late; the frame itself was on time |
| `motion.skipped` | Refreshes in the middle of an animation that got no new frame, whatever the cause |
| `motion.skipped_poise`, `_gpu`, `_other` | The same by cause: Poise committed too late, the GPU was not done, or the frame was ready and still came later |
| `motion.error_us` / `motion.frames` | How much further, or less far, a frame moved an animation than the time that passed on the screen |
| `stats.steps` | How long the processor worked on each part of a frame: `plan` (what goes on which plane), `draw` and `show` (the kernel), each with the average, the longest and the number of frames. What the GPU does after `draw` is in `avg_gpu_ms` and `max_gpu_ms` |
| `gave_way` | Frames that let another screen's frame go first |

Start with `motion.skipped`, which counts what an animation really lost. Its three parts say whether Poise, the
GPU or something after both was late. `motion.error_us` finds the unevenness that no lost refresh explains.

An app that draws 60 times a second on a 120 Hz screen is not a lost frame. Compare `frames` with `moving` in a
log line: the frames beyond `moving` were drawn for an app, the pointer or a fade. A colour or an opacity that
fades does not count as motion.

### How Poise keeps it even

Animations step from refresh to refresh by the kernel's times, so a loop that is woken late moves nothing too
far. A frame begun too late for the next refresh aims at the one after it. Poise does not try to guess how long
a frame will take, because wrong guesses make motion less even than no guess.

Two screens that move share one GPU, which draws frames in the order it gets them. A 4K frame begun right
before the refresh of a 120 Hz screen can make that screen's next frame late. So a frame steps aside for one
that is due sooner, if that saves the other and its own refresh looks safe
(`crates/poise-backend/src/drm/turns.rs`). `POISE_URGENT_FIRST=0` turns this off.

Poise asks for the lowest real-time priority for its drawing thread. That needs an `rtprio` limit of 1 for the
user, which NixOS sets with its sway module. The log says whether Poise got it.

For single frames that take very long, see [Diagnosing slow frames](RENDERING.md#diagnosing-slow-frames).

## How long until a window shows its new size

`poisectl debug dump` has under `resizes` the last 16 changes of a window's size, the newest first,
and the slowest one. Each line follows a visible window from the key or command to the first frame with its
new picture. The steps marked with a dash are parts of `app_ms`; the others add up to `total_ms`.

| Step | Whose | From, until |
| --- | --- | --- |
| `tell_ms` | Poise | The input, until the window was told its new size |
| `app_ms` | The app | Until it committed the new picture |
| - `callback_ms` | Poise | Until it was let draw. Missing for a window that did not wait for a frame callback |
| - `ack_ms` | The app | Until it acknowledged the size |
| `fence_ms` | The app | Until its GPU was done with the picture |
| `wait_ms` | Poise | Until a frame with the picture was begun: the refresh in flight, and windows that change together |
| `frame_ms` | Poise | Its own work on that frame, on the CPU |
| `flip_ms` | Poise's GPU, the screen | Until the screen showed it. Without a real screen this is 0 |

`outdated` counts the pictures that the app still drew at another size than the asked one. A change that is
overtaken by a newer one is not counted.

## Record a baseline

Record one when a change is meant to cost more, or when the scenes change. The computer must be at rest and on
mains power.

```sh
cargo bench -p poise-bench --bench baseline -- --runs 3 --save docs/baselines/v0.9.json
```

`--save` refuses a recording whose runs do not agree. Add Vulkan to the same file with
`--renderer vulkan --merge`. In the commit, say which numbers moved and why.

Compare only with numbers from the same machine and the same graphics driver. The file records both.

`docs/baselines/v0.9.json` is the baseline that decides. `docs/baselines/v0.9-wallpaper.json` decides nothing:
it holds GLES and Vulkan side by side with a picture behind the windows, and the memory at rest
(`--renderer compare --rest 12 --wallpaper <file>`). `dev/bench-wallpaper.py` makes the picture.

## What is not covered

The benchmark does not run the code for real screens (`drm/`), several screens or X11 apps. What a frame asks
of the kernel is counted by a test instead: `a_frame_is_one_commit_and_no_test` in `poise-kms/src/screen/tests.rs`. The
benchmark also says nothing about power use, missed frames or delay on a real screen, nor how Poise compares
with other compositors. The tests in `crates/poise-render/tests/` count GL calls, graphics memory and what is
drawn again.
