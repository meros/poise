//! Which format an output's render targets have, how the targets are told apart, and how long
//! unused ones are kept. Both renderers use it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use poise_math::Rect;
use poise_types::MAX_BLUR_PASSES;

use crate::graph::RenderGraph;

pub const MAX_KAWASE_LEVELS: usize = MAX_BLUR_PASSES as usize;

pub const MAX_OUTPUT_POOLS: usize = 16;

/// A target no frame has needed for this long is freed: the blur, glass, x-ray, snapshot and band
/// targets of an output, offscreen group slots, and mipmap pyramids. Effects that stay on screen
/// keep theirs; one that went away gives the memory back.
pub const RELEASE_AFTER: Duration = Duration::from_secs(10);

/// How long what a small copy was made with waits for its next use: longer than a slow video's
/// picture lasts.
pub const SPARE_KEPT: Duration = Duration::from_millis(500);

/// Memory of large uploads that no upload has used for this long is freed. Making it again takes
/// about a millisecond, so it stays while a client sends pictures all the time.
pub const UPLOAD_RELEASE_AFTER: Duration = Duration::from_secs(2);

/// An output pool no frame has drawn into for this long is freed (an output that moved, changed
/// mode or went away keeps a pool under its old key otherwise, item 11).
pub const POOL_RELEASE_AFTER: Duration = Duration::from_secs(60);

/// The most the mipmap pyramids may hold together (item 10).
pub const MIPMAP_BUDGET_BYTES: u64 = 64 << 20;

/// A mipmap pyramid drawn this recently is in use and kept over the byte budget.
pub const MIPMAP_IN_USE: Duration = Duration::from_secs(1);

/// Whether `used` is older than `after` at `now`.
pub fn idle_since(used: Option<Instant>, now: Instant, after: Duration) -> bool {
    used.is_none_or(|t| now.saturating_duration_since(t) > after)
}

/// The storage of the linear scene targets (scene, groups, blur pyramid, snapshots).
///
/// Every format holds linear light to the shaders: `Srgb8A8` is stored sRGB-encoded and the GPU
/// decodes on sampling and encodes on writing and blending, so 8 bits a channel band no more than
/// the screen itself. `Rgba8` stores linear light in 8 bits and bands in dark gradients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TargetFormat {
    /// Half floats: what HDR outputs need. 8 bytes a pixel.
    #[default]
    Rgba16F,
    /// 10 bits a colour channel, 2 bits of alpha. 4 bytes a pixel.
    Rgb10A2,
    /// sRGB-encoded 8 bits, linear to the shaders. 4 bytes a pixel.
    Srgb8A8,
    /// Linear 8 bits. 4 bytes a pixel.
    Rgba8,
}

impl TargetFormat {
    #[must_use]
    pub const fn bytes_per_pixel(self) -> u64 {
        match self {
            Self::Rgba16F => 8,
            Self::Rgb10A2 | Self::Srgb8A8 | Self::Rgba8 => 4,
        }
    }
}

/// How long an output keeps half-float targets after the last content that needed them, so that a
/// video's overlays or a workspace switch do not make them anew each time.
pub const FLOAT_HOLD: Duration = Duration::from_secs(10);

/// The scene target format: `Rgba16F` while the output shows content that needs it
/// (`RenderGraph::needs_float_scene`) or did less than [`FLOAT_HOLD`] ago, else `sdr`.
#[must_use]
pub fn scene_format_for(
    needs_float: bool,
    float_used: Option<Instant>,
    now: Instant,
    sdr: TargetFormat,
) -> TargetFormat {
    if needs_float || !idle_since(float_used, now, FLOAT_HOLD) {
        TargetFormat::Rgba16F
    } else {
        sdr
    }
}

/// Which targets a frame draws with: those of one output, by place, size and format. A capture has its
/// own: it draws other things than the screen's frames of the same output, which build on what they
/// drew before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputPoolKey {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub format: TargetFormat,
    pub capture: bool,
}

impl OutputPoolKey {
    #[must_use]
    pub fn from_output(
        output_rect: Rect,
        (width, height): (i32, i32),
        format: TargetFormat,
        capture: bool,
    ) -> Self {
        Self {
            origin_x: output_rect.x.round() as i32,
            origin_y: output_rect.y.round() as i32,
            width,
            height,
            format,
            capture,
        }
    }
}

