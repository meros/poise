# Performance baselines

Step 0 of [ENGINE_AND_SHELL.md](engine-and-shell-steps.md) records what the compositor costs today, so that later steps can show that they stay within 10%. The numbers are in [baselines/v0.9.json](../baselines/v0.9.json) (since landing M, section "v0.9" below; [v0.8.json](../baselines/v0.8.json) is the step-0 history). The tool is `crates/poise-bench/benches/baseline/`.

## Running it

```sh
just baseline                 # 5 runs, about 20 minutes on a loaded laptop; fails when a gated metric is more than 10% worse
just baseline --runs 3        # the smallest run that still gates
cargo bench -p poise-bench --bench baseline -- --quick                 # one short run, a look and not a gate
cargo bench -p poise-bench --bench baseline -- --save docs/baselines/v0.9.json   # record new baselines
```

Other options: `--windows 1|10|40` measures one scene size; `--renderer recording|gles|both` (default `both`) picks who draws the frames, see below; `--soak MINUTES` runs the soak instead of the scenes; `--scene NAME` runs only the scenes whose name starts with NAME, ungated, for profiling one scene. The bench stops with an error when the kernel refuses an instruction counter (`perf_event_paranoid` above 2); `--without-instructions` runs it anyway, gating on the other counts. The tool builds in release mode (the `bench` profile), so the whole compositor is optimised the way the installed binary is.

## What it measures

The real headless compositor (`run_headless_with_ready`, the same loop and `PoiseState` that the DRM backend runs) runs on its own thread, pinned to one fast core, and serves real Wayland clients that the tool runs on another fast core. One client opens the windows and answers every configure with a buffer of the new size, as an application does. The other has a virtual pointer and a virtual keyboard. Headless does all the CPU work of a frame up to and including the render graph, but sends nothing to a GPU, so GPU time and driver overhead are not in these numbers.

The scene is 1920x1080 with gaps, 2 px borders, rounded corners, blur, shadows and animations, and the windows tiled in a grid on workspace 1: 1 window, 5x2, or 8x5. Workspace 2 holds one more window. The config is spelled out in the tool, so a new default does not move the baselines.

Each scene repeats a step at a fixed rate and reads the compositor thread's counters after each step:

| Scene | Step |
| --- | --- |
| `pointer_1000hz` | one pointer motion per millisecond, along a closed curve over all windows (focus follows the mouse) |
| `tiled_resize_40hz` | `resize grow/shrink width 10 px` from a binding, at the rate of a held key; not with one window |
| `workspace_switch` | Mod4+2 or Mod4+1, every 800 ms |
| `client_commit_60hz` | one window draws a new buffer and asks for a frame callback |
| `idle` | 30 s without input, all three sizes at once |

For each step: instructions in user space (`perf_event_open`, on both kinds of cores), allocations (a counting global allocator, compositor thread only), scene rebuilds (passes in which the look drew the desktop anew, `SceneReconciler::reconcile`; until step 7a every `PoiseState::sync_scene` call counted), frames drawn, configures the client got, and the thread's CPU time (median and p95 of the steps, and per frame). For idle: how often the thread woke up (its voluntary context switches), and its CPU time.

Latencies are measured on a compositor at rest, from the moment the event is sent to the moment its result arrives: a motion or a key at the client, a configure after a resize binding, the next frame after a focus binding, and a key typed right after a focus binding at the newly focused window.

Every value is the median of the runs. Spread is (highest run − lowest run) / median.

### Renderer, memory, windows that open and close (landing M, [EFFICIENCY.md](efficiency.md))

