# Vulkan on the real screen: parity and plan

Status 2026-12-23: V1 to V4 are written; V5 (the real screen) is next. The owner asked for the Vulkan renderer to be finished: `--renderer vulkan`
(and `renderer` in the config) draws the screen, on DRM and nested, with the same picture and features
as GLES. Read from the code on main `b9d3c181`; "probed" marks what was run on the laptop.

## Rules

- `auto` stays GLES until the owner changes it, with numbers in front of them. Nothing on GLES's path
  pays for Vulkan: no probe, no device, no loader mapped, no extra work per frame.
- A Vulkan that cannot start, or that loses its device, ends in GLES by itself, never in a black screen.
- `poise-host` stays without GPU code. No Vulkan or GBM device lives on the shared KMS file.
- Every landing passes the pixel comparison against GLES below.

## Decision: draw with graphics pipelines, from the GLES shader sources

Until V1 the Vulkan renderer was a compute renderer: one dispatch per draw (per *glyph* for text), a full
barrier after each, and its own copies of the shaders. Those copies are why it fell behind. V1 replaced it:

- **One shader source.** `build.rs` takes the GLSL ES sources in `src/shaders.rs` as they are, rewrites the
  header, uniforms and bindings, and compiles them with `glslangValidator` (nixpkgs `glslang` 16.6.0, a
  build tool the flake already had; nothing of it is in the runtime closure). The three shaders that read the
  framebuffer do it through `subpassLoad`. A change to a GLES shader then reaches Vulkan too, and a new
  uniform is a field the Vulkan renderer must set before it compiles. No `.spv` file is checked in, and
  nothing is compiled from source at run time: every pipeline is made when the renderer starts.
- **The same quads, blending and scissors as GLES.** Transforms, clips and partial damage carry over, and
  overlapping draws need no barrier. Only the exact sRGB blend of translucent clients reads its
  destination, with `dynamicRenderingLocalRead` (probed: Intel and Lavapipe both have it).
- **sRGB scene targets work.** G2's `sRGB8_A8` can be blended into as a colour attachment, but cannot be
  a storage image (probed on both drivers), so a compute renderer could not match G2 directly.

- **One set of rules for what is drawn again.** `src/damage.rs`, `src/geometry.rs` and `src/targets.rs`
  hold what decides a partial frame, where things land, and which target formats and budgets apply. Both
  renderers use them, so they cannot drift apart. `vulkan/pool.rs` holds what each output keeps between
  frames.

What Vulkan cannot take over: `CustomPass` shaders arrive as GLSL text at run time, and Vulkan would need
a compiler in the process. Nothing outside the tests registers one today. A frame with such a pass is
reported as unsupported instead of being drawn wrong.

## Parity before V1

V1 closed every row of the first table except the custom pass. V2 closed the rows for partial damage,
several outputs and GPU memory in the second. V3 gives the renderer what the rows for client shm, client
dmabufs, screen buffers and fences need; the backend uses it from V4 on. A dmabuf with an implicit
modifier stays refused, since Vulkan cannot import one.

"Missing" means the op is skipped or drawn wrong, not refused.

| Render graph | GLES | Vulkan |
| --- | --- | --- |
| Solid, outline | any transform, rim light | axis-aligned only: transforms are ignored |
| Text | one draw per run, colour emoji, configured size | one dispatch per glyph, emoji in the text colour, configured size ignored |
| Surface | transform, viewport crop, fill key, sRGB blend, colour management; a dark box when the texture is missing | no transform, nothing when the texture is missing |
| Resize crossfade | also samples the edge colour of dmabufs | no transform, no sampled edge colour |
| Subsurface group under a rounded clip | drawn once through the clip | **missing**: the group is not drawn |
| Overview thumbnails (Lanczos pyramid) | cached | **missing**: plain bilinear |
| Blur, x-ray blur, shadow, liquid glass | regional, x-ray cached | whole output for every blur, no cache |
| Clip, occlusion, direct-scanout pass | yes | yes |
| Custom pass | yes | counted, not drawn; stays unsupported |
| Wallpaper, software cursor | yes | **missing** |
| Last pass: tone map, PQ, dither | dithers for 8 and 10 bits | no dither; floats and RGBA8 only |

