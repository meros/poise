# The Vulkan renderer

Poise can draw with OpenGL ES 3 (GLES) or with Vulkan. Both draw the same picture from the same
shader sources.

**`auto`, the default, is Vulkan** where a real graphics card can do all that Poise needs, and GLES
elsewhere. A Vulkan that draws in software is never chosen by itself, nor a graphics card that a
virtual machine passes on.

`poisectl debug dump` says which one draws, under `backend.renderer`: `asked_for`, `active`,
`device`, and `why_not` when Vulkan should draw and GLES does.

## Choose GLES

```sh
mkdir -p ~/.config/poise && touch ~/.config/poise/no-vulkan     # GLES from the next start of Poise
rm ~/.config/poise/no-vulkan                                    # Vulkan again
```

While the file exists, `auto` is GLES; what is in it does not matter. Poise looks for it whenever it
starts: at a login, at a live switch and after a crash.

- **For one login:** make the file, log in, and delete it. When the picture is black, make it on a
  text console (Ctrl+Alt+F2).
- **For good:** leave it there.
- **Now, with your apps open:** make or delete the file, then `poise-host ctl switch`.

`--renderer vulkan`, and `renderer = "vulkan"` in `config.toml`, win over the file. A session that
was switched with `--renderer vulkan` keeps that until the next login. Do not make a `config.toml`
only for `renderer = "gles"`: Poise then reads that file **instead of** your sway config.

Poise also goes to GLES by itself:

- **A start with Vulkan drew no picture,** or **Poise ended unexpectedly twice within 10 minutes**
  while Vulkan drew. The next starts use GLES, until the computer starts again or Poise is upgraded.
  When the start froze the whole computer, GLES also draws for the whole next boot. The note on this
  is `~/.local/state/poise/vulkan-<seat>.json`, such as `vulkan-seat0.json`: delete it, and the next
  start tries Vulkan. `why_not` and the log say which it was.
- **`poise-host` gave up at a login,** after 30 seconds without a picture or several crashes. The
  login session then starts Poise without it, with GLES.

## Why Vulkan is the default

Since 0.9, by the owner's decision of 24 December 2026. The measurements against GLES were met, but
for the CPU time in one scene. **The trial in daily use was not done:** three normal days with
sleep, lock and replug were planned, and the owner chose to release without them.

| What | Asked for | Result |
| --- | --- | --- |
| GPU time | edge, with a wallpaper, 1, 10 and 40 windows: no scene slower than GLES | Met: 2 to 14 % less for each frame with 1 window, 1 to 18 % less with 10. With 40, from 6 % less to 3 % more, which is within the spread, and 46 % less while tiles are resized |
| CPU time | the same runs: no scene with more CPU time than GLES | **Met but for one:** a held resize key with 40 windows takes 16 to 18 % more (3.7 against 3.1 ms for each frame), because of `no-slab`: see below. A tile dragged with a 1000 Hz mouse, 10 windows, took 21 % more in this recording and 5 % less in the one without a wallpaper. Elsewhere the same or less within the spread, which is often 20 % and more |
| GPU memory | the kernel's count at most 10 % above GLES | Met: below GLES at the peak and at rest, with 1, 10 and 40 windows (117 against 131 MB at rest with 1). In a run on 24 December it was 11 % above for about 10 s after drawing with 1 window; this recording does not show that |
| Real use | three normal days with sleep, lock, replug and the big screen, without an error | **Not done.** In use since 23 December 2026 |
| Sleep and wake | the first frame is no slower than with GLES | Two short sleeps worked, 24 s and 5 s on 25 December 2026 (lid closed and opened), without a crash or a fallback. The first frame took 0.39 and 0.40 s, all but 0.02 s of it the kernel setting the screen's mode. **Not done:** a long sleep, and the same with GLES |
| A live switch | (not on the list then) | Done on the laptop's own screen on 25 December 2026, from one Vulkan build to the next: no window lost, the first picture 0.33 s after the new Poise started |
| A login with Vulkan | (not on the list then) | Done twice, both on 25 December 2026 after a restart of the computer, without a fallback. The first time, on the laptop's own screen (2880x1800, 120 Hz), the first picture came 1.9 s after Poise started, and the first 409 frames missed no refresh |
| Fallback | a Vulkan that cannot start, and one that fails while it draws, end in GLES | Tested on the virtual card, and at logins in a virtual machine where Vulkan crashed or hung |

