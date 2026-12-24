# Performance

Poise is measured against its own earlier numbers. The benchmark runs a whole Poise without a
screen, and fails when a count gets more than 10 % worse. [COMPARE.md](COMPARE.md) measures Poise
beside other compositors, and needs a real screen.

**No number here comes from a real screen.** Power, missed frames and delay on one are not known
yet.

- [Run it](#run-it)
- [What it measures](#what-it-measures)
- [When it fails](#when-it-fails)
- [A new baseline](#a-new-baseline)
- [What is not covered](#what-is-not-covered)

## Run it

```sh
just baseline --runs 3                        # about 20 minutes; compares with docs/baselines/v0.9.json
just baseline --scene workspace_switch        # one kind of scene, to look at; decides nothing
cargo bench -p poise-bench --bench baseline -- --quick    # one short run; decides nothing
```

`just baseline` alone does 5 runs. The kernel must allow instruction counters (`perf_event_paranoid`
2 or lower); `--without-instructions` goes without them.

| Option | What it does |
| --- | --- |
| `--windows 1\|10\|40` | One number of windows only |
| `--renderer recording\|gles\|vulkan\|both\|compare` | Who draws. `both`, the default, is recording and GLES. `compare` puts GLES and Vulkan side by side |
| `--look <look>` | All scenes in one look |
| `--device software` | Draw with Mesa's software drivers |
| `--soak <minutes>` | Ten windows in mixed use. Fails when memory grows more than 5 % in the second half |

## What it measures

One thread runs Poise with the loop of the real session. Real Wayland clients on another core open
windows, answer configures and send input. The windows lie in a grid at 1920x1080 with gaps, round
corners, blur, shadows and animations.

| Scene | One step |
| --- | --- |
| `pointer_1000hz` | The pointer moves, a thousand times a second |
| `tiled_resize_40hz` | A held resize key |
| `workspace_switch` | To another workspace and back |
| `client_commit_60hz` | One window draws |
| `floating_drag`, `floating_drag_1000hz` | A window dragged by the pointer |
| `open_close` | A window opens (`window_open`) and closes (`window_close`), with its animation |
| `idle` | Nothing happens for 30 s |

For each step: instructions, allocations, times the look drew the desktop, frames, configures and
CPU time. Also the delay from an input to its result, the memory on the heap, and with a real
renderer the memory on the graphics card.

- **The recording renderer** makes the render graph and draws nothing. Its metrics have no prefix.
- **GLES** draws every frame on the graphics card. Its metrics start with `gles_`, and count the
  work of the driver on Poise's thread.
- **Vulkan** metrics start with `vulkan_`. No baseline has them, so they decide nothing.

## When it fails

Only counts decide: instructions, allocations, redraws, configures, wakeups and memory. They do not
depend on how busy the computer is. **Times never decide:** on a laptop that does other work they
vary by 20 % to several hundred per cent.

- A count fails when it is more than 10 % above the baseline, and its own runs agreed within 5 %
  when the baseline was recorded. The others are printed as `noisy, not gated`.
- `idle` must stay at 0 wakeups.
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

`docs/baselines/v0.9.json` was recorded on 24 December 2026 on an Intel Core Ultra 7 258V. It names
the machine. Compare only with numbers from the same machine and the same graphics driver.

<!-- 0.9: after chore/remove-fx-look: the metrics without a prefix are then the look `edge`, and the baseline is new. Check the next
     paragraph, and the table row in ROADMAP.md. -->

**What the look costs.** In the baseline, opening, closing and dragging windows takes 20 to 32 %
more instructions in the look `edge` than in the older `fx` look at the same scenes. The goal was 10
%. `edge` draws lines, a rim and shadows that follow every window.

Every recording since the first, with what changed, is in [the diary](history/performance-diary.md).

## What is not covered

The code for real screens (`drm/`), several screens, X11 apps and panels. For those there are:

- `crates/poise-render/tests/`: tests that count GL calls, graphics memory and what is drawn again;
- `dev/compare`: any compositor from the outside;
- [`dev/perf-session`](../dev/perf-session/README.md): frames, power saving of the panel and stalls,
  in the running session.

**Without a graphics driver** Poise draws with Mesa's llvmpipe on 2 threads instead of all, because
each thread wakes up for every frame. `LP_NUM_THREADS` changes it.