/// Picks the scene format of each output's frames, and remembers which outputs lately showed content
/// that needs half floats.
#[derive(Debug, Default)]
pub struct SceneFormats {
    /// When the output at this place and size, `(x, y, w, h)`, last needed half floats.
    float_used: HashMap<(i32, i32, i32, i32), Instant>,
}

impl SceneFormats {
    /// `needs_float` is the graph's `needs_float_scene`.
    pub fn choose(
        &mut self,
        graph: &RenderGraph,
        needs_float: bool,
        (out_w, out_h): (i32, i32),
        now: Instant,
        sdr: TargetFormat,
    ) -> TargetFormat {
        let place = (
            graph.output_rect.x.round() as i32,
            graph.output_rect.y.round() as i32,
            out_w,
            out_h,
        );
        if needs_float {
            self.float_used.insert(place, now);
        }
        let used = self.float_used.get(&place).copied();
        // An HDR output's scene holds light above SDR white even with SDR content (the brightness
        // its SDR white is given), so it keeps half floats for as long as the output is HDR.
        let sdr = if graph.shows_display_curve() {
            TargetFormat::Rgba16F
        } else {
            sdr
        };
        let format = scene_format_for(needs_float, used, now, sdr);
        if !needs_float && format == sdr {
            self.float_used.remove(&place);
        }
        format
    }
}

/// Region targets are made in whole multiples of this many output pixels.
pub const REGION_STEP: i32 = 64;

/// How long a region target keeps a size that is more than twice what frames need, so that a
/// popup that opens and closes, or a window that is moved, does not make it anew each time.
pub const REGION_HOLD: Duration = Duration::from_secs(10);

/// The size, in output pixels, of the targets that hold only a region of an output: the blur and
/// glass copies and pyramids, and the band. Frames give the largest region they will read; a
/// region that is larger than the size makes it grow at once, by at least half again so that a
/// region that grows over many frames (a popup, Helm, the overview opening) makes few targets.
/// It becomes smaller only after [`REGION_HOLD`] in which every region fitted in half of it.
/// Where in the output a region is never matters, so glass that moves makes nothing.
#[derive(Debug, Default)]
pub struct RegionSize {
    size: Option<(i32, i32)>,
    /// The largest region since `since`.
    peak: (i32, i32),
    since: Option<Instant>,
}

impl RegionSize {
    /// The size for a frame whose largest region is `need`, at most `out`, the output's size.
    pub fn size_for(&mut self, need: (i32, i32), out: (i32, i32), now: Instant) -> (i32, i32) {
        let round = |v: i32, max: i32| {
            let v = v.clamp(1, max.max(1));
            (((v + REGION_STEP - 1) / REGION_STEP) * REGION_STEP).min(max.max(1))
        };
        let want = (round(need.0, out.0), round(need.1, out.1));
        let since = *self.since.get_or_insert(now);
        self.peak = (self.peak.0.max(want.0), self.peak.1.max(want.1));
        let size = match self.size {
            None => want,
            Some((w, h)) if want.0 > w || want.1 > h => {
                // Both sides at once: a region that grows in both makes half as many sizes.
                let grow = |cur: i32, want: i32, max: i32| want.max(round(cur + cur / 2, max));
                (grow(w, want.0, out.0), grow(h, want.1, out.1))
            }
            Some((w, h)) if now.saturating_duration_since(since) >= REGION_HOLD => {
                let (pw, ph) = self.peak;
                self.peak = want;
                self.since = Some(now);
                if pw * 2 <= w || ph * 2 <= h {
                    (pw.min(w), ph.min(h))
                } else {
                    (w, h)
                }
            }
            Some(size) => size,
        };
        self.size = Some(size);
        size
    }

    /// Forget the size, when the targets are freed.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// A target as a part of the texel grid it would have over the whole output (`full`): the blur
/// and glass targets and the band hold only the region a draw reads. Its texels are those of the
/// full grid from `origin` on, so what is drawn into them is what a target over the whole output
/// would hold there, wherever the region is. Both renderers' pools use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridWindow {
    /// The texture's size.
    pub alloc: (i32, i32),
    /// The size of the grid over the whole output.
    pub full: (i32, i32),
    /// The grid texel of the texture's first texel, from the bottom left as GL counts.
    pub origin: (i32, i32),
}

impl GridWindow {
    /// A texture of `size` that is its whole grid.
    #[must_use]
    pub const fn whole(size: (i32, i32)) -> Self {
        Self {
            alloc: size,
            full: size,
            origin: (0, 0),
        }
    }

