//! Which format an output's render targets have, how the targets are told apart, and how long
//! unused ones are kept. Both renderers use it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use poise_math::Rect;
use poise_types::MAX_BLUR_PASSES;

use crate::graph::RenderGraph;

pub const MAX_KAWASE_LEVELS: usize = MAX_BLUR_PASSES as usize;

pub const MAX_OUTPUT_POOLS: usize = 16;

pub const MAX_MIPMAP_CACHES: usize = 32;

/// A target no frame has needed for this long is freed: the blur, glass, x-ray, snapshot and band
/// targets of an output, offscreen group slots, and mipmap pyramids. Effects that stay on screen
/// keep theirs; one that went away gives the memory back (docs/EFFICIENCY.md, item 9).
pub const RELEASE_AFTER: Duration = Duration::from_secs(10);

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

/// Unique key identifying one physical output's FBO pool (position + dimensions + format).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputPoolKey {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub format: TargetFormat,
}

impl OutputPoolKey {
    #[must_use]
    pub fn from_output(output_rect: Rect, width: i32, height: i32, format: TargetFormat) -> Self {
        Self {
            origin_x: output_rect.x.round() as i32,
            origin_y: output_rect.y.round() as i32,
            width,
            height,
            format,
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

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_math::color_management::ColorDescription;

    use super::{SceneFormats, TargetFormat};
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
}
