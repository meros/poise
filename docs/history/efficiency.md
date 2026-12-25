# Efficiency plan: 10x faster, 5x lower memory

The owner's goal: "Make Poise run super efficient. Measure and make it 10x faster and 5x lower memory."
This document defines what that means in numbers, how each number is measured, and the ordered work that
should get there. It was written from reading code, docs and the recorded numbers only; nothing was built
or profiled for it. The comparison runs against sway, niri and Hyprland on the real screen
([COMPARE.md](../COMPARE.md)) become the external starting point when they exist.

Reference: main `2044023` (landings A and B, step 7a's "no change, no rebuild"), counts from
[baselines/v0.8.json](../baselines/v0.8.json) (recorded on `583b923`, blur on). That file is stale for
`pointer_1000hz/40` instructions and `tiled_resize_40hz/40` allocations and instructions (main is 20 to 33 %
higher, per the goal lead, 2026-12-22): the starting point is the lead's latest re-record, then M's own
`v0.9.json` on main as it stands when M starts. The targets below are relative (10x) to that starting point
where it differs from the table.

## 1. What the targets mean

### CPU: "10x faster"

A uniform 10x is not meaningful everywhere: idle is already 0 wakeups, and one pointer motion with one
window is 23 k instructions, close to the floor of Smithay's dispatch. The target is therefore stated per
scene, on the scenes that scale with windows, plus the real screen.

| Metric (compositor thread, per step) | Today (v0.8.json) | Target | Source |
| --- | ---: | ---: | --- |
| `tiled_resize_40hz/40` instructions | 71.5 M | ≤ 7 M | baseline bench |
| `tiled_resize_40hz/40` scene rebuilds | 41 | ≤ 2 | baseline bench |
| `client_commit_60hz/40` instructions | 1.63 M | ≤ 160 k | baseline bench |
| `client_commit_60hz/1` instructions | 164 k | ≤ 55 k (3x) | baseline bench |
| `workspace_switch/40` instructions | 3.84 M | ≤ 400 k | baseline bench |
| `pointer_1000hz/40` instructions | 302 k | ≤ 40 k | baseline bench |
| `pointer_1000hz/1` instructions | 23 k | ≤ 15 k (floor) | baseline bench |
| Renderer CPU per frame, 40 windows, blur on | not measured | 10x lower than first recording | new GLES bench (M1) |
| Idle wakeups / 30 s | 0 | stays 0 | baseline bench |

"Allocations per step" fall with the instructions and are gated the same way; the target is ≤ 1 allocation
per pointer motion and ≤ 20 per client commit at any window count.

On the real screen (`dev/compare`, eDP-1 2880x1800@120): compositor CPU ms/s, GPU busy ms per presented
frame, and wakeups/s for `scroll`, `video`, `float-move`, `blink` and `callbacks`, both `poise` and
`poise-fx`. Target: at or below sway in each of `poise`'s cells, and at or below Hyprland in each of
`poise-fx`'s; where tonight's run shows Poise more than 10x above the best of the three, the 10x is
measured against tonight's Poise number. Package power (`BAT0/power_now`) on `static`, `blink` and
`video`: within the spread of sway.

Times are not gated (this laptop's spread is 20 % to several hundred %, see [PERFORMANCE.md](performance-diary.md));
instructions and counts are. Wall time per frame is reported beside them from quiet runs only.

### Memory: "5x lower"

Memory is the whole private footprint, because on this laptop's integrated GPU (xe) GPU memory is system
RAM and Poise's GPU memory is about ten times its CPU RSS:

> footprint = PSS (smaps_rollup) + Swap (smaps_rollup) + private GPU memory (DRM fdinfo:
> `drm-total-gtt` + `drm-total-vram` − `drm-shared-*`, i.e. buffers not exported to or imported from clients)

One reading of the installed build (`poise-0.2.0 --drm`, not main; DP-3 4K plus eDP-1, 38 min up):
PSS 49 MB, Swap 122 MB, private GTT about 886 MB, so about **1.05 GB**. Of the swap, about 81 MB is cold
heap. The **target is ≤ 210 MB** in the same state, measured at:

- startup (first frame shown),
- 10 and 40 windows (the baseline client, 1440x900-ish shm buffers, plus one dmabuf client),
- blur and glass on and off,
- after 1 hour of a scripted mix (open/close, resize, workspace switch, overview, captures),
- VmHWM (peak) reported beside each.

Per-part targets, so that each landing knows its share: private GPU ≤ 160 MB on one 2880x1800 output with
effects on (≤ 100 MB with effects off); heap ≤ 30 MB resident with no cold swap growth over the hour;
file-backed RSS is shared libraries (LLVM, gallium) and the binary and is reported but not targeted beyond
the binary-size item.

The same fields are read for sway, niri and Hyprland in `dev/compare`, so "5x" also has an outside reference.

## 2. Measurement work first (landing M)

Today's tools cannot see most of the above:

- The baseline bench runs headless with the `RecordingBackend`: **no GL calls are made**, so renderer CPU
  (text shaping, graph compile, blur passes, uploads) is invisible to it. It also draws on every dispatch,
  where DRM draws at most once per vblank, so its frame counts per step are higher than on hardware.
- Neither the bench nor `dev/compare` measures PSS, swap, VmHWM or GPU memory; `dev/compare` reads VmRSS
  at start and end only.

Items:

| # | Item | Measured by | Risk |
| --- | --- | --- | --- |
| M1 | GLES bench mode: the same scenes with the GLES renderer on a surfaceless EGL context (real render node when present, llvmpipe otherwise), counting renderer instructions per frame on the compositor thread | new `--renderer gles` in `benches/baseline` | low; llvmpipe numbers are CPU only, real-GPU numbers are reported but not gated |
| M2 | Memory in the bench: live heap bytes and peak heap from the counting allocator, PSS/Swap/VmHWM from smaps_rollup at the end of each scene | baseline bench, new metrics gated at +10 % | low |
| M3 | Memory in `dev/compare`: smaps_rollup (Pss, Swap), VmHWM, and DRM fdinfo memory keys (`drm-total-*`, `drm-shared-*`, `drm-resident-*`) at the start, each minute and the end of every scene | `results/*.json`, `report.sh` columns | low |
| M4 | GPU memory from inside: a `poisectl debug gpu-memory` that sums Poise's own FBO, texture, pool and cache sizes by kind (scene, pyramids, glass, snapshots, mipmaps, groups, client textures) | IPC | low |
| M5 | Soak scene: 1 hour of scripted use in headless+GLES, memory sampled each minute, fails on growth of the last 30 min above 5 % | bench `--soak` (not in the default run) | low |
| M6 | Vblank-paced headless option, so frames per step match DRM | bench flag | low |
| M7 | `open_close` scene: open one window and close it again at 1, 10 and 40 windows (today every window opens during setup, so map, first configure, settle and unmap are never measured): instructions, allocations, scene rebuilds and configures per open and per close, plus the open latency (key to first frame showing the window) | baseline bench, gated like the others | low |

Then record `baselines/v0.9.json` (counts, renderer counts, memory) on main before any change, in the
lead's baseline slot.

## 3. The targets, ordered

Found by reading. Gains are estimates unless a count is quoted; "guess" marks the weaker ones.

### Loop and scene: a commit and an ack cost their own nodes, not the desktop (landing L, step 7b)

0. **No full reconcile on every frame of an open or close transition.** Measured by M
   (`baselines/v0.9.json`): one window open at 40 windows costs 113 M instructions and 45 scene
   rebuilds, a close 103 M and 44, about 2.5 M per rebuild: the look reconciles the whole desktop
   on each of the ~36 frames of the 250 ms transition (`reconcile_if_changed` treats "something
   moves" as changed). An animation of one window should advance that window's nodes (springs in
   the scene graph, or a per-item animation pass in the look) without rebuilding the rest. Target:
   `window_open/40` and `window_close/40` from about 110 M to under 15 M, and the same for any
   transition (focus fade, workspace slide). First item of step 7b, ahead of item 8. Risk:
   medium (the look's open/close/crossfade state lives in the reconcile pass).
   Step 7b is expected to reach 45 to 55 M of that (measured on its branch: open 111.8 M → 56.9 M,
   close 102.1 M → 54.3 M): the look skips windows at rest, the paint order reuses unchanged
   nodes and shares clip stacks, and a cheaper fingerprint replaces SipHash. What is left of the
   way to 15 M is per-frame work over every node that 7b does not remove: the damage diff over all
   nodes, the render graph built again each frame, and `expand_damage_for_region`, which is
   quadratic per blurred window (8.6 % of an open frame after 7b). That is landing **F**
   (incremental frame) below, a landing of its own.
1. **Batch configure acks into one pass.** `state.rs:5121` sets `world_changed` on every ack and
   `state.rs:5154` calls `sync_scene` inside the commit handler, so a tiled resize with 40 windows runs 41
   full reconciles, paint-order rebuilds and damage diffs per step. Set a dirty flag in the handler; the
   pass at the end of the dispatch (`drm/mod.rs:2288`, `headless.rs:150`) does it once. This is step 7's
   "batch acks of one layout change into one settle" rule. Gain: resize/40 41 → 1–3 rebuilds, 71 M → about
   7–10 M. Measured: `tiled_resize_40hz` instructions and rebuilds. Risk: medium (first-commit fallback in
   `mark_surface_damage` and popup placement read the scene inside the dispatch).
2. **Paint order keyed on the graph only.** The cache key (`poise-scene/src/graph.rs:826`) includes the
   surface generation, so every buffer commit rebuilds the paint order, and the rebuild allocates per node:
   `children.clone()` plus a sort (`graph.rs:1142`), `ancestor_clips.clone()` (`:1121`), `input_region`
   clones. `commit_damage_diff` (`:839`) then builds two `BTreeMap`s over all nodes. Fix: look buffers up
   when drawing, keep a surface→nodes index for damage, share clip stacks (`Arc<[ResolvedClip]>`), keep
   children sorted on insert/z change, diff only dirty nodes, and drop the two SipHashes in `cache_key`
   (their setters already bump the generation). Gain: commit/40 1.63 M → about 0.2–0.4 M, allocations
   380 → < 60. Risk: medium (renderer reads `node.buffer`; goldens must stay identical).
3. **`sync_scene` O(1) when nothing changed.** Every dispatch, pointer motion included, deep-compares all
   containers in `DesktopCache` (strings included), runs `Presence::styles` (twice, also in
   `configure_sizes`), builds the frozen `BTreeSet`, hashes `surface_facts` twice (`reconciler.rs:1133`,
   `state.rs:2022`), and walks all nodes in `has_active_animations` 4–6 times per iteration. Fix: revision
   counters on `WmState`, the look and presence; an animating-node count kept by `SceneGraph`;
   `surface_facts` once. Also `reconciler.rs:811` and `:1494` call `get_mut` before checking for a change
   and so bump the generation on every reconcile with a preview or view node. Gain: pointer/40
   302 k → about 60 k. Risk: low–medium.
4. **Per-commit work over all surfaces.** `prune_unused_textures` (`state.rs:1348`) builds a `HashSet` of
   every live buffer and retains 5 maps on each commit; `sync_subsurface_tree` (`:3988`) allocates and scans
   all subsurfaces; `sample_shm_edge_color` (`state.rs:4849`) takes about 576 samples into a `BTreeMap` on
   every shm commit, only for a crossfade that may never happen. Fix: replace only this surface's previous
   id; sample the edge lazily when a crossfade starts (as dmabuf does). Gain: commit/1 164 k → about
   60–100 k (guess: the edge sample alone 30–60 k). Risk: low.
5. **Frame callbacks once per output per frame.** `visible_surfaces_on_output` (`state.rs:1091`) builds 2–3
   HashSets and runs twice per frame, plus per presenter in `next_wakeup` and the idle callback timer;
   headless calls `with_states` on every surface twice per iteration (`state.rs:1245`). Fix: compute once
   per output per paint list; keep a set of surfaces waiting for a callback, filled by commits. Gain: about
   10–15 % of a 40-window commit. Risk: low.
6. **One hit test per motion.** Motion hits the mode stack, the hovered tab (`state.rs:4197`) and again in
   `rebase_pointer` (`state.rs:4267`, whose Arc compare also misses after every commit). Gain: 20–30 % of
   pointer cost (guess). Risk: low.
7. **Focus and workspace changes.** The AI timeline (`ai_bridge.rs:221/272` → `timeline.rs:240`) deep-clones
   all WM containers on every workspace, layout or move event even with no AI client; the foreign-toplevel
   list clones every title and app id (`desktop_compat.rs:268`); `Desktop::placement` is a linear search, so
   `configure_sizes` is O(n²); `reconcile` clones `layer_effects` each call. Fix: capture only with a
   subscriber or on a revision change, diff the foreign-toplevel list, index placements. Gain: ws_switch/40
   allocations 1288 → about 600, instructions toward the 400 k target together with 2–3. Risk: low.

8. **First configure clones the WM per open (conditional on M7).** `fix/v0.8-tile-at-map` (`831ec91`)
   works out a new window's first configure in `preview_open` (`poise-shell-i3`) by cloning `WmState` and
   `World` once per open: O(windows) memory traffic per map, unmeasured. If M7 shows it matters (more than
   about 10 % of an open at 40 windows), replace it with a WM query that inserts into and lays out only the
   target workspace, or keep an unmapped window as a hidden leaf that layout skips. The author of that branch
   knows that code. Measured: `open_close` instructions and allocations. Risk: low–medium (the first
   configure must equal the size the window gets once mapped; the tile-at-map tests decide).

### GPU and heap memory (landing G)

Sizes for one 2880x1800 output: F16 full target 41.5 MB, RGBA8 20.7 MB. At 4K: 66 MB and 33 MB.

8. **Blur pyramids are allocated eagerly, in F16, at 5 levels**, even with blur off (`gles/pool.rs:124-215`):
   27.6 MB per output (44 MB at 4K). Allocate on first blur, to the configured pass count, in RGBA8 (the
   blur reads an RGBA8 copy anyway). Gain 14–28 MB per output. Risk: low.
9. **Full-size effect targets that are never freed.** Band-save is a full F16 target for thin bands
   (41.5 MB), the snapshot another 41.5 MB, glass sharp/frost/frost-wide 3 × 20.7 MB, xray 20.7 MB. Only a
   VT switch frees them (`release_rebuildable`). Fix: band-save sized to the band, snapshot and band-save
   sharing one target, glass and xray at half resolution, everything lazy freed after N idle frames.
   Gain: up to about 150 MB per output with effects on. Risk: medium (blur edges, partial damage).
10. **Mipmap cache bounded by count, not bytes.** `MAX_MIPMAP_CACHES = 32` F16 Lanczos pyramids
    (`gles/mod.rs:1683-1815`, `pool.rs:19`), about 6.9 MB each for a 1440x1800 window, never evicted while
    idle: after one overview up to about 220 MB stays. Fix: byte budget (16 MB), age eviction, RGBA8 levels.
    Risk: low.
11. **Output pools never evicted.** `schedule_output_eviction` is called only from a test
    (`offscreen.rs:1267`), and `OutputPoolKey` includes the output origin, so moving an output, changing
    mode or scale leaves a ~130 MB pool behind (up to 16). Fix: key without origin, evict on output change.
    Risk: low.
12. **Offscreen group FBOs** (F16) never shrink and are reallocated on each size change, so a resize
    animation creates and destroys one per frame (`gles/mod.rs:1660-1680`). Fix: size classes, idle
    eviction, byte cap. Risk: low.
13. **Client shm textures per `wl_buffer`.** One texture per live buffer (`nested.rs:130-215`), damage-only
    upload only for the same buffer id, so a double-buffered shm client holds 2–3 full textures; textures
    of windows on hidden workspaces are kept (`state.rs:1350-1367`). Fix: one texture per surface for shm
    (as wlroots), with damage upload; drop shm textures of windows hidden for more than a few seconds (the
    client still has the buffer; re-upload on show). Gain: about 10 MB per 1440x1800 shm window per extra
    buffer. Risk: medium (release timing).
14. **Heap fragmentation.** About 104 MB heap with most of it cold against a 220 MB peak: large transient
    buffers (wallpaper `image::open` plus `to_rgba8`, two full copies, `gles/mod.rs:430`; shm fallback
    decodes, `state.rs:4793`; capture frame clones) land on the brk heap once glibc's mmap threshold has
    grown. Fix: mimalloc as the global allocator (or `malloc_trim(0)` after startup, reload and capture);
    decode and downscale the wallpaper to the output size on a thread. Gain: about 50–90 MB of anonymous
    memory and swap. Risk: low.
15. **Smaller retained copies.** AI `session_last_frames` (`ai_bridge.rs:137`) keeps a full RGBA copy per
    watching session per window (33 MB per 4K window); the glyph atlas keeps a 4 MB CPU mirror per renderer
    (`font.rs:519,568`). Fix: hash plus thumbnail; drop the mirror or use R8 for mono glyphs. Risk: low.

### Renderer CPU and GPU (landing R)

16. **Text is shaped on every draw.** Each `DrawOp::Text` builds a new cosmic-text `Buffer` with advanced
    shaping every frame and every damage slice (`font.rs:696`, `:779-846`, from `gles/mod.rs:3000`), and a
    truncated title reshapes log2(len) more times. Fix: cache the laid-out glyph run by
    (text, font, size, max width). Gain (guess): 20–100 µs per title per frame, several ms per frame at 40
    windows; likely the largest renderer CPU item. Risk: low.
17. **Blur is redone every frame and once per damage slice** (`gles/mod.rs:3326-3398`, `kawase_blur` at
    `:3136`, band save at `:3265-3300`): 7 target switches per blurred window at 3 passes, up to 8 slices.
    Non-xray blur is never cached; the xray cache key clones every op below the blur twice per frame
    (`:1129`, `:1838`). Fix: blur once per window per frame over the union of slices; cache by backdrop
    damage; hash the xray key instead of cloning. Gain: about 8x fewer blur passes on multi-slice frames,
    near zero blur work for pointer and commit frames over a static backdrop. Risk: medium.
18. **Graph compiled up to 3 times per frame** (`scanout.rs:994`, `:1142`, `:1164`), each time allocating
    Vecs, HashSets and BTreeMaps (`graph.rs:540-549`) and cloning colour descriptions and text strings;
    `collect_subsurface_group_ops` (`graph.rs:1451`) is O(windows × nodes); damage slices are not merged,
    so overlaps are drawn twice and each slice walks all ops again; custom passes call
    `glGetUniformLocation` with a fresh CString per uniform per frame (`gles/mod.rs:1874`, `:1966`);
    `draw_surface` sets 4 redundant `TexParameteri` (`:2683`). Fix: compile once and reuse buffers, merge
    slices into disjoint rects (or one box when cheap), cache uniform locations and texture parameters.
    Gain (guess): 1.5–2x renderer CPU at 40 windows. Risk: low.
19. **A full-size F16 scene target plus a present pass every frame**, even with no blur, glass or group on
    screen (`gles/mod.rs:983-998`, `:1220-1287`): each damaged pixel is written in F16, read back and written
    again. Fix: for SDR outputs with no backdrop reader, draw straight into the swapchain with buffer-age
    damage (sRGB view for linear blending); keep F16 for HDR and effects. Gain: −41.5 MB per output, guess
    2–3x less GPU bandwidth on full-frame animation, 1–2 fewer flushes per frame (the llvmpipe wakeups of
    `blink`). Risk: medium–high (blend output must match goldens; framebuffer-fetch path at `:168`).
20. **Per-buffer keys on dmabuf.** Every dmabuf commit gets a new `buffer_id` (`state.rs:3676`), so caches
    keyed by it (mipmaps, edge colour with a `ReadPixels` stall at `gles/mod.rs:2809`) miss every commit.
    Key by surface. Also cache scanout framebuffers instead of `add_framebuffer` each frame (guess). Risk: low.

### What landing G did, and what moved to G2

Landed in G:
- **8, 9 (part):** blur and glass targets (sharp, frost, the Kawase pyramid) are made the first time a
  frame on that output draws blur or glass. The wide frost is made only for liquid glass. Xray, snapshot
  and band-save targets were already made only when needed.
- **9, 11, 12 (part):** a target that no frame on its output needed for 10 s is freed, and so is the pool of
  an output that has not drawn for 60 s. Offscreen group slots at the end of the list are freed after
  10 s unused. Freeing happens inside frames that draw anyway, so it never wakes the loop. With blur on
  any visible window or the lock screen, nothing is freed.
- **10:** mipmap pyramids are freed after 10 s unused and kept under a 64 MiB byte budget. A pyramid that any
  output drew in its last frame, or in the last second, is kept over the budget, so an overview on two
  outputs does not rebuild its pyramids every frame (`tests/gpu_reuse.rs`).
- **14 (part):** the loop gives freed heap back to the system (`malloc_trim`) once, 10 s after activity
  stops; the bench counts that wakeup as `idle/N/wakeups_settling`.
- **22:** the DRM path probes Vulkan only when Vulkan is asked for.

Measured on the GPU, with a 2880x1800 panel and a 2560x1440 external screen, blur on both:
- GPU memory: 218.3 MiB on main, 184.4 MiB with G (−15 %). Main held a wide frost copy on each output,
  101.5 MiB of copies against 67.7 MiB now.
- Making the blur targets again after an idle spell: a full redraw at 2880x1800 takes 6.4–6.6 ms instead of
  6.3–6.5 ms. No frame where they were made again was slower than the ordinary frames.
- Larger savings come when blur is not drawn: other outputs' pools, effects that are off.

Not done:
- 13: the audit was wrong; shm textures are already reused per surface (`can_reuse`).
- 15, 21, 23, and the wallpaper's downscaled decode.

**G2 (with R):**
- Scene targets in RGBA8 (or RGB10_A2 / sRGB8_A8) for SDR outputs: −34 MiB here. Check banding and the
  exact client colours first.
- The frost copy at half resolution: about −25 MiB. Compare blur and glass side by side at scale 1.5 and 2.
- The full redraw with blur at 2880x1800 (R): 6.4 ms under load, 2.49 ms median on the quiet
  machine, about 15 % of the 16.7 ms frame at 60 Hz (the session's rate today) and 30 % at 120 Hz. The scene target format moves it by at most
  3 % (`full_redraw_with_blur_by_scene_target_format`), so G2's format is chosen for memory and
  banding.

### What step 7b (landing L, first part) did, and what moved to its second part

Landed, measured at 40 windows with the recording renderer against `baselines/v0.9.json`:
- **0:** in a frame where only the clock moved, the look skips each window at rest (`at_rest`): it
  must have been drawn before, with no open, show, crossfade, view or hiding ghost running and no
  reveal waiting, and with its visibility unchanged. That last condition matters because a fading
  space's opacity is a spring in the scene. The paint order reuses the resolved entry of a node
  whose revision and inherited values are unchanged (`node_revs`, the surface store's `rev`).
  Clip stacks are shared (`Arc<[ResolvedClip]>`). Children that are already sorted are walked
  without a copy. The damage diff runs once per frame, not after the look as well. SipHash gave way
  to `Fingerprint` for the paint-cache key, the damage fingerprints, `surface_facts` and the
  per-frame surface sets. `Fingerprint` mixes fully: a bijection per word, then murmur3's finaliser;
  its tests change many fields at once and check avalanche. A debug build rebuilds the paint order
  in full on every frame and asserts that the result is the same. Two look tests compare every
  frame of an open, a close and a switcher fade against a full pass. `window_open` 111.8 M →
  58.0 M (−48 %), `window_close` 102.1 M → 53.8 M (−47 %), allocations −46 to −49 %.
- **1:** a commit or configure ack that changes the world sets `scene_sync_pending`. The full pass
  runs once after `dispatch_clients`, so the acks of one layout change cost one pass.
  `tiled_resize` 84.1 M → 30.7 M (−63 %), scene syncs 44 → 6, allocations −61 %.
- **4 (part):** the edge-colour sampler buckets its samples with one sort, not a `BTreeMap`.
- `client_commit` −30 %, `pointer` −12 %, `workspace_switch` −13 % from the paint order and hashing
  above.

### What step 7b part 2 did, chosen by a profile of the GLES path

Profiled on the laptop's iris at 40 windows, with start-up cut out. A GLES open was 181 M
instructions: the driver (libgallium) 59 %, Poise 27 %, libc 12 % (mostly Poise's allocations).
Shader compiles happen only at start-up. The driver's share follows from Poise's GL calls: 150 to
300 draws per frame, most frames full redraws, each draw with its program, a dozen uniforms and
the state uploads they cause. So the order put GLES items first:
- **A, a GL state cache** (`gles/state_cache.rs`). `UseProgram` and `Uniform*` calls that would set
  the value already in place are skipped. Uniform values are kept per (program, location) across
  frames; only Poise sets uniforms on its programs, and a deleted program or a new pipeline
  forgets them. The current program is kept only within one entry into Poise's GL code. A debug
  build checks the cache against `glGet` after every frame, and `tests/gl_state_cache.rs` compares
  cached and uncached frames pixel for pixel on llvmpipe and on the render node. GLES open and
  close −13 %, commit −12 %.
- **B, `expand_damage_for_region` in one pass: tried, and moved to F.** Growing the damage inside a
  blurred region as one rectangle (bounding box plus reach) made GLES open −22 % at 40 windows,
  because the frame drew fewer slices. But at 10 windows it was +50 % and at 1 window +25 %: the
  coarser damage drew more there. The baseline gate caught it, and a hybrid (precise up to 8
  rectangles) did not fix 10 windows. F needs a damage policy measured at 1, 10 and 40 windows.
- **C (part), the damage diff by position.** The snapshot is a list in paint order. When the same
  nodes are drawn in the same order, they pair up by position, with no lookup by id. Commit −15 %,
  allocations −21 %.
- **D, scans kept until something can change them.** `has_active_animations` keeps its walk over
  every node's springs until the generation or the tick count moves. The headless and nested
  backends' `has_pending_frame_callbacks` keeps its walk over every surface until a commit, a
  callback sent or a surface gone. Pointer −39 %.

Dropped, too small in the profile to matter: `update_heights` (0 %), `prune_unused_textures`
(0.1 %), more work on the edge sampler (0.14 %), and the hit-test cache (0.04 %; step 8 owns
`last_hit`). Item 8: M7 gave no reason for it.
Moved to F: patching the cached paint order in place on a buffer commit, with buffers looked up
when drawing. A surface's subsurfaces are expanded during the walk, so a commit can change how
many entries there are; that needs the incremental frame.

### Step 7b against v0.9 at 1, 10 and 40 windows

Instructions per event, `baselines/v0.9.json` as landing G recorded it against the recording
after step 7b part 2, both with `--runs 3`. The owner usually has fewer than 40 windows, so from
landing F on, the headline number is GLES at 10 windows, with 40 as the stress case.

| Scene | 1 window | 10 windows | 40 windows |
| --- | --- | --- | --- |
| `window_open` | 6.57 M → 4.74 M (−28 %) | 26.38 M → 13.37 M (−49 %) | 111.81 M → 52.32 M (−53 %) |
| `window_close` | 4.87 M → 3.58 M (−26 %) | 22.92 M → 11.70 M (−49 %) | 102.06 M → 48.16 M (−53 %) |
| `tiled_resize_40hz` | – | 8.28 M → 4.48 M (−46 %) | 84.08 M → 29.91 M (−64 %) |
| `client_commit_60hz` | 172 k → 147 k (−15 %) | 483 k → 317 k (−34 %) | 1.69 M → 1.01 M (−40 %) |
| `pointer_1000hz` | 25 k → 21 k (−14 %) | 75 k → 48 k (−36 %) | 369 k → 208 k (−44 %) |
| `workspace_switch` | 552 k → 506 k (−8 %) | 1.35 M → 1.17 M (−13 %) | 3.96 M → 3.30 M (−17 %) |
| `gles_window_open` | 18.71 M → 14.82 M (−21 %) | 48.94 M → 33.73 M (−31 %) | 235.21 M → 150.04 M (−36 %) |
| `gles_window_close` | 13.78 M → 12.01 M (−13 %) | 43.67 M → 31.08 M (−29 %) | 218.03 M → 140.44 M (−36 %) |
| `gles_tiled_resize_40hz` | – | 8.44 M → 5.45 M (−35 %) | 77.80 M → 32.71 M (−58 %) |
| `gles_client_commit_60hz` | 1.27 M → 1.23 M (−3 %) | 1.94 M → 1.70 M (−13 %) | 3.99 M → 3.01 M (−25 %) |
| `gles_workspace_switch` | 2.75 M → 2.68 M (−3 %) | 3.83 M → 3.50 M (−9 %) | 7.54 M → 6.40 M (−15 %) |

Allocations per open: 3.6 k → 3.0 k at 1 window, 9.4 k → 5.5 k at 10, 30.0 k → 13.4 k at 40. At
1 window most of a GLES frame is the driver's fixed work per frame, which only landing R changes.

### A step of a held window: what is left, from reading the code (not yet from a profile)

`perf/drag-step` takes the desktop build, the plan build, the configures and the look's pass out of a drag step. What still runs each step, with N windows open and one held (its nodes: group, blur, shadow, ring, surface; more with a halo or a badge). The first profile decides the order; none of the costs below is measured.

| Work in a step | Grows with | A held window needs | Cut |
|---|---|---|---|
| Paint order (`SceneGraph::paint_order_and_damage`): walks all nodes, clones every `ResolvedNode` out of the cache into a `Vec`, copies that into an `Arc<[_]>`; and for each group with a corner clip a `Vec` and an `Arc` for `ancestor_clips`, also for windows at rest | nodes; allocations grow with N | its own 5 entries, at the same places in the same list: order, visibility and what the others inherit do not change | Resolve only the touched nodes and write them into the kept list. Falls back to the walk when anything but a rect of a leaf or of its window group changed. `rebase_pointer` holds a `Weak` to the list, which would force a copy: let it compare `rebuilds` instead. A see-through tile looks different while something lies under it (landing c1), so the short way is only for a window that is above every tile, before and after |
| Damage diff (`commit_damage_diff`): a new `Vec` of all nodes, compared with the last | nodes | old and new bounds of its 5 entries | Follows from the row above: the same list of touched entries gives the damage, and the kept snapshot is written in place |
| `sync_layer_visibility`: a `Vec` of all layer surfaces | layers | nothing | Compare first, collect only what differs |
| `sync_subsurface_rects`: a `Vec` of all subsurfaces | subsurfaces | those of the held window | Compare first, as above; with `dt` above 0 it runs twice |
| `sync_popup_rects`, `sync_ime_popup_rects`: an ordered `Vec` when there are popups | popups | those of the held window (usually none: a drag starts outside them) | Leave, unless the profile shows it |
| `DesktopCache`: compares containers, workspaces, metrics and styles; no allocation | N | knowing that nothing else changed | A revision in `WmState` would replace the comparison, but its fields are public and every writer would have to count it. Last resort |
| Plan: the shell and the engine each compare all windows; no allocation | N, small entries | one frame | Leave, unless the profile shows it |
| `surface_facts`: three map lookups for each window, twice a step (the look, the foreign-toplevel key) | N | nothing | Keep it by `SurfaceStore::generation` and the look's bindings |
| `hash_layer_effects` inside `cache_key`, once per question about the scene | layer materials | nothing | Hash when they are set |
| `RenderGraph::compile`: culling, passes and ops for the output | nodes on the output | the ops that touch the damage | Belongs to the draw split of landing R/F (its own thread): ask first |

Expected order: paint order and damage diff first, together, since they are the only two that allocate with N. Then the two `Vec`s in the engine, then the hashes.

### The drag shortcut: paint order and damage diff patched (`perf/drag-shortcut`)

The first two rows above. The scene keeps a journal of the nodes changed since the paint order was
made, with the height, parent, children and visibility each had before. When only such nodes
changed (no node added, removed or moved to another parent, the same overrides, layer effects and
surfaces), `SceneGraph::patch_paint_order` resolves each changed subtree again, from what its
ancestors pass down, and writes it over its own entries of the kept list, in place. The damage diff
then compares those entries alone and writes them into its snapshot. A held window, floating or a
carried tile, is one subtree of five or so nodes. Whatever else changed builds the list anew, as
before: a node that changed its height, its children or whether it shows, a buffer commit, more than
64 changed nodes, or an override that hides the base layer. The x-ray tiles' content below depends on
the whole list: after a patch it is worked out again for every tile (a scan of the list's rects), and
the tiles whose share changed are written as changed entries too. `rebase_pointer` compares the count of builds and patches, not the list's
address, which a patch keeps.

Checked: in debug builds every patch is compared with the full walk. `poise-render/tests/drag_patch.rs`
gives two scenes the same random changes (moves, opacity, height, visibility, commits, clips, windows
opened and closed), one patching and one always walking, and compares paint order, damage and render
graph after each frame, and with GLES the pixels, also against a full redraw. In the harness, every
step of a floating drag and of a carried tile patched (`counters::PAINT_PATCHES`, 40 of 40).

Measured once, in a release build of the test's scene without the bench (one held window among N
with a blur, shadow, ring and surface each), per step: paint order and damage diff 1.2 µs → 1.2 µs at
1 window, 6.6 µs → 1.7 µs at 10, 20.6 µs → 1.9 µs at 40. `RenderGraph::compile` of the same scene took
0.3, 2.7 and 8.9 µs: at 10 windows and more it is now the larger part, and keeping the graph between
frames is the next step for a drag (culling changes as the window uncovers others, so a kept graph
needs its culling done again). The bench numbers wait for the round after 0.9.0.

The render graph is kept too (`poise_render::KeptGraph`, used by the headless and DRM backends). The
compile walks the paint order through one emitter per node and records, for each entry, its
operations, passes, damage growths, the clip after it, and what culling reads of it. A frame whose
paint order was only patched writes the changed entries again in place. Culling is decided again,
front to back, only for entries that changed or that meet what a changed entry hid or read before
or after, and that grows as decisions flip. The damage growths are replayed over the frame's damage.
An x-ray blur of the output stays with the entry that drew it (the first part of a window), and
culling is decided again where "an x-ray blur is drawn in front" flips, which keeps what is not part
of a window behind it. It compiles in full for direct scanout, a changed overlay set, an x-ray pass
that changes its blur or its entry, an offscreen group, a
mipmapped clone, an entry whose number of passes changes, other caps, and paint orders shorter than
12 entries (one or two windows), which compile faster than they patch. Debug builds compare every
patched graph with a full compile; the random test draws its patching scene through a kept graph.
Measured once, same scene, scene and graph together per step: 1.65 → 1.65 µs at 1 window, 7.8 → 3.4 µs
at 10, 29.3 → 4.3 µs at 40.

The first bench run (25 Dec, `--runs 3` against v0.9.json) showed no gain: instructions per drag
frame within ±5 % of v0.9 at every size. The shortcut never fired there (0 patches in 150 frames):
the edge look gives every tiled window with blur an x-ray backdrop, and both the paint-order patch
and the kept graph then gave up, while the test scenes had no such tiles. Both now patch with x-ray
tiles (above), and so that a shortcut that never fires cannot pass again: the bench records
`paint_patched` and `graph_patched` (patches per frame) for every scene and panics when a drag
scene with 10 windows or more has none; the harness drags over the edge look's blurred tiles
(`a_drag_over_blurred_tiles_patches_the_paint_order_and_the_graph`, which fails with 0 of 60
patched when x-ray tiles turn the patch off); and the random scenes have x-ray tiles. In a quick
recording run at 40 windows every drag frame patched, and instructions per event against the
first run were 1.36 M → 0.88 M (floating_drag) and 2.18 M → 1.51 M (tiled_drag). The comparison
with v0.9.json and e472c9f7 at `--runs 3` waits for its slot.

Patching more also showed that a changed entry which stops taking part in culling (it no longer
shows) kept its old culled flag; it drew nothing either way, but the graph's count of culled nodes
differed from a full compile, which the debug comparison caught.

### Process and binary (in landing G)

21. Release profile: `codegen-units = 1`, `incremental = false` for release, fat LTO evaluated against
    thin; `panic = "abort"` only if nothing relies on unwinding (check `catch_unwind` users first). A few %
    CPU and 20–30 % smaller binary (31.8 MB file, 16.8 MB `.text`).
22. The DRM path probes a full Vulkan device at startup when the renderer is `Auto` (`drm/mod.rs:351`) and
    then uses GLES: skip it unless Vulkan is asked for. Tens of ms and ICD pages (guess).
23. Feature-gate the winit and X11 backends out of the DRM binary where packaging allows; store the MCP
    tool definitions as static JSON text instead of a 475 KB `json!` expansion; compile glass, xray and
    Lanczos shaders on first use.

Not targets (checked): logging is `info,smithay=warn` with no spans in hot paths; counters are atomics;
sway IPC encodes once per event and returns early without subscribers; the font database is mmapped and
loads off the main thread; xcursor loads only needed sizes; WM undo history and AI rings are bounded.

## 4. Landings

Each is finished end to end: code, tests, goldens unchanged (or changed on purpose and reviewed),
`just baseline --runs 3` against the new baseline, `dev/compare --vkms --quick` as a smoke test, the docs
of the touched parts, and the before/after numbers in [PERFORMANCE.md](performance-diary.md).

| Landing | Items | Expected result | Main risk |
| --- | --- | --- | --- |
| **M: measure** | M1–M7, then record `baselines/v0.9.json` | Renderer CPU, heap, PSS, swap and GPU memory visible and gated; real-screen memory columns in `dev/compare` | none to behaviour; bench time grows (keep the default run ≤ 15 min) |
| **L: loop and commit (step 7b)** | 1–8 (8 only if M7 says so) | resize/40 ≤ 10 M, commit/40 ≤ 400 k, pointer/40 ≤ 80 k, ws_switch/40 ≤ 1.5 M, allocations −60 % | ordering inside a dispatch; coordinate with step 7's owner and any thread in `state.rs` |
| **G: memory** | 8–15, 21–23 | private GPU memory −60 to −80 %, heap −50 MB, binary −25 % | blur/glass quality, shm release timing |
| **G2: target formats** | scene targets RGBA8 or 10-bit for SDR, frost at half resolution | GPU memory −60 MiB more on two outputs with blur | banding, exact colours, blur look (pictures for the owner) |
| **F: incremental frame** | blur damage growth that is fast and still precise (step 7b part 2 tried one rectangle per region: −22 % at 40 windows, +50 % at 10), paint order patched in place on a buffer commit (buffers looked up when drawing), damage diff over dirty nodes only, render graph kept between frames and patched, fewer draws and program switches per frame (batching) | `window_open/40` and `window_close/40` about 50 M → under 15 M on the recording renderer, the rest of item 0's target. Judged on Poise's own share: of a GLES open (about 153 M after 7b), roughly half is the driver working for Poise's GL calls, which only fewer calls reduce. Estimate: one landing the size of L | goldens and damage edges under blur; it needs a damage-correctness test that compares against a full redraw |
| **R: renderer** | 16–20 | renderer CPU per frame −5x at 40 windows with blur, GPU bandwidth −2x, fewer flushes | goldens (item 19), blur edges (item 17) |

Order (set by the goal lead, 2026-12-22): M, then G (about 1 GB on this laptop is the largest single
win, and its items are mostly low risk), then L (its open and close transition first), then G2 with R, then F. L is step 7b, owned here by agreement with the step-7 owner (2026-12-22). It is
named "Step 7b" in [ENGINE_AND_SHELL.md](engine-and-shell-steps.md) (after "Step 7a") when it lands. Its
conditions: start from main after all of step 6 (6a's stack); the hit-test work (item 6) goes through step
6's input seam in `poise-shell-i3` (`ShellI3::route_key`, `shell.route_input`), not the old backend paths;
7a's rules stay (a commit that changed nothing skips the look; `look_animating` / `look_settling` keep the
loop awake; frame callbacks only to drawn surfaces); gated on the baseline counts, with deliberate
improvements re-recorded. The full settle rule (every affected client acks and commits before the layout
applies) is step 7c and the step-7 owner's, unless batching the acks makes it fall out; then L takes it
after telling that thread. Everything starts after step 6 (landing C in the v0.8 queue) and never-stretch,
which both change `state.rs`. R comes last because item 19 carries the most golden-frame risk and builds
on G's pool changes. After each landing, check the table in section 1; a second pass of L and R closes what
is left, with the profiles of the new benches (perf record on the GLES bench) choosing the items.

## 5. What could make the targets wrong

- Renderer cost is unmeasured today; once M1 exists it may dominate, which would move R before G.
- The memory reading is one sample of an older build with two screens. The 1.05 GB may be lower on main
  or higher after an overview; M3 and M4 replace it with real numbers.
- 10x on `client_commit_60hz/40` needs the frame itself (render graph and present) to be near-constant in
  windows; items 2, 5 and 18 together are what gets there, and the GLES bench decides whether they are enough.
