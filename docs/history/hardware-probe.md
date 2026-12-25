# Hardware notes: the dogfood laptop

A read-only probe of the machine Poise is first run on as a real session. It was taken on
2026-12-18 with `nix run nixpkgs#drm_info`, `/sys/class/drm` and `lspci`, with no DRM master
needed. Run `drm_info` again after a kernel/Mesa bump or a dock change and update this page.

## GPU

| | |
|---|---|
| Device | Intel Core Ultra 200V (Lunar Lake) Arc Graphics 130V/140V |
| Kernel driver | `xe` 1.1.0 (Intel Xe2 Graphics), **not** `i915` |
| Nodes | `/dev/dri/card0` (primary), `/dev/dri/renderD128` (render) |
| GPUs | **one** (`boot_vga=1`), so there is no hybrid/multi-GPU path on this host |
| Atomic KMS | yes (`DRM_CLIENT_CAP_ATOMIC`, universal planes) |
| Caps | `ADDFB2_MODIFIERS=1`, `SYNCOBJ` + `SYNCOBJ_TIMELINE=1` (explicit sync OK), `ASYNC_PAGE_FLIP=1`, `ATOMIC_ASYNC_PAGE_FLIP=1`, `CRTC_IN_VBLANK_EVENT=1`, `TIMESTAMP_MONOTONIC=1`, `PRIME=3` |
| Cursor | `DRM_CAP_CURSOR_WIDTH/HEIGHT = 256`; `CURSOR_PLANE_HOTSPOT` **not** supported (irrelevant: no virtualized driver) |
| Max FB | 16384 × 16384 |
| CRTCs | 3 (object IDs 152, 272, 392); every encoder can drive every CRTC (`possible_crtcs = {0,1,2}`) |
| Planes | 18: per CRTC 1 primary + 4 overlay + 1 cursor |

## Connectors

| sysfs name | Type | State at probe | Panel / monitor | Modes of note |
|---|---|---|---|---|
| `eDP-1` | eDP | connected | OLED, 14 inch | 2880×1800 @ **60** (preferred) and @ **120**; `vrr_capable=1`; `panel orientation=Normal` |
| `DP-3` | DisplayPort **MST** (`PATH=mst:405-1`) | connected | a 4K screen | 3840×2160 @ 60 (preferred), down to 640×480 |
| `DP-1`, `DP-2` | DisplayPort (SST, USB-C/TB) | disconnected | | |
| `DP-4`, `DP-5` | DisplayPort MST | disconnected | | |
| `HDMI-A-1` | HDMI-A | disconnected | | |

At the time of the probe, sway (VT1) drove DP-3 on CRTC 152 and eDP-1 on CRTC 272 at 60 Hz, with
XRGB8888 in `I915_FORMAT_MOD_4_TILED_LNL_CCS`.

## Formats and modifiers

The primary planes advertise (`IN_FORMATS`) `I915_FORMAT_MOD_4_TILED_LNL_CCS` (`0x0100000000000010`)
plus the usual `4_TILED` and `LINEAR` sets. Formats include `XRGB8888`/`ARGB8888`/`XBGR8888`/`ABGR8888`,
the 10-bit `2101010` set, FP16 `16161616F`, and YUV (`NV12`, `P010`, …) for overlay video.
The cursor planes take `ARGB8888` linear, up to 256 × 256.

## What the backend would have tripped on, and what changed

