//! Small copies of what is drawn much smaller than it is: the windows in the
//! overview's pictures, and thumbnails. Drawn straight from its full picture, a small one
//! flickers and loses its text, as most of its pixels are never read.
//!
//! What is on the screen plays at its own pace, however small it is. So a window with a copy gets a
//! new one in the same frame as its new picture. Only the first copies, which the overview needs for
//! every window at once, are made over a few frames, nearest first. Until then a window is drawn from
//! its full picture, which is just as new.

use poise_math::{
    ColorDescription, ColorPrimaries, Rect, RenderingIntent, SurfaceColorTransform,
    TransferFunction,
};
use poise_scene::SurfaceId;

use crate::graph::{PassKind, RenderGraph};

/// Drawn smaller than this, a window is drawn from its copy. Down to half, the GPU's own filter
/// reads every pixel. A tile carried by its drag is a little larger, and needs none.
pub const COPY_BELOW: f32 = 0.5;

/// How many pixels of full pictures one frame may copy for the first time: two windows that fill a
/// laptop's screen of 2880x1800. It always makes one copy, however large.
pub const PIXELS_PER_FRAME: u64 = 12_000_000;

/// Which picture a copy was made from: the id of its buffer, and the commit.
pub type Picture = (u64, u64);

/// A copy that a frame wants to draw from.
#[derive(Debug, Clone, Copy)]
pub struct Wanted {
    /// One copy for each window, so that a new picture replaces the copy of the last.
    pub of: SurfaceId,
    pub picture: Picture,
    /// How many pixels the full picture has.
    pub pixels: u64,
    pub opaque: bool,
    /// Where it is drawn.
    pub at: Rect,
}

/// How a copy is decoded: as sRGB, to the scene's primaries.
#[must_use]
pub fn decoding(working: &ColorPrimaries) -> SurfaceColorTransform {
    SurfaceColorTransform::new(
        &ColorDescription::srgb(),
        working,
        RenderingIntent::Perceptual,
    )
}

/// Whether the copy of a client with the colours `color` blends as in sRGB. Its full picture does
/// too, so a translucent window does not get more see-through when it is drawn small.
#[must_use]
pub fn blends_in_srgb(
    srgb_blend: bool,
    color: &ColorDescription,
    opaque: bool,
    opacity: f32,
) -> bool {
    srgb_blend && color.transfer == TransferFunction::Srgb && (!opaque || opacity < 0.999)
}

/// The copies `graph` wants.
pub fn wanted(graph: &RenderGraph) -> Vec<Wanted> {
    let of_pass = |kind: &PassKind| match kind {
        PassKind::MipmapDownscale { source, buffer, at } => Some(Wanted {
            of: *source,
            picture: (buffer.id, buffer.generation),
            pixels: u64::from(buffer.width) * u64::from(buffer.height),
            opaque: buffer.opaque,
            at: *at,
        }),
        _ => None,
    };
    graph
        .passes
        .iter()
        .filter_map(|p| of_pass(&p.kind))
        .collect()
}

/// Splits `missing`, the copies that are not of the present picture, into those this frame makes
/// and those that wait. A window that has a copy, by `has_one`, never waits. The others go from the
/// middle of `output` outwards.
pub fn choose(
    missing: Vec<Wanted>,
    output: Rect,
    has_one: impl Fn(SurfaceId) -> bool,
) -> (Vec<Wanted>, Vec<Wanted>) {
    let (mut make, mut first): (Vec<_>, Vec<_>) = missing.into_iter().partition(|w| has_one(w.of));
    let middle = output.center();
    let away = |w: &Wanted| {
        let at = w.at.center();
        (at.x - middle.x).hypot(at.y - middle.y)
    };
    first.sort_by(|a, b| away(a).total_cmp(&away(b)));
    let mut pixels = 0;
    let fits = first
        .iter()
        .take_while(|w| {
            let none_yet = pixels == 0;
            pixels += w.pixels;
            none_yet || pixels <= PIXELS_PER_FRAME
        })
        .count();
    let wait = first.split_off(fits);
    make.append(&mut first);
    (make, wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(id: u64, x: f32, pixels: u64) -> Wanted {
        Wanted {
            of: SurfaceId(id),
            picture: (id, 1),
            pixels,
            opaque: true,
            at: Rect::new(x - 10.0, 490.0, 20.0, 20.0),
        }
    }

    fn ids(list: &[Wanted]) -> Vec<u64> {
        list.iter().map(|w| w.of.0).collect()
    }

    const OUTPUT: Rect = Rect::new(0.0, 0.0, 1000.0, 1000.0);

    #[test]
    fn a_frame_makes_a_few_copies_from_the_middle_outwards() {
        let half = PIXELS_PER_FRAME / 2;
        let all = vec![
            want(1, 0.0, half),
            want(2, 480.0, half),
            want(3, 700.0, half),
        ];
        let (now, wait) = choose(all, OUTPUT, |_| false);
        assert_eq!(ids(&now), [2, 3]);
        assert_eq!(ids(&wait), [1]);
    }

    #[test]
    fn a_huge_window_is_copied_too() {
        let all = vec![want(1, 500.0, 5 * PIXELS_PER_FRAME), want(2, 600.0, 1)];
        let (now, wait) = choose(all, OUTPUT, |_| false);
        assert_eq!(ids(&now), [1]);
        assert_eq!(ids(&wait), [2]);
    }

    /// A video in a small picture is not held back, also not while the overview opens.
    #[test]
    fn a_new_picture_of_a_window_with_a_copy_never_waits() {
        let whole = PIXELS_PER_FRAME;
        let all = (0..10).map(|i| want(i, 50.0 * i as f32, whole)).collect();
        let (now, wait) = choose(all, OUTPUT, |of| of.0 < 8);
        assert_eq!(ids(&now), [0, 1, 2, 3, 4, 5, 6, 7, 9]);
        assert_eq!(ids(&wait), [8]);
    }
}