The numbers are from `docs/baselines/v0.9-wallpaper.json`, recorded on 25 December 2026: paired,
alternating runs without a screen, with Intel Lunar Lake graphics and Mesa 26.3.2.
**On AMD and NVIDIA Vulkan has never been tried.**

**Single long frames.** Two lines in the log name what a frame of more than 0.25 s waited for:

- `slow frame`: how long the frame took and in which step. With Vulkan `bind_ms` is all of the
  drawing. `driver_ms` is the time inside the graphics driver, `slowest_call` the longest call there,
  `slowest_import` the program whose buffer took longest to take in, and `unfinished_clients` the
  programs that were still drawing into a buffer the frame shows (the GPU waits for those).
- `what held a slow frame`: `waits` is where the drawing thread was, looked at every 20 ms: the
  system call and the kernel's function it slept in (for a lock, the function that wants it).
  `cpu_queue_ms` is how long it was ready but had no processor. After 0.6 s `others` names threads of
  other programs that wait in the graphics driver too, or that are ready to run at low priority: one
  of those may hold the lock. For `xe` the calls are `ioctl d:0x41` (make memory), `0x45` (map it for
  the GPU), `0x46` and `0x47` (make and drop a queue) and `0x49` (submit).

Known causes:

- **A screen that lights up.** The kernel takes 0.24 to 0.47 s to set the mode. Twice it took 1.0
  and 1.5 s, both while the system was being updated; that is not explained.
- **Locks in the kernel's graphics driver.** Intel's `xe` has locks that all programs on the GPU
  share. A program of low processor priority takes one and is pushed off the processor, and Poise
  sleeps until that program runs again. In a test beside four such programs drawing stopped for 0.1
  to 0.6 s at a time; beside the same programs at normal priority it slept for less than 0.03 s,
  though it could still queue for the processor. A higher priority for Poise would not help, on the
  processor or the GPU: it is asleep, and the GPU was not the slow part. Repeat it with
  `crates/poise-render/tests/gpu_load.rs`.
  - One lock is taken when memory that may be compressed is allocated (`xe_migrate_clear`). Keeping
    clients' pictures out of such memory is left out: it costs 2 to 5 % more GPU time in every drag,
    and gains nothing beside software tests. Beside four GPU programs it saved 0.7 to 1.3 s of waits
    in 18 s; beside one, 12 runs of 10 s without it had 1 ms.
  - One is part of every submission (`xe_hw_engine_group_get_mode`), and other programs hold it
    while they make or drop a queue. Poise cannot avoid it.
  - So a test that is not about the GPU draws in software. Beside four programs that did, no step
    of a frame took more than 11 ms.
- **A busy computer.** Beside one GPU program at idle priority, one at normal priority and none, a
  step slept for more than 0.1 s twice, once and never, in 100 s of drawing each. None of the three
  was a driver lock: two waited in the kernel for a client's buffer to be taken in
  (`synchronize_rcu`, about as long in total in all three cases), one for memory.
- **The disk.** When a page of Poise's own memory has to be read back while the disk is busy, Poise
  waits for it: 0.5 s, seen once.

**Not explained:** two frames of 0.28 and 0.35 s in which Poise itself was on the processor nearly
all the time. In the test above, one step once ran for 0.2 s, about when the kernel was compressing
memory to make room (`zswap_store`). That may be the same.