| Backend | GLES | Vulkan |
| --- | --- | --- |
| Client shm | partial uploads, texture reuse | full RGBA8 upload that stalls the queue |
| Client dmabuf (modifiers, YUV) | yes | **missing** |
| Screen buffers (GBM, dmabuf) | yes | **missing**: only readback to memory |
| Fences | finish fence to KMS, buffers held until read | **missing**: waits on the CPU for every frame |
| Partial damage, buffer age | yes | **missing** |
| Several outputs | a target pool per output | one set, reallocated when the size changes |
| GPU memory | effect targets on demand, freed after 10 s; G2 formats | everything allocated up front, 32-bit float output too |
| Frame limits | none | 256 uniform slots and 1024 descriptor sets, then an error |
| Screencopy, screenshots | yes | **missing** |
| VT switch, memory in swap | releases and restores | **missing** |
| GPU reset | not handled | not handled |

These belong to KMS, not to the renderer, and stay shared: direct scanout, overlays, the cursor plane,
variable refresh, rotation, the commit with its in-fence, and the HDR metadata.

## What the drivers offer (probed, Mesa 26.3.2)

- **Lunar Lake (`xe`), Vulkan 1.4:** XR24, XB24, XR30, XB30 and RGBA16F can be sampled and drawn to in
  linear, tile-4 and `4_TILED_LNL_CCS`, the modifier the screen uses. NV12 and P010 can be sampled. It has
  dmabuf import, sync_file semaphores, foreign queue ownership and dynamic rendering local read.
- **Lavapipe:** the same extensions, linear only. So vkms can drive the whole path without a GPU, if
  dumb buffers import; V4 checks that first.

Rules from the specs that shape the code. The valid-usage text of each call is read when it is written:

- An imported image uses `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` with explicit plane layouts whose
  `size` is 0. It always gets a dedicated allocation, which Intel's compressed modifiers require.
- Planes that share one buffer (compare the inode, not the fd) are one import with offsets. Planes in
  different buffers need a disjoint image, which Mesa's Intel driver refuses for multi-plane formats with a
  modifier: such a buffer is refused, as an import that fails.
- An fd belongs to Vulkan only after a successful import. Import a duplicate, and close it on failure.
- Client and screen buffers pass through `VK_QUEUE_FAMILY_FOREIGN_EXT` on the way in and out, in layout
  GENERAL outside. That layout is the convention of Mesa and wlroots, not a rule of the spec. A target that
  keeps its old pixels must never be acquired from UNDEFINED.
- A sync_file is imported into a semaphore as a temporary payload; the wait covers all stages, since it
  orders the ownership transfer. An export comes after the submission that signals, resets the semaphore,
  and may return -1, which means done.
- NV12 and P010 are two images over one dmabuf, brightness and colour, that the shader reads and converts
  in BT.601 narrow range with the colour in the middle: what Mesa's GLES does when nothing else is said.
  `build.rs` makes these variants of the client shaders. `VkSamplerYcbcrConversion` was tried first and
  cannot do it: Intel has no conversion for P010 at all, and Lavapipe none with the colour in the middle.
  A shader that reads other textures too (resize crossfade, glass over a client) gets an RGB copy, made
  once a commit.
- Vulkan does no implicit sync. The first submission that samples a commit's dmabuf waits for the sync_file
  the kernel exports for it (`DMA_BUF_IOCTL_EXPORT_SYNC_FILE`, READ). When that fails, the CPU waits for
  the buffer, for a second at most. No read fence is put back: the backend keeps the `wl_buffer` until the
  frame's own fence, so the client cannot write earlier. A screen buffer waits for all its users and gets
  our fence as its write fence, for readers that are not handed it.

## Frames in flight

The CPU does not wait for the GPU between frames (`vulkan/recorder.rs`).

- One timeline semaphore counts submissions. Command buffers, uniforms and staging memory belong to a
  submission and are used again when the count has passed it. The CPU waits for the oldest only when eight
  are in flight.
- What a frame no longer needs is retired with the number of the last submission that may use it, and
  destroyed when that one is done.
- Client uploads are recorded apart and go ahead of the next submission, together with it. A frame that
  fails half way does not lose them.
- A commit gives one of a client's few dmabufs a new id. The image is found again by the kernel's inode, the
  offsets and the format, and an unused one is dropped after ten seconds.
- After a failed submission the renderer says so and draws nothing more. V5 makes a new one.

## In the backend

Vulkan is looked at only when `--renderer vulkan` or the config asks for it. `auto` is GLES and maps no
Vulkan loader.

