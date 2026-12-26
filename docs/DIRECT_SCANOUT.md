# Direct scanout

A picture that goes straight to the screen costs no drawing at all. This page says when that
happens, how to see why not, and what is proposed for the cases left.

## When

The window must be the only thing on the output: opaque, of the output's size, unrotated, in the
output's colours, with nothing over it but the pointer, which has a plane of its own. *Opaque* is a
buffer format without alpha, or a client that says with `wl_surface.set_opaque_region` that all of
the window is opaque. Chrome and mpv do the latter. The framebuffer then gets the same format
without alpha, so nothing shows through if a client is wrong about it. The kernel is asked with a
test commit; if it refuses, the same frame is drawn.

`poisectl debug dump` counts it per output: `direct_scanout_frames`, and `scanout_refused` with the
frames that were drawn while something fullscreen filled the output, by reason. The health line in
the log has them as `direct` and `fullscreen_drawn`. The common reasons:

| Reason | What it means |
| --- | --- |
| `alpha` | The window has alpha and does not say that it is opaque |
| `subsurfaces` | The window has more than one surface: a video under its controls |
| `layer_surface`, `other_surfaces` | A notification, a volume display, an animation |
| `color` | The window's colours are not the output's: always so for an SDR window in HDR |
| `kms_test`, `framebuffer` | The card does not take the format, the size or the bandwidth |
| `shm` | The window is drawn in shared memory |

## Proposal: HDR outputs

Not built. In HDR a window is refused for two reasons: SDR windows are not PQ, and Poise dims the
picture itself (see [HARDWARE.md](HARDWARE.md#hdr)). The card can do both while it reads the buffer.

1. **A lone HDR window**, whose pixels are PQ already. Dimming is one curve per channel: PQ to
   light, times the brightness, back to PQ. That fits in the CRTC's `GAMMA_LUT`. The BT.2020 matrix
   and the metadata stay as they are. To find out first: whether the driver keeps 10 bits through
   it, whether the table changes without a flicker together with the flip, and what the cursor
   plane needs, as it goes through the same table.
2. **An SDR window**, the common case. It needs a curve to light, a matrix from sRGB to BT.2020 with
   the brightness in it, and a curve to PQ. The CRTC's `DEGAMMA_LUT` was found too coarse for a PQ
   picture; an SDR window needs only the sRGB curve there, which is smooth, but the cursor and any
   other plane would get it too. The clean way is per plane: the kernel's
   [plane colour pipeline](https://docs.kernel.org/gpu/rfc/color_pipeline.html)
   (`DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE`) has these steps. Whether the driver offers it on the
   primary plane is not checked.

Both must look the same as the drawn picture, or the change from one to the other shows as a jump in
colour. So the first step is a program on a free console that shows a test picture both ways and
reads back what the driver accepts. Only then code in Poise.

## Proposal: video under its controls

Not built for this case. `mpv --vo=dmabuf-wayland` puts the video in one surface and its controls in
a see-through one above it. Poise can put a window on an overlay plane, above everything that is
drawn. Here the video lies *below* something, so it needs the opposite, an underlay: the
video on a plane under the drawn picture, and a hole in the picture where it is. Smithay's own
compositor, which niri uses, has overlays and underlays with such a hole; KWin
[uses planes in most situations](https://planet.kde.org/xavers-blog-2025-10-23-more-kms-offloading-with-overlay-planes)
by now.

- While the controls are empty, the drawn picture does not change, so the GPU rests although the
  picture still goes through the display hardware.
- It needs a primary plane format with alpha, or the drawn picture on an overlay, and a scaler for a
  video that is not of the screen's size.
- Hardware has few planes and a limit on their bandwidth together, so each plan needs a test commit.