Two more costs of 0.9, for the mouse and for the focus key, were seen in the benchmark without
either renderer: see [PERFORMANCE.md](PERFORMANCE.md#where-09-costs-more).

One difference stays in Vulkan's favour: when the desktop is hidden it lets go of the clients'
buffers it has imported, so that a wake need not bring them back. GLES cannot: Smithay keeps
imported dmabufs in a cache of its own for as long as the client has them, and offers no way to
empty it.

Poise sets `ANV_DEBUG=no-slab` for itself, not for apps. Intel's driver otherwise packs small
allocations into blocks of 2 to 8 MB that stay almost empty, 30 to 50 MB in all. Without them each
small allocation is an object of its own in the kernel. In 0.9 a held resize key with 40 windows
made 3203 of them in a run of the benchmark (`tiled_resize_40hz`, 40 windows), mostly the pictures
of windows that change size at each step, and cost about 0.5 ms for each frame.

After 0.9 the renderer keeps small memory it is done with (up to 1 MB each, 16 MB in all) for the
next allocation of its type. It also sampled the edge colours of a frame with one wait for the GPU
instead of one for each window; now it samples none, since a picture repeats its last pixels in the
shader. **Confirmed**, before that last step: 300 kernel objects in that run instead
of 3203. **Not confirmed:** the CPU time. The runs were made while the laptop was in use, with
spreads of 20 to 58 %, and none was made on a quiet machine. Memory at rest
is as before (the renderer's own count the same, the kernel's within 2 %). While windows are
resized the peak is 6 % higher, still below GLES, and just after it the kernel's count is 18 %
higher until the desktop has been quiet for 10 s, when the kept memory is given back. The numbers above are from Mesa 26.3.2. The drivers of 26.2.6 and
26.3.1 know the option too. A Mesa that does not know it skips the name without a word
(`parse_debug_string`; tried with a name that does not exist), and the memory is then back where it
was.

## What to expect

- It needs Vulkan 1.3 with dmabuf import and `dynamicRenderingLocalRead`. Poise checks this at the
  start by drawing a test frame in every format the screens may get.
- When Vulkan cannot start, Poise uses GLES. When it fails later, Poise starts it again and draws
  the same frame once more. A second failure within a minute leaves GLES drawing until Poise ends.
- Everything else is the same: HDR, screenshots, direct scanout, variable refresh rate and live
  switch.
- A client buffer with an implicit modifier, or with its colour planes in different buffers, is
  refused.

## Rules for the code

- **Nothing on GLES's path pays for Vulkan:** no probe, no loader in memory, no work in a frame.
- **One shader source.** `crates/poise-render/build.rs` takes the GLSL in `src/shaders.rs` and
  compiles it to SPIR-V. A changed shader reaches both. No `.spv` file is checked in.
- **One set of rules** for what is drawn again, where it lands and which targets it needs:
  `damage.rs`, `geometry.rs` and `targets.rs`, used by both.
- **`poise-host` has no graphics code,** and no Vulkan device lives on the screen file it shares.
- **Every change passes the comparison** below.

## Buffers and waiting

- A client's dmabuf is imported with its explicit layout. It passes through
  `VK_QUEUE_FAMILY_FOREIGN_EXT` on the way in and out, in layout GENERAL outside. That layout is
  what Mesa and wlroots do, not a rule of the specification.
- Vulkan does not wait for a client's drawing by itself. The first frame that uses a buffer waits
  for the fence that the kernel exports for it.
- NV12 and P010 are two images over one buffer that the shader converts, as Mesa's GLES does. Intel
  has no `VkSamplerYcbcrConversion` for P010.
- Up to eight frames are in flight. A timeline semaphore counts them, and what a frame no longer
  needs is freed when its number has passed (`vulkan/recorder.rs`).
- The finished frame gives a sync file, which the kernel waits for before it shows the picture.

## Tests

- `crates/poise-render/tests/support/mirror.rs` draws every golden picture with both, on software
  drivers, and compares. A channel may differ by 2 of 255, or by 4 under blur, glass and shadow. At
  most 0.1 % of the pixels may lie beyond that, scattered and below a fixed limit.
- `tests/vulkan_parity.rs` does it for each kind of drawing by itself, at scales 1, 1.5 and 2.
- All of them run with the Khronos validation layer and fail on any message.
- `dev/run-vkms.sh -- --renderer vulkan` drives virtual screens.
  `POISE_VULKAN_FAIL=start|frame|lost|crash|hang|crash-late` forces each failure, and
  `POISE_TEST_AUTO_SOFTWARE=1` lets `auto` take a software Vulkan.
- `POISE_TEST_RENDERER=vulkan` runs the drawing harness tests on Vulkan.
- `cargo bench -p poise-bench --bench baseline -- --renderer compare` prints both side by side: see
  [PERFORMANCE.md](PERFORMANCE.md).

The Mesa of the dev shell must be close to the system's, or GPU tests crash in the system's GBM.
