# Rendering

This page covers how a scene becomes pixels: the render graph, the two renderers that run it, how buffers
are shared with clients and the screen, and how to find out why a frame was slow. It is for work on
`poise-render` and on the parts of `poise-backend` that present frames.

- [The render graph](#the-render-graph)
- [Two renderers, one picture](#two-renderers-one-picture)
- [Choosing what draws](#choosing-what-draws)
- [Buffers and synchronisation](#buffers-and-synchronisation)
- [Memory](#memory)
- [Direct scanout](#direct-scanout)
- [Diagnosing slow frames](#diagnosing-slow-frames)
- [Parity tests](#parity-tests)

## The render graph

```mermaid
flowchart LR
    scene[Scene] --> plan{One fullscreen<br/>window?}
    plan -- yes --> kms[KMS]
    plan -- no --> effects[Small copies,<br/>blur, glass]
    effects --> main[Main pass,<br/>linear light]
    main --> encode[Encode for<br/>the screen]
    encode --> kms
```

For each screen and frame, `crates/poise-render/src/graph.rs` turns the scene into a list of passes that
either renderer can run:

1. **Planes.** A window that covers the screen may go [straight to it](#direct-scanout). The pointer has a
   hardware plane of its own. Single windows can go on overlay planes where the driver accepts them.
   `frame_plan.rs` decides it, and what is drawn instead when the card says no. It asks neither the card
   nor an app, so its tests are a table of cases and random desktops.
2. **Culling.** Windows behind opaque ones are left out, and so is everything outside the damage.
3. **Small copies, blur, glass and shadows** are drawn into targets of their own. The blur of a still
   wallpaper is kept.
4. **The main pass** draws the scene in linear light. See-through client content is blended in sRGB, as
   clients expect.
5. **The last pass** encodes for the screen and applies the night light.

The scene target has 8 bits per channel, stored as sRGB. While HDR or wide-gamut content is on the screen,
and for 10 seconds after, it has half floats. The delay keeps a video's overlays or a workspace switch from
making the targets anew each time.

**Damage** is what changed since the last frame, tracked per screen. It grows by the reach of any blur above
it, because a blur reads its surroundings. While a window is dragged, the graph of the last frame is patched
in place and not compiled again (`crates/poise-render/src/kept.rs`), and debug builds compare every patch with
a full compile.

A wallpaper that moves, such as a video, is behind everything. Its damage is only what shows of it between
the windows (`shown_below` in `crates/poise-render/src/graph/culling.rs`), and one that opaque windows cover
gets no frame callbacks, so its client rests. For that a window with round corners hides the rectangle
within them.

## Two renderers, one picture

Poise draws with OpenGL ES 3 or with Vulkan 1.3. Two renderers are worth their cost only if they cannot
drift apart, so they share everything that decides what a pixel looks like:

- **One interface.** `Renderer` in `crates/poise-render/src/renderer.rs` has what the compositor asks of either:
  take an app's picture, draw a frame into a buffer, read a picture back, free memory. What only one of them can
  do, such as GLES drawing into a window, is not in it. `crates/poise-render/tests/one_renderer.rs` asks the same
  of both.
- **One shader source.** Both use the GLSL in `crates/poise-render/src/shaders.rs`. For Vulkan,
  `crates/poise-render/build.rs` compiles it to SPIR-V, and no `.spv` file is checked in. A changed shader
  reaches both.
- **One set of rules.** `damage.rs`, `geometry.rs` and `targets.rs` in `crates/poise-render/src/` decide what
  is drawn again, where it lands and which targets it needs.
- **One comparison.** Every change passes the [parity tests](#parity-tests).

Two more rules keep them apart where they should be. Nothing on the GLES path pays for Vulkan: no probe, no
loader in memory, no work in a frame. And `poise-host` has no graphics code, so no Vulkan device lives on the
screen file that it shares.

## Choosing what draws

`--renderer auto`, the default, picks the graphics card's own Vulkan where it can do everything Poise needs,
and Vulkan on the processor (Mesa's Lavapipe, "software") everywhere else. GLES draws only when it is asked
for by name, until it is removed.

Vulkan needs version 1.3 with dmabuf import and `dynamicRenderingLocalRead`. At start Poise draws a test frame
in every format the screens may use, and takes a device only if that works. `auto` never takes the card that a
virtual machine passes on. [HARDWARE.md](../HARDWARE.md) says which graphics hardware is supported.

`poisectl debug dump` reports the result under `backend.renderer`: `asked_for`, `active`, `device`, `software`,
and `why_not` when something else draws than what was asked for.

### When something fails

`next` in `crates/poise-backend/src/recovery.rs` is this table, with a test for each row.
`dev/run-vkms-renderers.sh` plays the cases on a virtual card, and the login test in a virtual machine.

| What happens | What Poise does |
| --- | --- |
| The card's Vulkan cannot start | Draws in software |
| An error while drawing | Makes a new device of the same kind and draws the same frame again |
| The card fails again within a minute | Draws in software until Poise ends |
| Software cannot start, or fails again within a minute | Ends, and says why: the login screen comes back |
| A start with the card's Vulkan showed no picture | The next starts use software |
| Poise ended unexpectedly twice within 10 minutes | The next starts use software |
| `poise-host` gave up at a login | The login session starts Poise without the host, in software |

A driver that crashes or hangs takes Poise with it, and at the login nobody could then choose another
renderer. So a session on real screens notes on disk that the card's Vulkan is running, that a picture came,
and that it ended as it should. The note is `~/.local/state/poise/vulkan-<seat>.json`, and the next start reads
it (`crates/poise-backend/src/auto_renderer.rs`).

A refusal holds until the computer restarts or Poise is upgraded. If the start froze the whole computer,
software also draws for the next boot. Deleting the note makes the next start try the card again.

### Software on a real card

Nothing of the card's Vulkan driver is touched: it may be what crashed.

- **Loading.** The Vulkan loader asks every driver on the computer, and so runs the one that fails. Poise hands
  it Lavapipe alone (`VK_LUNARG_direct_driver_loading`, `crates/poise-render/src/vulkan/lavapipe.rs`).
- **The screens' buffers** are the kernel's "dumb" ones, which are linear and which the processor can write on
  every card (`crates/poise-buffer/src/dumb.rs`).
- **The apps** go on drawing with the card, and no app has to be told when software takes over while Poise
  runs. The processor reads the card's memory at under 50 MB a second, so the card's driver copies each
  picture first, through GBM (`crates/poise-render/src/card_reader.rs`). That took 3 ms for 2880×1800 on
  Intel's Lunar Lake. Where the driver copies nothing, apps are offered no buffers on the card, and draw into
  shared memory.

### Forcing one

While the file `~/.config/poise/no-vulkan` exists, `auto` means software. Poise looks for it at every start: a
login, a live switch and a restart after a crash. `--renderer vulkan`, or `renderer = "vulkan"` in
`config.toml`, wins over the file and over the note.

A `config.toml` replaces the sway config, so do not create one only to set the renderer.

## What is hidden is not drawn

Something that lies wholly behind opaque windows is left out of the frame, with both renderers
(`crates/poise-render/src/graph/culling.rs`). A window that fades from one opaque picture to another while it
changes its size counts as opaque too. Vulkan goes further: of a thing that is partly covered it draws only the
parts that show (`crates/poise-render/src/vulkan/frame/hidden.rs`). What glass or a blur reads is always there.

This matters most when a window changes its size. The clock of a laptop's GPU is low then, and the first frames
decide how soon the new picture shows. `the_first_frames_after_a_resize` in
`crates/poise-shell-i3/tests/pictures/gpu_passes.rs` measures them.

## Buffers and synchronisation

- **Import.** A client's dmabuf is imported with its explicit layout. A buffer with an implicit modifier, or
  with its colour planes in different buffers, is refused by the Vulkan renderer.
- **Ownership.** The buffer passes through `VK_QUEUE_FAMILY_FOREIGN_EXT` on the way in and out, in layout
  GENERAL outside. That layout is what Mesa and wlroots use, not a rule of the specification.
- **Waiting for the client.** Vulkan does not wait for a client's drawing by itself. The first frame that uses
  a buffer waits for the fence that the kernel exports for it.
- **Video.** NV12 and P010 are two images over one buffer that the shader converts, as Mesa's GLES does.
  `VkSamplerYcbcrConversion` is not used, because Intel's driver does not offer it for P010.
- **Matrix and range of a video.** They belong to each committed buffer: Vulkan gets a matrix as a push
  constant, GLES hints for the `EGLImage`, and a plane its `COLOR_ENCODING` and `COLOR_RANGE`. What an app does
  not say is BT.709 in narrow range, as in mutter and Weston, and in KWin for 8 bits; wlroots takes BT.601.
  The place of the colour between the pixels (chroma location) is accepted and not used: it is always read in
  the middle.
- **Frames in flight.** There are up to eight. A timeline semaphore counts them, and what a frame no longer
  needs is freed when its number has passed (`crates/poise-render/src/vulkan/recorder.rs`).
- **To the screen.** A finished frame gives a sync file, and the kernel waits for it before it shows the
  picture. The CPU waits for the GPU only to read a picture back, or when too many frames are in flight.

## Memory

- Targets for blur, glass and groups are made when needed and freed after 10 seconds without use. An output's
  pool goes after 60 seconds.
- Poise sets `ANV_DEBUG=no-slab` for itself, not for apps. Intel's driver otherwise packs small allocations
  into blocks of 2 to 8 MB. That suits a game with thousands of buffers, while a compositor with a few dozen
  leaves the blocks mostly empty. Other drivers do not read the variable.
- Without those blocks, each small allocation is a kernel object of its own. The Vulkan renderer therefore
  keeps small allocations it is done with, up to 1 MB each and 16 MB in all, for the next one of the same type.
  They are given back once the desktop has been quiet for 10 seconds.
- On a computer without a graphics driver Poise draws with Mesa's llvmpipe on two threads, because each of its
  threads wakes up for every frame. `LP_NUM_THREADS` overrides this. `--headless` and `--offscreen` leave
  llvmpipe's own default.

## Direct scanout

A client's buffer that goes straight to the screen costs no drawing at all. Poise tries it for every frame in
which one window is everything on the output:

- opaque, of the output's size and unrotated,
- in the output's colours,
- with nothing above it but the pointer, which has its own plane.

*Opaque* means a buffer format without alpha, or a client that declares the whole window opaque with
`wl_surface.set_opaque_region`, as Chrome and mpv do. The framebuffer then gets the same format without alpha,
so nothing shows through if the client was wrong. The kernel is asked with the frame itself and not before. If
it refuses, the same frame is drawn.

`poisectl debug dump` counts `direct_scanout_frames` for each output, and in `scanout_refused` the frames that
were drawn while something fullscreen filled the output, by reason. The health line in the log shows them as
`direct` and `fullscreen_drawn`.

| Reason | Meaning |
| --- | --- |
| `alpha` | The window has alpha and does not declare itself opaque |
| `subsurfaces` | The window has more than one surface, such as a video under its controls |
| `layer_surface`, `other_surfaces` | A notification, a volume display, an animation |
| `color` | The window's colours are not the output's; always so for an SDR window in HDR |
| `ramp_in_hdr` | The night light on an HDR output, which Poise applies while drawing |
| `size`, `rotated`, `turned_buffer`, `clipped`, `rounded`, `opacity`, `transform` | The window does not lie on the output one to one |
| `kms_test`, `framebuffer` | The card does not take the format, the size or the bandwidth |
| `video_coding` | The card cannot read a video with the matrix and range that its app names |
| `shm` | The window is drawn in shared memory |

The rest are in `ScanoutDemotionReason` in `crates/poise-render/src/graph/planes.rs`.

## Diagnosing slow frames

A frame that takes more than 0.25 s leaves two lines in the log.

**`slow frame`** says how long the frame took and in which step:

| Field | Meaning |
| --- | --- |
| `plan_ms` | Deciding what goes on which plane, with the render graph |
| `import_ms`, `draw_ms` | Taking in the apps' buffers, and drawing |
| `show_ms` | Asking the kernel to show it, as often as it took |
| `kms_ms` | All but importing and drawing |
| `bind_ms` | With Vulkan, all of the drawing |
| `driver_ms` | Time inside the graphics driver |
| `slowest_call`, `slowest_call_ms` | The longest call there |
| `slowest_import` | The program whose buffer took longest to import |
| `unfinished_clients` | Programs that were still drawing into a buffer that the frame shows; the GPU waits for them |
| `major_faults`, `memory_pressure_10s` | Whether memory had to be read back from the disk |

**`what held a slow frame`** says what the drawing thread waited for. A second thread looks at it every 20 ms
(`crates/poise-backend/src/drm/stall_watch.rs`):

| Field | Meaning |
| --- | --- |
| `waits` | The system call and the kernel function it slept in. For a lock, this is the function that wants the lock |
| `cpu_queue_ms` | How long it was ready to run and had no processor |
| `others` | After 0.6 s: threads of other programs that wait in the graphics driver too, or are ready at low priority. One of them may hold the lock |

With Intel's `xe` driver the calls are `ioctl d:0x41` (make memory), `0x45` (map it for the GPU), `0x46` and
`0x47` (make and drop a queue) and `0x49` (submit).

### Known causes

- **A screen that lights up.** The kernel takes a few tenths of a second to set the mode, and longer on a busy
  system.
- **Locks in the kernel's graphics driver.** Intel's `xe` has locks that all programs on the GPU share. A
  program of low priority can take one and be pushed off the processor, and Poise sleeps until that program
  runs again. A higher priority for Poise does not help, because it is asleep.
  - One lock is taken when memory that may be compressed is allocated (`xe_migrate_clear`).
  - Another is part of every submission (`xe_hw_engine_group_get_mode`), and other programs hold it while they
    make or drop a queue. Poise cannot avoid that one.
  - `crates/poise-render/tests/gpu_load.rs` reproduces both. This is also why tests that are not about the GPU
    [draw in software](TESTING.md#draw-in-software).
- **Graphics memory in swap.** The likely cause of the longest waits, up to 14 s. When the whole computer runs short of memory,
  `xe` writes graphics buffers to swap, those of Poise and those of apps. Before each submission it locks every
  buffer that Poise has imported, shown or not, and brings back what is in swap. While an app holds the lock of
  one of them, for instance because its own memory comes back from the disk, Poise waits
  (`drm_exec_lock_contended`; `folio_wait_bit_common` when Poise itself reads).
  - Poise therefore lets go of the buffers of windows that no frame shows: after 10 s when memory is short, else
    after 5 minutes (`unshown_kept` in `crates/poise-backend/src/renderer.rs`, only with Vulkan). A window that
    comes back costs one import of about 0.1 ms.
  - Windows that are shown can still hold Poise up. Less memory use by other programs helps. A limit on the group
    they run in should help too, because `xe` does this only when the computer as a whole is short of memory.
- **A busy computer.** A step can also wait in the kernel for a client's buffer to be imported
  (`synchronize_rcu`), or for memory.
- **The disk.** When a page of Poise's own memory has to be read back while the disk is busy, Poise waits for
  it.

For frames that are late rather than slow, see
[the smoothness counters](PERFORMANCE.md#is-motion-smooth-on-a-real-screen).

## Parity tests

- `crates/poise-render/tests/support/mirror.rs` draws every golden picture with both renderers, on software
  drivers, and compares them. A channel may differ by 2 of 255, or by 4 under blur, glass and shadow. At most
  0.1 % of the pixels may lie beyond that, scattered and below a fixed limit.
- `crates/poise-render/tests/vulkan_parity.rs` does the same for each kind of drawing by itself, at scales 1,
  1.5 and 2.
- All of them run with the Khronos validation layer and fail on any message from it.
- `POISE_TEST_RENDERER=vulkan` runs the harness tests that draw on Vulkan.
- `dev/run-vkms.sh -- --renderer vulkan` drives [virtual screens](TESTING.md#virtual-screens).
  `POISE_VULKAN_FAIL=start|frame|lost|crash|hang|crash-late` forces each failure, and
  `POISE_TEST_AUTO_SOFTWARE=1` lets `auto` take a software Vulkan.
- `cargo bench -p poise-bench --bench baseline -- --renderer compare` prints the cost of both side by side
  ([PERFORMANCE.md](PERFORMANCE.md)).

The Mesa of the dev shell must be close to the system's, or GPU tests crash in the system's GBM.