    /// A texture of `alloc` as the part of grid `full` that starts where `region` (top-left
    /// output pixels) does, on an output of `out` pixels. It holds the region when `alloc` is
    /// [`region_alloc`] for a size the region fits in.
    #[must_use]
    pub fn at(alloc: (i32, i32), full: (i32, i32), out: (i32, i32), region: Rect) -> Self {
        let (sx, sy) = grid_scale(full, out);
        let x = (region.x * sx).floor() as i32;
        let y = ((out.1 as f32 - region.bottom()) * sy).floor() as i32;
        Self {
            alloc,
            full,
            origin: (
                x.clamp(0, (full.0 - alloc.0).max(0)),
                y.clamp(0, (full.1 - alloc.1).max(0)),
            ),
        }
    }

    /// The texels of the texture that `region` (top-left output pixels) covers, as
    /// `(x0, y0, x1, y1)` from the bottom left, inside the texture.
    #[must_use]
    pub fn texels(&self, out: (i32, i32), region: Rect) -> (i32, i32, i32, i32) {
        let (sx, sy) = grid_scale(self.full, out);
        let x0 = (region.x * sx).floor() as i32 - self.origin.0;
        let x1 = (region.right() * sx).ceil() as i32 - self.origin.0;
        let y0 = ((out.1 as f32 - region.bottom()) * sy).floor() as i32 - self.origin.1;
        let y1 = ((out.1 as f32 - region.y) * sy).ceil() as i32 - self.origin.1;
        let (w, h) = self.alloc;
        (
            x0.clamp(0, w),
            y0.clamp(0, h),
            x1.clamp(0, w),
            y1.clamp(0, h),
        )
    }

    /// `[scale_u, scale_v, offset_u, offset_v]`: the texture coordinate of a point at `uv` over
    /// the whole output (from the bottom left) is `uv * scale + offset`.
    #[must_use]
    pub fn uv_map(&self) -> [f32; 4] {
        let (aw, ah) = (self.alloc.0.max(1) as f32, self.alloc.1.max(1) as f32);
        [
            self.full.0 as f32 / aw,
            self.full.1 as f32 / ah,
            -(self.origin.0 as f32) / aw,
            -(self.origin.1 as f32) / ah,
        ]
    }

    /// `[offset_u, offset_v, scale_u, scale_v]` of a pass that draws over all of this texture and
    /// reads `src`: at `a` in `[0, 1]` over this texture it reads `src` at `offset + a * scale`,
    /// the point targets over the whole output would read.
    #[must_use]
    pub fn read_map(&self, src: &Self) -> [f32; 4] {
        let axis =
            |d_alloc: i32, d_full: i32, d_origin: i32, s_alloc: i32, s_full: i32, s_origin: i32| {
                let k = s_full as f32 / s_alloc.max(1) as f32;
                let d_full = d_full.max(1) as f32;
                (
                    d_origin as f32 / d_full * k - s_origin as f32 / s_alloc.max(1) as f32,
                    d_alloc as f32 / d_full * k,
                )
            };
        let (ou, su) = axis(
            self.alloc.0,
            self.full.0,
            self.origin.0,
            src.alloc.0,
            src.full.0,
            src.origin.0,
        );
        let (ov, sv) = axis(
            self.alloc.1,
            self.full.1,
            self.origin.1,
            src.alloc.1,
            src.full.1,
            src.origin.1,
        );
        [ou, ov, su, sv]
    }
}

fn grid_scale(full: (i32, i32), out: (i32, i32)) -> (f32, f32) {
    (
        full.0 as f32 / out.0.max(1) as f32,
        full.1 as f32 / out.1.max(1) as f32,
    )
}

/// The texture size that holds any region of up to `size` output pixels of grid `full` on an
/// output of `out` pixels: the region's texels and one more on each side for rounding.
#[must_use]
pub fn region_alloc(size: (i32, i32), full: (i32, i32), out: (i32, i32)) -> (i32, i32) {
    let (sx, sy) = grid_scale(full, out);
    (
        ((size.0 as f32 * sx).ceil() as i32 + 2).clamp(1, full.0.max(1)),
        ((size.1 as f32 * sy).ceil() as i32 + 2).clamp(1, full.1.max(1)),
    )
}