| Risk | Status |
|---|---|
| **Swapchain modifiers.** The old `select_swapchain_format` always appended `Linear`, even when the plane or GLES did not list it, and its fallback mixed `Invalid` with `Linear`, which GBM rejects. On Xe2 the result depended on luck. | Fixed: `choose_swapchain_format` (`crates/poise-backend/src/drm/scanout.rs`) offers GBM only the plane ∩ renderer modifiers, with `Linear` last and only if both sides have it. The implicit fallback is `[Invalid]` alone. Unit-tested with the LNL CCS modifier. The chosen format is logged as `selected KMS swapchain format` and shown in `poisectl debug dump`. |
| **DP MST dock.** MST connectors (DP-3..5) are created and destroyed on dock hotplug, so their object IDs change. | Covered: hotplug rescans on udev `Changed`, and connectors that left the resource list are torn down. Shakedown item: unplug and replug the dock. |
| **Lost page flips.** A GPU reset, a resume race or an MST link retrain can drop the flip event, and with `vblank_pending` stuck the output froze for good. | Fixed: the flip watchdog (`FLIP_TIMEOUT` = 500 ms) resets the surface, counts `flip_timeouts` and logs an error. `DrmEvent::Error` is now an `error!` with a running count instead of a silent `warn!`. Only the lost flip is handled: a GPU reset that loses the GL context is not recovered. |
| **Multi-GPU.** Client textures go only into the primary GPU's renderer, so driving a secondary GPU's connectors would render with foreign GL textures. | Guarded: connectors on non-primary GPUs are skipped with one warning. This host has a single GPU, so nothing changes here. Real multi-GPU support is future work. |
| **120 Hz eDP.** `select_mode_index` takes the preferred mode, which is 60 Hz. | By design. To get 120 Hz, set `output eDP-1 mode 2880x1800@120Hz` in the config. |
| **VRR.** eDP is `vrr_capable`, but the backend never set `VRR_ENABLED`. | On by default while something fullscreen covers the output, see [Variable refresh rate](#variable-refresh-rate). Not yet confirmed on this screen. |
| **HiDPI.** 2880×1800 on 300 mm is about 244 dpi. | `resolve_output_scale` picks a fractional scale; set `output eDP-1 scale 2` (or 1.75) to pin it. |

## Variable refresh rate

`output <name> adaptive_sync off|fullscreen|on` (config file, reload and runtime):

| Value | Meaning |
|---|---|
| `fullscreen` | The default where the output has `vrr_capable`: only while something fullscreen covers it, not on the lock screen or during a workspace slide. |
| `on` | As in Sway: all the time, on the desktop too. |
| `off` | As in Sway: never. |

An output without VRR stays at its fixed rate whatever the config says; only a runtime `on` for it is an
error. Here that means eDP-1 can use it and DP-3 cannot: xe refuses VRR on DisplayPort MST.

`get_outputs` reports `adaptive_sync_status: enabled` while the rate really varies, so with the default
it is `disabled` on the desktop. wlr-output-management reports whether VRR is allowed, so that a client
can turn the default off. `poisectl debug dump` has `adaptive_sync`, `vrr_active` and `vrr_refused`.

Why not the whole desktop (owner's choice, 2026-12-23, from reading; not measured here):

- Frames on a desktop are rare and uneven, and the panel falls to its lowest rate (30 Hz on eDP-1) between
  them. That is the usual cause of brightness flicker on OLED.
- xe turns panel self refresh off while VRR is on (`_psr_compute_config` in `intel_psr.c`, 7.3.8).
- Mutter also allows it only under a fullscreen surface. KWin has an automatic mode besides always;
  Hyprland and niri can limit it to fullscreen or chosen windows. Sway has per-output on and off.

What follows from the rule:

- The mode's rate is the fastest: 30-60 Hz in eDP-1's 60 Hz mode, 30-120 Hz in its 120 Hz mode.
- A pointer move over moving fullscreen content goes out with the content's next frame, or after 33 ms.
  Over still content it goes out at once.
- A fullscreen window that stands still (a terminal, a paused video) still has VRR on, so it can flicker
  and gets no self refresh. `adaptive_sync off` is the way out.
- If KMS refuses VRR, or a frame fails with it on, the output goes on at the fixed rate. Entering
  fullscreen never causes a modeset for it.

## HDR on the built-in panel

**HDR leaves eDP-1 black. Keep it off** (the default). `output eDP-1 hdr on` still turns it on. Tried twice on
2026-12-23 with kernel 7.3.9 (`xe`): black for as long as HDR was on, and back when it went off. Parked by the
owner the same day; the cause is not known.

**To get the picture back:** from a terminal on another screen, `poisectl output eDP-1 hdr off`. With no other
screen, Ctrl+Alt+F3: Poise turns HDR off before the text console shows. Run
`poisectl -s <socket> output eDP-1 hdr off` there before you go back (the socket is
`$XDG_RUNTIME_DIR/sway-ipc.*.sock`), because Poise turns HDR on again when you return. Remove `hdr on` from
the config too, if it is there. The same can happen on other laptops whose panel is eDP 1.5 with an Intel GPU.

What was read (panel registers over AUX, as root):

| Register | SDR | HDR on | Meaning |
|---|---|---|---|
| `0x700` | `06` | | eDP 1.5 |
| `0x721`, `0x734` | `82`, 496 nits | the same | The kernel sets the level through the VESA luminance control |
| `0x340`, `0x341` | `01`, `77` | the same | The panel also has Intel's HDR interface: PQ decode, BT.2020, level in nits |
| `0x344` | `10` | `10` | There: level over AUX on, PQ decode off |
| `0x354` | 0 | 0 | There: the level, in nits |

With HDR on, the kernel accepted everything and logged no error: 10 bits, `XR30` in `4_TILED_LNL_CCS` at full
size on the primary plane, pages flipping.

**Hypothesis, not proven, and weaker after the trial:** the kernel uses Intel's HDR interface only up to
eDP 1.4b (`intel_dp_aux_init_backlight_funcs` in `intel_dp_aux_backlight.c`; the same in drm-tip on
2026-12-23), so on this panel nothing turns PQ decode on or sets the level there. But
`dev/hdr-panel-trial.sh` wrote both while HDR was on (200 nits, then `0x344` = `93`), the panel read them
back, and it stayed black. So these registers alone, written late, are not enough. They may have to be set
during the mode set, or the cause is another.

- **Ruled out:** link bandwidth (SDR already runs 10 bits).
- **Unlikely:** panel self refresh (off in SDR; not read in HDR), a wrong metadata blob (its values follow
  the EDID, from reading the code), a night-light ramp (none was running at the second trial).
- **Ruled out on 2026-12-25:** our own 10-bit picture. `crates/poise-render/tests/hdr_gpu_readback.rs` draws
  on the real card, with GLES and with Vulkan, into an `XR30` buffer of every layout, `4_TILED_LNL_CCS`
  too, and reads the expected PQ codes back. It does not cover how the display engine reads the buffer.
- **Not special to Poise (reading the 7.3.9 source):** that the panel goes dark for the switch. A change of
  the HDR packets always forces a full mode set (`infoframes.enable` in `intel_pipe_config_compare`).
- **Seen elsewhere:** an HP Spectre with an Intel GPU and a Samsung OLED
  [goes black in GNOME](https://discussion.fedoraproject.org/t/black-screen-when-turning-on-hdr-in-gnome/160877)
  and works in Windows. So it may not be Poise.

Next, if this is taken up again:

1. Show HDR with plain sway on the same panel: `dev/hdr-control-run.sh`. It reads the registers under sway and
   under Poise. A picture with sway: the fault is in what Poise sets on the connector or the planes, and the
   two readings are the place to look. Black with sway too: the fault is in the kernel or the panel.
2. If it is the kernel, try one that uses Intel's HDR interface on eDP 1.5 while HDR is on, so the registers
   are set in the mode set. `enable_dpcd_backlight=3` does not get there: the version check stands before it.

## Re-probing

```sh
nix run nixpkgs#drm_info > /tmp/drm_info.txt   # human-readable
nix run nixpkgs#drm_info -- -j > /tmp/drm_info.json
for c in /sys/class/drm/card*-*; do echo "$c $(cat $c/status)"; done
```