- **Choice at start.** The renderer runs on the DRM render node the session uses, so client buffers and
  screen buffers are on the same GPU. It must draw one test frame. When anything fails, the session goes on
  with GLES, the log says why, and `poisectl debug dump` has it under `backend.renderer` (`asked_for`,
  `active`, `device`, `why_not`).
- **Captures.** Screenshots and screencopy go through one trait, `CaptureRenderer` in
  `poise-backend/src/renderer.rs`, with a GLES and a Vulkan side. A Vulkan capture has targets and readback
  memory of its own, so it does not disturb the damage history of the output it shows.
- **Nested window.** Vulkan draws into GBM buffers with `render_to_dmabuf`, the call V5 uses for the screen.
  The window's own GLES context only copies them. Without a GPU the copy goes through memory. A frame that
  fails while running is logged and the window keeps the last one.
- **DRM.** `GpuDevice` keeps its GLES renderer and may have a `VulkanScene` beside it, which then draws the
  screens and captures and takes the clients' uploads. Before it is used it draws into one GBM buffer of
  every format and layout the screens may get. Screen, client and capture buffers are limited to what both
  renderers can use, so GLES can take over at any frame. A GPU without a render node (vkms) gets Lavapipe
  when its GL is software too, else GLES.
- **A failed frame** ends that renderer, whatever the error was: `replace_vulkan` starts a new one, uploads
  what the clients show and draws the same frame in full. A second failure within a minute leaves GLES
  drawing until Poise ends. Closing windows whose client has gone lose their last picture. The dump counts
  `vulkan_failures`.
- **Away from the screens** (VT switch, suspend) Vulkan frees what it can make again, as GLES does. On
  return the restore thread also submits to the Vulkan queue, so the drawing thread does not wait for the
  kernel to bring that memory back.
- **Tests.** `POISE_VULKAN_FAIL=start` or `=frame` forces a failure at start, `=lost` one in every
  renderer's 31st frame. `dev/run-vkms.sh -- --renderer vulkan` checks each. `dev/try-vulkan.sh` opens a
  Vulkan session in a window, and the ignored harness test `vulkan_window_gpu` does so on a real GPU without a
  screen. `POISE_TEST_RENDERER=vulkan` runs the
  harness tests that draw on Vulkan.

## Landings

Each lands alone, leaves GLES untouched, and can be the last one.

| | What | Where | Needs |
| --- | --- | --- | --- |
| **V1** | Shared shaders, graphics pipelines for every op, text batches, frame resources without fixed limits. The compute shaders go. Compared with GLES on every golden scene | `poise-render/src/vulkan`, `build.rs`, tests | nothing |
| **V2** | Partial damage, buffer age, several outputs, x-ray cache, pyramids, on-demand targets, G2's formats and half-resolution frost | the same | R with G2 on main, to match it |
| **V3** | Rendering into and sampling from dmabufs, YUV, partial shm uploads, sync_file in and out, frames in flight | the same | V1 |
| **V4** | The backend draws through one interface with two implementations. `--renderer vulkan` works offscreen and nested; fallback at start; screencopy and screenshots | `poise-backend`: nested, screencopy, `state.rs` texture maps | V2, V3, step 8 phase B |
| **V5** | DRM: Vulkan draws the swapchain and KMS waits on its fence. Fallback at start and after a lost device, VT switch, memory release, HDR10, `poise-host` takeover. Proved on vkms | `poise-backend/src/drm` | V4, R, the HDR and variable refresh landings |
| **V6** | Measurements (`just baseline --renderer compare`, [PERFORMANCE.md](PERFORMANCE.md)), a `poise-try` recipe for the owner, then the question about the default | bench, docs | V5 |

**Memory of blur and glass.** Both renderers size these targets with `poise-render/src/targets.rs`: each
holds the part of the output's texel grid that a frame reads. `tests/region_targets.rs` draws every frame
with both and requires the same picture, the same bytes and no new targets while glass moves.

**Order with the rest of Poise.** V1 after step 7c. The Mesa bump after R and G2. V2 to V6 after efficiency
F, and V5 also after the HDR and variable refresh landings.

**Stop points.** After V1 the renderer is honest and tested, but not on screen. After V4 it works in a
window. V5 is the goal. If V5 measures worse than GLES, it stays opt-in and the numbers say so.