- **Two renderers.** The recording run (`--renderer recording`, the metrics without a prefix) is the one described above: the render graph is built and recorded, nothing is drawn. The GLES run (`--renderer gles`, metrics prefixed `gles_`) draws every frame with the real GLES renderer on llvmpipe (surfaceless EGL, `HeadlessConfig::render_gles`), uploads client buffers the way DRM does (`flush_pending_shm_uploads_gles`, DMA-BUF import), and draws at most once per refresh, as DRM does. Its instructions are the compositor thread's: Poise's renderer plus the Mesa front end that runs on that thread; llvmpipe's rasterizer threads are not counted. It runs the scenes that draw: `tiled_resize_40hz`, `workspace_switch`, `client_commit_60hz` and `open_close`; pointer motion, latency and idle stay with the recording run.
- **`open_close`.** Opens one window into the focused column (as the terminal of Mod+Enter would go) and closes it again, 6 times (3 with `--quick`). `window_open/N` and `window_close/N` are the cost of one open and one close: instructions, allocations, scene rebuilds, frames, configures (the new window's and its neighbours') and the mean CPU time, measured until the compositor has been quiet for 300 ms, so the open transition is included. `latency_open_to_frame/N` is the time from the client's first commit to the first frame drawn after it.
- **Two looks.** Every scene runs in the look `fx`, so that the numbers stay comparable with the older baselines. The default look, `edge`, draws lines, a rim and shadows of its own that follow every window, so `idle`, `open_close` and the two `floating_drag` scenes run in it too, with the recording renderer; their metrics are prefixed `edge_`. The goal is that they cost at most 10% more than their fx twins. `--look fx|edge` runs all scenes in one look only, for a comparison by hand.
- **Memory.** `memory/N/heap_bytes` is what the compositor holds on the Rust heap with its windows open and at rest (bytes live, counted by the bench's allocator; the clients run in the same process, and their share is small and constant). `heap_end_bytes` is the same after all scenes (growth), `heap_peak_bytes` the most at any time. With the GLES renderer, `gles_memory/N/gpu_bytes` is what the renderer holds on the GPU (scene targets, blur pyramids, glass, snapshots, group slots, mipmaps, glyph atlas, wallpaper; `GlesRenderBackend::gpu_memory`), and `client_textures_bytes` the textures Poise uploaded from `wl_shm` buffers. llvmpipe's own allocations are not on the Rust heap, so the two do not overlap. On a real session, `poisectl debug gpu-memory` prints the same breakdown by kind.
- **GLES beside Vulkan.** `--renderer compare` runs the drawing scenes with GLES and then with Vulkan in each run, on the GPU's render node (`--device software`: llvmpipe and Lavapipe), and prints the two beside each other. `--renderer vulkan` runs Vulkan alone. Its metrics are prefixed `vulkan_` and do not gate: no baseline has them. Both renderers draw into a texture of their own, read nothing back, and wait for the GPU at the end of the frame. The run stops when Poise fell back to GLES. More metrics for both:
  - `gpu_us_mean` and `gpu_us_per_frame`: how long the GPU's engines worked for this process, per step and per frame. The kernel counts it (`/proc/self/fdinfo`, `drm-engine-*`, or on `xe` `drm-cycles-*` as a share of `drm-total-cycles-*`), so it does not depend on what a driver tells. It is a time: the GPU's clock moves it, so compare only within one run of the tool.
  - `memory/N/kernel_gpu_bytes`: everything the driver has allocated for the process, less what an earlier compositor of the same run left and what Mesa only keeps for later. `gpu_bytes` is what the renderer itself knows of; for Vulkan it includes its mapped buffers (`staging`), which the GL driver keeps to itself.
  - `start/N/ms`: from the start of the compositor to its first client. For Vulkan that includes making the pipelines and proving that it can draw.
- **Soak.** `--soak 60` runs one GLES compositor with 10 windows for an hour of mixed use (commits, resizes, workspace switches, a window opened and closed), prints heap and GPU memory each minute, and fails when either grows more than 5 % in the second half. It is not part of the default run.

## The gate

Times on this machine are not stable enough to gate on. The spread between runs is 20% to several hundred percent, because other builds share the laptop (load average 14 to 20 while the baselines were recorded), and because Fyr can freeze a heavy job. Counts do not depend on clock speed, so the gate uses them: instructions, allocations, scene rebuilds and configures per step, idle wakeups, and memory (`heap_bytes` and `heap_end_bytes` with 256 KiB slack, `gpu_bytes` exactly). A count fails when it is more than 10% above its baseline (plus a small absolute slack near zero). Only counts whose spread was at most 5% when recorded decide. That leaves out the 40-window pointer and resize scenes and the 1-window pointer scene (9% to 16%): there the compositor cannot keep up, and how many events it handles in one pass depends on timing. They are still printed, marked `noisy, not gated`. The gate needs the median of at least 3 runs, because one run can hit a stall of the machine (one run once showed 13 scene rebuilds for a workspace switch instead of 6; four more showed 6).

Checked: with a baseline whose `workspace_switch/10/instructions` was lowered by 20%, `--runs 3` fails on that metric and nothing else (+25%). The same 3 runs on step 2 (`poise-look-fx`, `7583983`) pass: no gated count got worse, the largest change is −10% (fewer scene rebuilds when a busy compositor takes two commits in one pass).

Compare times only between runs on the same day and load, for example by running the tool on the old and the new commit one after the other.

## Machine

Intel Core Ultra 7 258V (Lunar Lake: 4 fast cores, 4 low-power cores), 8 threads, 30 GB, governor `performance`, Linux 7.3.8, NixOS, rustc 1.99.0. Recorded @DATE@ on commit `@COMMIT@`, with the laptop busy with other builds.

## Baselines

Value (spread between runs). k = thousand, M = million.

| Scene | Windows | Instructions / step | Allocations / step | Scene rebuilds / step | Frames / step | CPU µs / step, median | CPU µs / step, p95 | CPU µs / frame |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pointer_1000hz` | 1 | 45 k (9%) | 27.64 (4%) | 1.001 (0%) | 0 (0%) | 25.27 (281%) | 119.7 (85%) | — |
| `pointer_1000hz` | 10 | 337 k (3%) | 184.7 (1%) | 1.11 (0%) | 0.044 (0%) | 91.86 (100%) | 254 (112%) | 2299 (82%) |
| `pointer_1000hz` | 40 | 2.46 M (16%) | 986.3 (13%) | 1.238 (12%) | 0.095 (68%) | 176.7 (166%) | 970.7 (48%) | 3714 (165%) |
| `tiled_resize_40hz` | 10 | 9.04 M (1%) | 5226 (2%) | 14.86 (1%) | 2.863 (7%) | 1700 (64%) | 1896 (61%) | 598.6 (63%) |
| `tiled_resize_40hz` | 40 | 127.09 M (15%) | 55 k (16%) | 42.46 (15%) | 1.275 (142%) | 15 k (35%) | 22 k (76%) | 12 k (639%) |
| `workspace_switch` | 1 | 584 k (0%) | 443.5 (0%) | 6 (0%) | 2 (0%) | 514.4 (21%) | 604.5 (299%) | 243.3 (65%) |
| `workspace_switch` | 10 | 2.44 M (0%) | 1460 (0%) | 6 (0%) | 2 (0%) | 863.6 (21%) | 917.5 (34%) | 426 (30%) |
| `workspace_switch` | 40 | 13.65 M (0%) | 5708 (0%) | 6 (0%) | 2 (0%) | 2383 (31%) | 2801 (34%) | 1131 (36%) |
| `client_commit_60hz` | 1 | 202 k (0%) | 111.1 (1%) | 2 (0%) | 1 (1%) | 262.1 (84%) | 280.7 (65%) | 261 (82%) |
| `client_commit_60hz` | 10 | 935 k (4%) | 469.1 (4%) | 2 (5%) | 1 (11%) | 412.3 (70%) | 449.3 (74%) | 414.5 (78%) |
| `client_commit_60hz` | 40 | 4.98 M (3%) | 1921 (3%) | 1.992 (3%) | 0.992 (7%) | 1015 (28%) | 1098 (42%) | 1024 (36%) |

| Latency | Windows | Median µs | p95 µs |
| --- | ---: | ---: | ---: |
| `motion_to_client` | 1 | 153 (111%) | 1368 (317%) |
| `motion_to_client` | 10 | 208.1 (254%) | 2511 (303%) |
| `motion_to_client` | 40 | 421.4 (181%) | 1572 (413%) |
| `key_to_client` | 1 | 157.1 (389%) | 2870 (216%) |
| `key_to_client` | 10 | 149.9 (79%) | 2661 (161%) |
| `key_to_client` | 40 | 163.6 (69%) | 1656 (195%) |
| `resize_key_to_configure` | 10 | 732.7 (197%) | 3566 (795%) |
| `resize_key_to_configure` | 40 | 1951 (80%) | 5398 (532%) |
| `focus_key_to_frame` | 10 | 529.7 (45%) | 2883 (1362%) |
| `focus_key_to_frame` | 40 | 1591 (111%) | 7031 (188%) |
| `focus_key_to_next_key` | 10 | 666.5 (111%) | 2865 (265%) |
| `focus_key_to_next_key` | 40 | 2101 (55%) | 6179 (96%) |

| Idle, 30 s | Windows | Wakeups | CPU µs |
| --- | ---: | ---: | ---: |
| `idle` | 1 | 0 (0%) | 0 (0%) |
| `idle` | 10 | 0 (0%) | 0 (0%) |
| `idle` | 40 | 0 (0%) | 0 (0%) |
## Findings

- **Blur damage grows exponentially with the number of blurred windows.** `expand_damage_for_region` (`crates/poise-render/src/graph.rs`) adds a grown copy of every damage rectangle for each blurred window, and keeps the originals. With blur on and 40 windows, one frame had about 540,000 damage rectangles, and the compositor could not keep up with a 1000 Hz pointer. With 10 windows, blur costs about 10% more. The DRM path uses the same damage list. Fixed in `d94ae51`: damage stays at 64 rectangles or fewer, and blur at 40 windows now costs about as much as without it. The baselines include blur since then.
- **Headless keeps every frame.** `RecordingBackend` pushes a clone of each render graph into `history` and headless never clears it, so the frame cost above includes that clone and a long headless session grows without bound. Also fixed in `d94ae51`: headless keeps no frames now.
- **A tiled resize rebuilds the scene once per window.** With 40 windows, one resize step costs 42 scene rebuilds, 127 M instructions and about 15 ms of CPU: every window's commit rebuilds the whole scene. That is the main cost that step 7 (the new loop rules) should remove.
- **Idle is idle.** The headless loop does not wake up at all in 30 s, with 1, 10 or 40 windows. The DRM backend has other timers (flip watchdog, VBlank) that this does not cover.
- **Motion costs a scene rebuild.** Every pointer motion runs `sync_scene` (1.0 to 1.24 rebuilds per motion), although the design wants plain motion to draw nothing. Fixed in step 7a (below).

## Step 7a: no change, no rebuild

Step 7a (`feat/v0.8-s7a-no-change-no-rebuild`, [ENGINE_AND_SHELL.md](engine-and-shell-steps.md), "Step 7a") re-recorded `baselines/v0.8.json` with `--runs 3` on 2026-12-21 (load average 23 to 33, two cores granted). The table above is still the step-0 recording. Counts per step, the median of 3 runs each, both measured the same day: the base commit `51fb730` (which already has `d94ae51`) against 7a.

| Scene | Windows | Instructions | Allocations | Scene rebuilds |
| --- | ---: | ---: | ---: | ---: |
| `pointer_1000hz` | 1 | 40.6 k → 22.3 k (−45%) | 11.8 → 4.6 | 1.00 → 0 |
| `pointer_1000hz` | 10 | 159 k → 64 k (−60%) | 45.6 → 14.8 | 1.11 → 0.02 |
| `pointer_1000hz` | 40 | 685 k → 293 k (−57%) | 185 → 66 | 1.23 → 0.05 |
| `client_commit_60hz` | 1 | 192 k → 164 k (−15%) | 76 → 62 | 2 → 0 |
| `client_commit_60hz` | 10 | 598 k → 458 k (−23%) | 214 → 160 | 2 → 0 |
| `client_commit_60hz` | 40 | 2.06 M → 1.49 M (−28%) | 636 → 450 | 2 → 0 |
| `workspace_switch` | 10 | 1.59 M → 1.16 M (−27%) | 737 → 568 | 6 → 1 |
| `workspace_switch` | 40 | 5.17 M → 3.49 M (−33%) | 1792 → 1217 | 6 → 1 |
| `tiled_resize_40hz` | 10 | 6.70 M → 6.68 M (0%) | 3330 → 3052 | 14.8 → 14.8 |
| `tiled_resize_40hz` | 40 | 68.3 M → 65.5 M (−4%) | 28.5 k → 24.3 k | 43.7 → 43.1 |

Idle stays at 0 wakeups. Frames per step are unchanged. A commit still costs a paint-order rebuild and a damage diff (both O(scene nodes)) and the frame itself; a tiled resize still takes one full pass per answering window: both are for the later rules of step 7.

On vkms, with `dev/compare` (`callbacks`, `blink` and `static`, 30 s each, see [COMPARE.md](../COMPARE.md); vkms numbers compare no renderers: Poise composites with llvmpipe, sway with pixman):

| Scene | Metric | Poise before | Poise 7a | sway |
| --- | --- | ---: | ---: | ---: |
| `callbacks` | CPU ms/s | 1221 | 15.1 | 8.7 |
| `callbacks` | wakeups/s | 1380 | 101 | 116 |
| `callbacks` | callbacks answered/s | 24 | 56 | (60 Hz) |
| `blink` | CPU ms/s | 2.6 | 2.8 | 0.56 |
| `blink` | wakeups/s | 113 | 100 | 3.7 |
| `static` | wakeups/s | 0 | 0 | 0 |

`callbacks` drew a full frame for every callback before (as fast as llvmpipe could, 24 a second) and now answers them from a timer at the refresh rate without drawing. `blink` draws about 2.3 frames a second in both; about 90% of its wakeups are llvmpipe's 8 rasterizer threads (about 5 each per frame, one per flush inside the GLES frame), which a real GPU does not have.

### Re-recorded with blur, counts only (2026-12-21, evening)

Step 0's `578038d` (recorded with `blur enable`) came into the branch, so `baselines/v0.8.json` was recorded again on the merged head `583b923` (main `f922dc8` plus 7a) with `--runs 3`. The load average went from 11 to 106 during the run, so by the owner's rule for that night only the counts (instructions, allocations, scene rebuilds, configures, frames) come from this run; CPU time, latency and wakeups are still those of the recording before, and need a quiet re-record.

Against one run of main `2529332` with blur (same night, also under load), at 40 windows: pointer 611k to 302k instructions and 1.13 to 0.05 rebuilds; client commit 2.04M to 1.63M and 1.77 to 0 rebuilds; idle 0 wakeups on both. The tiled resize did 21 of its 40 configures on main and 39 on 7a under that load, so its counts are not comparable there; against 7a's recording before blur it is 71.5M instructions, 39 configures and 41 rebuilds, against 65.5M, 40 and 43.

What main moved on its own between 7a's first recording and this one (for step 0 to bisect): `workspace_switch/40` from 5.17M to 6.00M instructions with 6 rebuilds before 7a's merge; `pointer_1000hz/10` +11% instructions; idle wakeups of about one per window from the xdg ping timer, fixed by `fix/xdg-ping-timer`.

## Software rendering: llvmpipe wakeups

On a machine without a GPU that renders (vkms, simpledrm, a VM's display device), EGL and Vulkan
fall back to llvmpipe and lavapipe. llvmpipe wakes every rasterizer thread for every scene it
rasterizes, even when one 64×64 tile changed, and each thread sleeps twice per scene: waiting for
work and at the end barrier. A Poise frame is two scenes, the linear `F16` scene and the output,
so a blinking cursor on an 8-core machine woke llvmpipe about 43 times per frame.

`crates/poise-render/tests/llvmpipe_wakeups.rs` measures it: an ignored test that renders
small-damage frames through the GLES renderer on llvmpipe and counts the voluntary context
switches of the `llvmpipe-*` threads.

```
cargo nextest run -p poise-render --features gles --test llvmpipe_wakeups --run-ignored all --no-capture
LP_NUM_THREADS=2 cargo nextest run …   # the same with two rasterizer threads
```

What it found (8 cores, a 10×20 px damaged cursor, the test's readback included):

- The cost is fixed per drawn frame: an empty scene with the same damage costs as much as a
  window, a frame with no damage costs nothing, and a client upload adds about half a wakeup.
- Per rasterizer thread a frame is about 2 sleeps in the `F16` scene pass, 2 in the present
  pass and 2 in the readback (the DRM path's fence wait). Poise adds no extra flushes or fence
  waits.
- Wakeups scale with the thread count:

| `LP_NUM_THREADS` | wakeups per frame |
|---|---|
| 1 | 6.8 |
| 2 | 11.8 |
| 4 | 25.3 |
| 8 (default) | 54.0 |

So when Poise drives a session (DRM or nested) on a software renderer, it starts llvmpipe with
`SOFTWARE_RASTER_THREADS` rasterizer threads (`crates/poise-backend/src/software_render.rs`). It
decides before any thread starts: software when `LIBGL_ALWAYS_SOFTWARE` or
`GALLIUM_DRIVER=llvmpipe` is set, or when every DRM card it may drive has a scanout-only driver
(vkms, simpledrm, bochs, qxl and the like; `virtio_gpu` and `vmwgfx` may accelerate and do not
count). A user's own `LP_NUM_THREADS` always wins, the choice is logged at startup, and headless
and offscreen runs (the test harness) are left alone.

`SOFTWARE_RASTER_THREADS` is 2, chosen for the wakeups (a quarter of 8). Full-redraw times with 2
and 4 threads were not compared on a quiet machine: the host was loaded and the test's numbers
were noise. If full redraws on llvmpipe feel slow, measure them with the test and raise it to 4,
which still halves the wakeups.

The next lever, not taken: on a software renderer, draw straight into the output with the
transfer function per draw and skip the `F16` intermediate. That is one scene per frame and
half the wakeups again, but it loses linear-light blending and dithering on that path and needs
its own goldens.

## v0.9: the starting point of landing M ([EFFICIENCY.md](efficiency.md))

`baselines/v0.9.json` was recorded on 2026-12-22 with `--runs 3` on `perf/m-measure` (main `f01f744` plus the measurement, the compositor unchanged), load average 2 to 11, GLES run on the GPU (`Mesa Intel(R) Graphics (LNL)`). Main `f01f744` was recorded with the step-0 bench right before it: every allocation, rebuild, configure and idle count is the same; instructions are 0.6 to 1.6 % higher on the branch, which is the bench's allocator also counting bytes on the compositor thread. Spreads are 0 to 2 % on almost every gated count. `v0.8.json` stays for history; gate against `v0.9.json`.

What the new metrics show at first:

| | 1 window | 10 | 40 |
| --- | ---: | ---: | ---: |
| `window_open`: instructions / rebuilds / frames | 6.7 M / 47 / 40 | 26.8 M / 43 / 35 | 113 M / 45 / 36 |
| `window_close`: instructions / rebuilds | 5.0 M / 46 | 23.0 M / 42 | 103 M / 44 |
| `gles_client_commit_60hz` instructions per frame | 1.27 M | 2.02 M | 4.17 M |
| `gles_workspace_switch` instructions per step | 2.75 M | 3.84 M | 7.53 M |
| `gles_memory` GPU bytes (1920x1080, blur on) | 65.0 MB | 65.0 MB | 65.0 MB |
| `gles_memory` shm client textures | 15.9 MB | 15.6 MB | 15.2 MB |
| `memory` heap at rest / after the scenes | 0.39 / 0.60 MB | 0.79 / 2.96 MB | 2.57 / 6.73 MB |

An open and a close each rebuild the scene on every frame of the 250 ms transition (about 45 rebuilds), and at 40 windows a rebuild costs about 2.5 M instructions: that is landing L's (step 7b) largest single target. The GLES numbers include the driver's CPU work on the compositor thread, so they are compared only with a baseline drawn by the same GL renderer.

### Landing G: re-recorded on purpose

`baselines/v0.9.json` was recorded again on 2026-12-22 with `--runs 3` on `perf/g-memory`, load average about 12, GLES on the GPU. It records three deliberate changes:
- `gles_memory` GPU bytes: 65.0 → 56.7 MB (−12.8 %). The wide frost copy is no longer made for a plain blur.
- `idle/1/wakeups_per_30s`: 1 → 0.
- New `idle/N/wakeups_settling`: exactly 1. This is the one heap trim, 10 s after activity stops.

`gles_window_open/1` instructions rose 7 %, because the first frame with blur now makes the blur targets. Every other gated count is within its spread.

On the laptop's own set-up, measured with the GPU tests in `crates/poise-render/tests/gpu_reuse.rs`:
- Set-up: a 2880x1800 panel and a 2560x1440 screen, blur on both.
- GPU memory: 218.3 MiB on main, 184.4 MiB with G (−15 %).
- A frame that makes the blur targets again: about 0.1 ms longer than a normal full redraw. That was
  6.4 ms at load about 12; on the quiet machine (2026-12-23, load 2.8) it is 2.49 ms median, 4.70 ms
  worst, and made again 2.52 ms median.

### Step 7b (landing L, first part): re-recorded on purpose

`baselines/v0.9.json` was recorded again on 2026-12-23 with `--runs 3` on `perf/l-step7b`. The gate against the version before passed. Counts at 40 windows, recording renderer:
- `window_open` 111.8 M → 59.0 M instructions (−47 %), allocations −48 %.
- `window_close` 102.1 M → 54.5 M (−47 %), allocations −46 %.
- `tiled_resize_40hz` 84.1 M → 30.7 M (−63 %), scene syncs 44 → 6, allocations −61 %.
- `client_commit_60hz` 1.69 M → 1.19 M (−30 %), allocations −31 %.
- `pointer_1000hz` −12 %, `workspace_switch` −12 %, with allocations −23 % and −14 %.
- With GLES, `gles_window_open/40` and `gles_window_close/40` are −22 to −23 %, because the renderer's own share is the larger one there (landings F and R). `gles_tiled_resize_40hz/40` is −56 %.

The steady heap at 40 windows rose 9 % (2.57 → 2.80 MB). That is the paint-order cache of resolved nodes, and it is within the gate. GPU memory and idle wakeups are unchanged.

### Step 7b part 2: re-recorded on purpose

`baselines/v0.9.json` was recorded again on 2026-12-23 with `--runs 3` on `perf/l-step7b`. The gate against part 1's recording passed. Part 2's items came from a profile of the GLES path (`EFFICIENCY.md`, "What step 7b part 2 did"). At 40 windows, against part 1:
- `gles_window_open` 181.2 M → 150.0 M (−17 %), `gles_window_close` −17 %, `gles_client_commit_60hz` −18 %, `gles_workspace_switch` −10 %.
- `window_open` 59.0 M → 52.3 M (−11 %), `window_close` −12 %, `client_commit_60hz` 1.19 M → 1.01 M (−15 %).
- `pointer_1000hz` 326 k → 208 k (−36 %).
- Allocations −5 to −20 %.

At 10 windows the gains are about −10 %; at 1 window, −1 to −5 %. Memory and idle wakeups are unchanged.

Against the v0.9 recording before step 7b, at 40 windows:
- `window_open` 111.8 M → 52.3 M (−53 %).
- `gles_window_open` 235.2 M → 150.0 M (−36 %).
- `tiled_resize_40hz` 84.1 M → 29.9 M (−64 %).
- `client_commit_60hz` 1.69 M → 1.01 M (−40 %).
- `pointer_1000hz` 369 k → 208 k (−44 %).

The first run of this gate caught a regression. Blur damage grown as one rectangle per region drew more at 1 and 10 windows (+25 % and +50 % on GLES open), so it was taken out and moved to landing F.

### Step 7c: re-recorded on purpose

`baselines/v0.9.json` was recorded again on 2026-12-23 on `feat/v0.8-s7c-settle` (bench d8d3cc6d to 074f1850; the compositor code is the same in all of them), GLES on the GPU, `--runs 3`. It was re-recorded because step 7c's settle rule makes window opens and closes draw about three more frames. Those frames are real animation, not frames drawn while a transaction holds (below), so they are the new level. No gated metric is more than 10 % worse.

How it was recorded. A full run started at load 5.8 at 12:50, but the load rose to 15 to 22. `--save` now refuses a run whose gated counts or frames vary more than 5 % between its runs, and it refused this one. Its results became the base. Then every scene that was noisy, or that ran while the load was over 12, was measured again on its own and merged in (`--scene X --save … --merge`), each one at load 0.2 to 3.4: `client_commit_60hz`, `tiled_resize_40hz`, `workspace_switch`, `open_close`. Memory and idle are from the full run. The recording latency scenes are from a calm run of their own, next to the same scenes on main (below). No gated metric in the file has a spread over 5 %, apart from the known-noisy ones.

Every gated metric more than 3 % worse than the recording before, old → new:
- `window_open`, frames: /1 40.0 → 42.8 (+7.1 %), /10 34.0 → 37.0 (+8.8 %), /40 36.7 → 39.5 (+7.7 %). Instructions: /1 4.74 M → 4.91 M (+3.6 %), /10 13.4 M → 14.0 M (+4.9 %), /40 52.3 M → 55.6 M (+6.3 %). Allocations +3.5 to +4.7 %, scene syncs +3.2 to +4.3 %.
- `window_close`, frames: /1 39.5 → 42.3 (+7.2 %), /10 34.0 → 36.8 (+8.3 %), /40 36.8 → 39.2 (+6.3 %). Instructions: /1 3.58 M → 3.74 M (+4.6 %), /10 11.7 M → 12.4 M (+5.6 %), /40 48.2 M → 51.1 M (+6.1 %). Allocations +4.7 to +5.2 %, scene syncs +5.8 to +6.7 %.
- `gles_window_open`, frames: /1 39.0 → 41.7 (+6.8 %), /10 33.0 → 36.0 (+9.1 %), /40 36.2 → 38.3 (+6.0 %). Instructions: /1 14.8 M → 15.5 M (+4.5 %), /10 33.7 M → 36.2 M (+7.4 %), /40 150.0 M → 159.4 M (+6.3 %). Allocations +4.2 to +5.8 %, scene syncs +3.3 to +5.4 %.
- `gles_window_close`, frames: /1 38.8 → 41.8 (+7.7 %), /10 33.0 → 36.0 (+9.1 %), /40 36.0 → 38.5 (+6.9 %). Instructions: /1 12.0 M → 12.7 M (+6.1 %), /10 31.1 M → 33.6 M (+8.1 %), /40 140.4 M → 150.4 M (+7.1 %). Allocations +5.4 to +6.9 %, scene syncs +5.9 to +7.3 %.
- `gles_client_commit_60hz/10/instructions` 1.70 M → 1.99 M (+17.4 %). It is now known-noisy and does not gate: on main (226b118f), at load 1 to 3, two runs of three gave 1.93 M (spread 20 %) and 1.54 M (39 %); with 7c, 1.87 M (17 %) and 2.00 M (0.3 %). The old 1.70 M with no spread was a lucky recording. Its frames (0.98 → 1.00) and allocations stay gated.

`tiled_resize_40hz` is the part that is 7c's own cost: frames are unchanged (3.00 recording, 1.50 GLES at 40 windows), and instructions grew +0.7 % at /10 and +1.8 % at /40 (GLES +0.8 % and +2.6 %). That is the transaction bookkeeping per step. The large drops in frames and instructions in the loaded run were dropped frames, not less work. Memory, GPU memory and idle wakeups are unchanged (within ±1 %).

Input latency (not gated). The loaded full run had p95 latencies up to 18 times main's. Measured again back to back, recording only, `--runs 3`, main at 13:56 (load 4.4) and 7c at 14:01 (load 0.7): 7c's p95 is at or below main's in 11 of the 12 scenes, for example `key_to_client/1` 111 µs against 214, `motion_to_client/10` 70 against 898, `resize_key_to_configure/40` 1544 against 1764. The exception, `focus_key_to_next_key/40` p95 (2341 against 1297), has spreads of 60 % and 2193 %. The file takes 7c's values. Four p95 values with a spread over 50 % keep the recording before, marked `"re_recorded": false`: `focus_key_to_frame/10`, `focus_key_to_next_key/40`, `key_to_client/1`, `motion_to_client/1`.

**Why an open draws about three more frames.** Traced with one short scene (`--scene open_close --windows 1 --renderer recording --quick`), logging each scene pass, frame, reveal decision and the neighbour's animated rect:
- The transaction applies 0 to 19 ms after the map, when the neighbour has answered. No frame is drawn without damage while it holds: every frame in both traces is a moving frame.
- The new window shows once the neighbour has moved out of its rect: at 306 ms on main, at 353 ms with 7c. Both start the neighbour's spring at once.
- On main, the first loop tick after the idle gap before an open passes the spring `dt = min(time since the last tick, 50 ms)`, that is 50 ms. So the neighbour's first moving frame jumps from 1896 to 1636 px wide, 27 % of its travel in one frame. Its widths, frame by frame: 1896, 1636, 1612, 1491, 1382, 1293, 1218, 1154, 1104, 1064, 1030, …
- With 7c that idle `dt` goes to the frame in which the transaction applies, where nothing animates yet. The spring then starts from rest: 1896, 1896, 1850, 1751, 1633, 1515, 1408, 1315, 1237, 1159, 1110, …
- So 7c draws the first 50 ms of the spring, which main skipped in one jump: about three more frames of the same animation.
- Close: the same mechanism is assumed, not traced.

Main's first-frame jump happens in every animation that starts from rest. Giving the first tick after an idle gap one frame's `dt` is a separate change, with its own baseline.

### Group E: re-recorded, with an open regression

`baselines/v0.9.json` was recorded again on 2026-12-24 with `--runs 3` on main `1480c197` (group E) plus bench-only commits (`3c204b84`): the laptop idle, load 0.35, GLES on the GPU. It adds the scenes in the edge look (`edge_…`).

**Open regression, being looked into.** Nine gated counts are more than 10 % worse than group B's recording (`44cc5e0e`), each with a spread under 2 %, so this is not noise. They were not accepted on purpose. The new file no longer reports them, so group B's recording stays as `baselines/v0.9-group-b.json`, and the performance round is scored against it: `just baseline --runs 3 --against docs/baselines/v0.9-group-b.json`.

| Metric | Group B | Group E | Change |
| --- | ---: | ---: | ---: |
| `pointer_1000hz/1/instructions` | 21.4 k | 26.3 k | +22.8 % |
| `pointer_1000hz/10/instructions` | 47.6 k | 65.9 k | +38.5 % |
| `pointer_1000hz/40/instructions` | 206.7 k | 280.6 k | +35.8 % |
| `gles_window_open/1/instructions` | 15.54 M | 21.18 M | +36.2 % |
| `gles_window_close/1/instructions` | 12.83 M | 15.61 M | +21.7 % |
| `window_open/1/instructions` | 4.89 M | 5.62 M | +14.8 % |
| `window_close/1/instructions` | 3.78 M | 4.33 M | +14.5 % |
| `workspace_switch/10/instructions` | 1.15 M | 1.30 M | +13.1 % |
| `workspace_switch/40/instructions` | 3.28 M | 3.73 M | +14.0 % |

The cause is not known. These changed between the two recordings:
- Poise itself, groups C to E.
- The compiler, rustc 1.99.0 to 1.99.1, and the system's Mesa or kernel (`1f821571` moved nixpkgs to the owner's system).
- How the bench is built: a package of its own since `a21a56c6`, and without the shell's `ai` feature. The installed Poise has that feature on, and group B's bench had it. The bench has it again since the commit after this recording, and `dev/check-bench-features.py` (in `just check` and `nix flake check`) keeps the features equal, so compare a new run with group B, not with this recording.

For the same reason the lower heap numbers (5 to 78 % down) are not shown to be a gain in Poise.

`gles_memory/10/gpu_bytes` takes one of two values, 56.7 MB (group B's recording) or 73.3 MB (all three runs here), with no change in the code. It is printed with the value of every run and does not gate until it is stable.

### In the look edge, without fx

`baselines/v0.9.json` was recorded again on 2026-12-24 with `--runs 3` on main `c1bca6cb`, when the look `fx` went away. The plain scene names mean `edge` from here on, and the file says so (`"look": "edge"`). 208 of its 485 metrics gate, none with a spread over 5 %. Seven scenes were measured again on a calm machine; the times are not a standard.

In the recording of group E, `edge` needed 20 to 32 % more instructions than `fx` to open, close and drag windows; the goal was 10 %. In this one it needs 12 to 24 % fewer than it did then, which is between 8 % fewer and 6 % more than `fx` needed there. The two recordings are of different commits, and `fx` was not measured again. The scenes are `floating_drag`, `floating_drag_1000hz`, `window_open` and `window_close`, with the recording renderer.

### Version 0.9: with Vulkan, and with a wallpaper

`baselines/v0.9.json` was recorded again on 2026-12-25 with `--runs 3` at `931bb3e6` (group N), on a calm machine, and has Vulkan's metrics too. `baselines/v0.9-wallpaper.json` is the same commit with a picture behind the windows, GLES and Vulkan in turn; it gates nothing. What moved against the recording at `c1bca6cb` is in the commit, `b63fb628`.

Against `baselines/v0.8.json` (recording renderer, instructions for one step):

| Scene | v0.8 | v0.9 | |
| --- | ---: | ---: | --- |
| `client_commit_60hz/1`, `/10`, `/40` | 164 k, 453 k, 1.63 M | 151 k, 312 k, 0.998 M | 8, 31, 39 % fewer |
| `tiled_resize_40hz/10`, `/40` | 8.04 M, 71.5 M | 6.42 M, 32.0 M | 20, 55 % fewer |
| `pointer_1000hz/1` | 23.1 k | 29.3 k | 27 % more |
| `pointer_1000hz/10`, `/40` | 73.7 k, 302 k | 506 k, 1.54 M | 6.9 and 5.1 times more: nearly every event now draws a frame in this bench, before only one in 12 to 23. For each frame it is 2.4 to 3.3 times fewer |
| `workspace_switch/10`, `/40` | 1.30 M, 3.84 M | 3.39 M, 10.2 M | 2.6 and 2.7 times more: it is animated now, 6.5 frames instead of 2 |

The times are **no comparison**: v0.8's were recorded under high load (its file says so), v0.9's on a calm machine. The median time from an input to the app was 0.15 to 0.18 ms then and is 0.05 to 0.23 ms now. From the focus key to a frame it was 0.5 to 1.0 ms and is 17.5 ms, one frame at 60 Hz; from the key to the next one it stayed at about 1 ms.

Vulkan against GLES is in [VULKAN.md](../VULKAN.md#why-vulkan-is-the-default).

## Not covered

GPU time, the DRM backend's own code (KMS, planes, pacing against real vblanks), multiple outputs, XWayland and layer-shell panels. The GLES run covers the renderer's CPU side and its GPU memory; `dev/compare` covers the DRM backend from the outside, memory included. Steps that change those parts need their own measurement.
