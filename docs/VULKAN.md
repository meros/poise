# The Vulkan renderer

Poise can draw with OpenGL ES 3 (GLES) or with Vulkan. Both draw the same picture from the same
shader sources.

```sh
poise --renderer vulkan        # or: renderer = "vulkan" in config.toml
```

**`auto` is GLES today.** One user has run Vulkan as the daily renderer since 23 December 2026 and
says that it seems to work. There are no numbers from a real screen yet.

`poisectl debug dump` says which one draws, under `backend.renderer`: `asked_for`, `active`,
`device`, and `why_not` when Vulkan was asked for and GLES draws.

## When Vulkan becomes the default

Not in 0.9. It becomes the default when every row is met; until then `auto` is GLES. Numbers come
from paired, alternating runs with the GPU clock recorded, never from two different days.

| What | Met when | State |
| --- | --- | --- |
| GPU time | edge, with a wallpaper, 1, 10 and 40 windows: no scene slower than GLES | met on 24 Dec 2026: 0 to 9 % fewer GPU cycles in twelve cases; 40 windows, whose clock varied, to be measured again |
| CPU time | the same runs: no scene with more CPU time than GLES | no scene clearly worse, but a wide spread; to be measured again |
| GPU memory | every MB beyond GLES explained, and the kernel's count at most 10 % above | met on 24 Dec 2026: below GLES at the peak and 12 s after the last upload, with 1, 10 and 40 windows (98 against 106 MB with 1). Just after a scene with 1 window 11 % above, 19 MB of that upload memory that goes 10 s later |
| Real use | three normal days with sleep, lock, replug and the big screen: no error, no fallback, no lost flip in the log | first night without errors, without sleep |
| Waking | the first frame after dark screens is no slower than with GLES | 0.35 s of drawing after 9 hours, once |
| Fallback | a Vulkan that cannot start, and one that fails while it draws, end in GLES | tested on the virtual card, to be run again on the final build |
| Way back | `--renderer gles` and `renderer = "gles"` in `config.toml`, and a switch without a log-out | works |

"Slower" and "more" mean beyond the spread of the paired runs. A normal day has at least a few hours
of use with a sleep, a lock and an unlock, and on at least one of them the big screen is plugged in
again.

One difference stays in Vulkan's favour: when the desktop is hidden it lets go of the clients'
buffers it has imported, so that a wake need not bring them back. GLES cannot: Smithay keeps
imported dmabufs in a cache of its own for as long as the client has them, and offers no way to
empty it.

Poise sets `ANV_DEBUG=no-slab` for itself, not for apps. Intel's driver otherwise packs small
allocations into blocks of 2 to 8 MB that stay almost empty, 30 to 50 MB in all. The numbers above
are from Mesa 26.3.2. The drivers of 26.2.6 and 26.3.1 know the option too. A Mesa that does not
know it skips the name without a word (`parse_debug_string`; tried with a name that does not
exist), and the memory is then back where it was.

The change of the default is then a commit of its own. It also changes the text above, SETTINGS.md,
ARCHITECTURE.md and `poise --help`.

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
  `POISE_VULKAN_FAIL=start|frame|lost` forces each failure.
- `dev/try-vulkan.sh` opens a Vulkan session in a window. `POISE_TEST_RENDERER=vulkan` runs the
  drawing harness tests on it.
- `cargo bench -p poise-bench --bench baseline -- --renderer compare` prints both side by side: see
  [PERFORMANCE.md](PERFORMANCE.md).

The Mesa of the dev shell must be close to the system's, or GPU tests crash in the system's GBM.

The landings and what the drivers offer are in [vulkan-plan.md](history/vulkan-plan.md).