**How V5 reaches the screen.** The GBM swapchain, the framebuffers and the commit do not change. The
renderer gets a dmabuf and returns a sync_file, as GLES does today, so the presenter stays the only one.
The Vulkan driver opens the render node itself, so nothing of it is on the host's KMS file. A takeover
is then the same as with GLES: the old framebuffer stays up until the first new commit.

**Fallback.** At start: the instance, device, required formats and one test frame into a swapchain buffer
must succeed before Vulkan is chosen; otherwise GLES starts and the log and `debug dump` say why. While
running: a lost device drops all Vulkan state and builds it again once; a second loss within a minute
goes to GLES for the rest of the session. Client textures are imported again from the buffers Poise still
holds. Tests force each of these failures through an environment variable.

## Proof

- **Pixels, every landing:** `tests/support/mirror.rs` draws each golden scene with both renderers on the
  software drivers and compares the images directly; `tests/vulkan_parity.rs` adds each kind of op and pass
  by itself, at scales 1, 1.5 and 2. Per channel of 255, a pixel may differ by 2, or by 4 under blur, glass
  or shadow. At most 0.1 % of the pixels may be beyond that, none by more than a fixed ceiling, and they
  must be scattered: a connected area of them is something drawn differently. An opaque client at its own size
  keeps its pixels to within one step, which is what the last pass dithers by on both renderers.
  Two cases have their own bound, with the reason in the test: blur grain, whose hash turns one float step in
  the coordinate into an unrelated value, and a linear scRGB signal, where the half-float scene rounds light
  far beyond white in steps of up to 12 of 255.
- **Damage:** a partial frame is within one step of a full redraw on Vulkan alone, and matches GLES at
  buffer ages 0 to 3 under the pixel rule. The mirrored tests draw with the damage and age GLES gets.
- **Correct use:** the tests run with the Khronos validation layer, synchronisation checks included, and
  fail on any message.
- **Screen path:** `dev/run-vkms.sh` and `run-vkms-hosted.sh` with `--renderer vulkan`, and with each
  forced failure.
- **Cost beside GLES,** at 1, 10 and 40 windows on the GPU: instructions and allocations per event, CPU and
  GPU time per frame, missed refreshes, heap, PSS and GPU memory, start-up time, and recovery time after a
  reset. The metrics are prefixed `vulkan_` and do not gate until the owner decides. No win is assumed:
  the likely ones are steadier frame times and recovery after a GPU reset.
- **The real screen** is the owner's to check, with a recipe that includes the way back.

## When Vulkan becomes the default

The owner wants Vulkan as the default in 0.9, if it still wins after a few normal days. It wins when
every row is met; until then `auto` is GLES. Numbers come from paired, alternating runs with the GPU
clock recorded, never from two different days.

| What | Met when | State |
| --- | --- | --- |
| GPU time | edge, with a wallpaper, 1, 10 and 40 windows: no scene slower than GLES, after GLES gets its own fix for the blended background | without a wallpaper 14 to 29 % less, before that GLES fix |
| CPU time | the same runs: no scene with more CPU time than GLES | to be measured with a wallpaper |
| GPU memory | every MB beyond GLES explained, and the kernel's count at most 10 % above | 138.5 against 116.1 MB with 1 window |
| Real use | three normal days with sleep, lock, replug and the big screen: no error, no fallback, no lost flip in the log | first night without errors, without sleep |
| Waking | the first frame after dark screens is no slower than with GLES | 0.35 s of drawing after 9 hours, once |
| Fallback | a Vulkan that cannot start, and one that fails while it draws, end in GLES | tested on the virtual card, to be run again on the final build |
| Way back | `--renderer gles` and `renderer gles` in the config, and a switch without a log-out | works |

"Slower" and "more" mean beyond the spread of the paired runs. A normal day has at least a few hours of
use with a sleep, a lock and an unlock, and on at least one of them the big screen is plugged in again.

One difference stays in Vulkan's favour: when the desktop is hidden it lets go of the clients' buffers it
has imported, so that a wake need not bring them back. GLES cannot: Smithay keeps imported dmabufs in a
cache of its own for as long as the client has them, and offers no way to empty it.

The change of the default is then a commit of its own.

## Open

- The flake's Mesa and the system's must be close: a different Mesa next to the system's GBM backend crashes, so
  GPU tests in the dev shell need the same version. Both are 26.3.2 since `chore/mesa-26.3`. The recorded
  baselines do not depend on it: the benchmark and the packaged Poise draw with the system's Mesa.
