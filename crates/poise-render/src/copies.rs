//! Small copies of what is drawn much smaller than it is: the windows in the
//! overview's pictures, and thumbnails. Drawn straight from its full picture, a small one
//! flickers and loses its text, as most of its pixels are never read.
//!
//! A copy costs a pass over the whole window, so a frame makes only a few and the next ones the
//! rest, nearest first. Until then a window is drawn from the copy of what it showed before, or
//! from its full picture.

use poise_math::Rect;
use poise_scene::SurfaceId;

use crate::graph::{PassKind, RenderGraph};

/// Drawn smaller than this, a window is drawn from its copy. Down to half, the GPU's own filter
/// reads every pixel. A tile carried by its drag is a little larger, and needs none.
pub const COPY_BELOW: f32 = 0.5;

/// How many pixels of full pictures one frame may copy: two windows that fill a laptop's screen of
/// 2880x1800. It always makes one copy, however large.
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
/// and those that wait. `made` is the frame that made the old copy of one, if it has one. First
/// those without any, from the middle of `output` outwards; then the oldest, so that windows that
/// draw all the time each have their turn.
pub fn choose(
    mut missing: Vec<Wanted>,
    output: Rect,
    made: impl Fn(SurfaceId) -> Option<u64>,
) -> (Vec<Wanted>, Vec<Wanted>) {
    let middle = output.center();
    let key = |w: &Wanted| {
        let at = w.at.center();
        let away = (at.x - middle.x).hypot(at.y - middle.y);
        // `None` sorts first.
        (made(w.of), away)
    };
    missing.sort_by(|a, b| {
        let ((made_a, away_a), (made_b, away_b)) = (key(a), key(b));
        made_a.cmp(&made_b).then(away_a.total_cmp(&away_b))
    });
    let mut pixels = 0;
    let fits = missing
        .iter()
        .take_while(|w| {
            let first = pixels == 0;
            pixels += w.pixels;
            first || pixels <= PIXELS_PER_FRAME
        })
        .count();
    let wait = missing.split_off(fits);
    (missing, wait)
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
        let (now, wait) = choose(all, OUTPUT, |_| None);
        assert_eq!(ids(&now), [2, 3]);
        assert_eq!(ids(&wait), [1]);
    }

    #[test]
    fn a_huge_window_is_copied_too() {
        let all = vec![want(1, 500.0, 5 * PIXELS_PER_FRAME), want(2, 600.0, 1)];
        let (now, wait) = choose(all, OUTPUT, |_| None);
        assert_eq!(ids(&now), [1]);
        assert_eq!(ids(&wait), [2]);
    }

    #[test]
    fn one_without_a_copy_goes_first_and_then_the_oldest() {
        let whole = PIXELS_PER_FRAME;
        let mut wait = vec![
            want(1, 500.0, whole),
            want(2, 600.0, whole),
            want(3, 0.0, whole),
        ];
        let made = |of| match of {
            SurfaceId(1) => Some(9),
            SurfaceId(2) => Some(4),
            _ => None,
        };
        let mut order = Vec::new();
        while !wait.is_empty() {
            let (now, rest) = choose(wait, OUTPUT, made);
            order.extend(ids(&now));
            wait = rest;
        }
        assert_eq!(order, [3, 2, 1]);
    }
}