/// The grid of Kawase level `level` (0 is the first halving) over an output of `out` pixels:
/// each level half the one before, as the targets over the whole output always were.
#[must_use]
pub fn kawase_full(out: (i32, i32), level: usize) -> (i32, i32) {
    let (mut w, mut h) = ((out.0 / 2).max(1), (out.1 / 2).max(1));
    for _ in 0..level {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    (w, h)
}

/// The grid of the frost copies: the output's, or half of it with half frost.
#[must_use]
pub const fn frost_full(out: (i32, i32), half_frost: bool) -> (i32, i32) {
    if half_frost {
        ((out.0 + 1) / 2, (out.1 + 1) / 2)
    } else {
        out
    }
}

/// `region` (top-left output pixels) on an output of `out`, cut to `size`, what the region
/// targets hold, and whether it fitted whole (else it is the part around its middle that does).
#[must_use]
pub fn fit_region(region: Rect, size: (i32, i32), out: (i32, i32)) -> (Rect, bool) {
    let whole = Rect::new(0.0, 0.0, out.0 as f32, out.1 as f32);
    let region = region
        .intersection(whole)
        .unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
    let (w, h) = (size.0 as f32, size.1 as f32);
    if region.w <= w && region.h <= h {
        return (region, true);
    }
    let (cw, ch) = (region.w.min(w), region.h.min(h));
    (
        Rect::new(
            region.x + (region.w - cw) * 0.5,
            region.y + (region.h - ch) * 0.5,
            cw,
            ch,
        ),
        false,
    )
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_math::color_management::ColorDescription;

    use super::{REGION_HOLD, RegionSize, SceneFormats, TargetFormat};
    use crate::graph::{KmsCapabilities, RenderGraph};
    use poise_scene::SceneGraph;

    fn graph(output_color: ColorDescription) -> RenderGraph {
        let caps = KmsCapabilities {
            output_color,
            ..KmsCapabilities::default()
        };
        let rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        RenderGraph::compile_for_output(&SceneGraph::new(), rect, vec![rect], caps, None)
    }

    #[test]
    fn an_sdr_output_takes_the_sdr_format_and_an_hdr_output_half_floats() {
        let now = std::time::Instant::now();
        let mut formats = SceneFormats::default();
        let sdr = graph(ColorDescription::srgb());
        let hdr = graph(ColorDescription::hdr10_bt2020_pq(1000.0, 203.0));
        let size = (1920, 1080);
        let srgb8 = TargetFormat::Srgb8A8;
        assert_eq!(formats.choose(&sdr, false, size, now, srgb8), srgb8);
        assert_eq!(
            formats.choose(&hdr, false, size, now, srgb8),
            TargetFormat::Rgba16F
        );
        // HDR off again: back to the SDR format at once, there was no HDR content to hold for.
        assert_eq!(formats.choose(&sdr, false, size, now, srgb8), srgb8);
        // HDR content on an SDR output keeps half floats.
        assert_eq!(
            formats.choose(&sdr, true, size, now, srgb8),
            TargetFormat::Rgba16F
        );
    }

    #[test]
    fn a_region_size_grows_at_once_in_steps_and_shrinks_only_after_the_hold() {
        let t0 = std::time::Instant::now();
        let out = (3840, 2160);
        let mut size = RegionSize::default();
        assert_eq!(size.size_for((300, 100), out, t0), (320, 128));
        // Moving or a smaller region keeps the size.
        assert_eq!(size.size_for((200, 90), out, t0), (320, 128));
        // Growing a little grows both sides by half again, never past the output.
        assert_eq!(size.size_for((330, 100), out, t0), (512, 192));
        assert_eq!(size.size_for((4000, 3000), out, t0), (3840, 2160));
        // A region growing a pixel a frame from small to the whole output makes few sizes.
        let mut grow = RegionSize::default();
        let mut sizes = std::collections::HashSet::new();
        for w in (100..=3840).step_by(8) {
            sizes.insert(grow.size_for((w, w * 9 / 16), out, t0));
        }
        assert!(sizes.len() <= 10, "{} sizes: {sizes:?}", sizes.len());
        // Smaller only once a hold passed with every region in half the size.
        let later = t0 + REGION_HOLD + std::time::Duration::from_millis(1);
        let mut shrink = RegionSize::default();
        assert_eq!(shrink.size_for((3840, 2160), out, t0), (3840, 2160));
        assert_eq!(
            shrink.size_for((600, 200), out, t0 + REGION_HOLD / 2),
            (3840, 2160)
        );
        // The hold since the first frame held the whole output: it stays.
        assert_eq!(shrink.size_for((600, 200), out, later), (3840, 2160));
        let after = later + REGION_HOLD + std::time::Duration::from_millis(1);
        assert_eq!(shrink.size_for((600, 200), out, after), (640, 256));
    }
}
