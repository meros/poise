//! What lies below the windows, drawn only where it can be seen.
//!
//! A tiled window with blur shows a copy of the blurred wallpaper that is kept between frames. Where
//! that copy covers, the wallpaper itself is painted over in every frame, for nothing: a fifth of the
//! GPU's work on a frame of a full screen of such windows.

use poise_math::{Rect, Squircle};

use super::{Canvas, Limits};
use crate::geometry::snap_to_pixels;
use crate::graph::{DrawOp, subtract_rect};

/// More pieces than this cost more in draws than they save.
const MAX_PIECES: usize = 24;

/// The share of the output that must be hidden for the pieces to pay.
const WORTH: f32 = 0.1;

/// The ops before the first window, and where they show.
pub(super) struct Below {
    pub ops: usize,
    /// In whole pixels of the output, without overlap.
    pub pieces: Vec<Rect>,
}

impl Below {
    /// The limits of a draw for each piece that shows inside `limits`.
    pub fn within(&self, limits: Limits) -> impl Iterator<Item = Limits> {
        self.pieces.iter().filter_map(move |piece| {
            let slice = limits
                .slice
                .map_or(Some(*piece), |s| s.intersection(*piece))?;
            Some(Limits {
                slice: Some(slice),
                ..limits
            })
        })
    }

    /// How many pixels inside `limits` need nothing below.
    pub fn hidden(&self, limits: Limits, canvas: Canvas) -> u64 {
        let area = |slice: Rect| (slice.w * slice.h) as u64;
        let [w, h] = canvas.size_f32();
        let all = area(limits.slice.unwrap_or(Rect::new(0.0, 0.0, w, h)));
        let shown = self.within(limits).filter_map(|l| l.slice).map(area).sum();
        all.saturating_sub(shown)
    }
}

/// `None` where everything is drawn everywhere. Only for a frame that takes the x-ray blur as it is:
/// to make it again, all that is below it must be there.
pub(super) fn below_windows(ops: &[DrawOp], canvas: Canvas) -> Option<Below> {
    let below = ops
        .iter()
        .position(|op| matches!(op, DrawOp::XrayBlur { .. }))?;
    if ops[..below]
        .iter()
        .any(|op| matches!(op, DrawOp::Clip { .. }) || reads_what_is_below(op))
    {
        return None;
    }
    let [w, h] = canvas.size_f32();
    let mut pieces = vec![Rect::new(0.0, 0.0, w, h)];
    let mut clip = None;
    for op in &ops[below + 1..] {
        match op {
            DrawOp::Clip { rect } => clip = rect.map(|r| snap_to_pixels(canvas.to_phys(r))),
            op if reads_what_is_below(op) => break,
            op => {
                for covered in covered(op, canvas) {
                    let Some(covered) = clip.map_or(Some(covered), |c| covered.intersection(c))
                    else {
                        continue;
                    };
                    let mut left = Vec::with_capacity(pieces.len() + 3);
                    for piece in &pieces {
                        subtract_rect(*piece, covered, &mut left);
                    }
                    if left.len() <= MAX_PIECES {
                        pieces = left;
                    }
                }
            }
        }
    }
    let shown: f32 = pieces.iter().map(|r| r.w * r.h).sum();
    (shown <= w * h * (1.0 - WORTH)).then_some(Below { ops: below, pieces })
}

/// Whether `op` samples pixels of the scene around the one it draws.
fn reads_what_is_below(op: &DrawOp) -> bool {
    matches!(
        op,
        DrawOp::BackdropBlurOverlay { xray: false, .. } | DrawOp::LiquidGlassOverlay { .. }
    )
}

/// Where `op` surely paints over every pixel, in whole pixels: the inside of a window's x-ray blur.
/// Two rects that leave out the corners, as the round ones let the wallpaper show.
fn covered(op: &DrawOp, canvas: Canvas) -> impl Iterator<Item = Rect> {
    let inside = match op {
        DrawOp::BackdropBlurOverlay {
            rect,
            world_transform,
            xray: true,
            opacity,
            clip,
            ..
        } if *opacity >= 1.0 && world_transform.is_pure_2d_translation() => Some((
            canvas.to_phys(*rect),
            clip.map_or(0.0, |c: Squircle| c.radius) * canvas.scale,
        )),
        _ => None,
    };
    inside.into_iter().flat_map(|(r, radius)| {
        // The edge is smoothed over a pixel, and the rect may have been snapped by half of one.
        const EDGE: f32 = 2.0;
        let corner = EDGE + radius;
        [(EDGE, corner), (corner, EDGE)]
            .into_iter()
            .filter_map(move |(dx, dy)| {
                let (x0, y0) = ((r.x + dx).ceil(), (r.y + dy).ceil());
                let (x1, y1) = ((r.right() - dx).floor(), (r.bottom() - dy).floor());
                (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
            })
    })
}

#[cfg(test)]
mod tests {
    use poise_math::Mat4;
    use poise_scene::SceneNodeId;
    use poise_types::WindowBlur;

    use super::*;

    const CANVAS: Canvas = Canvas {
        size: (1000, 800),
        origin: (0.0, 0.0),
        scale: 1.0,
    };

    fn window(rect: Rect, xray: bool, opacity: f32) -> DrawOp {
        DrawOp::BackdropBlurOverlay {
            node_id: SceneNodeId(1),
            rect,
            local_rect: rect,
            world_transform: Mat4::IDENTITY,
            blur: WindowBlur::default(),
            xray,
            opacity,
            clip: Some(Squircle::new(20.0, 2.0)),
        }
    }

    fn wallpaper() -> DrawOp {
        DrawOp::Wallpaper {
            rect: Rect::new(0.0, 0.0, 1000.0, 800.0),
            opacity: 1.0,
        }
    }

    fn below(windows: impl IntoIterator<Item = DrawOp>) -> Option<Below> {
        let blur = WindowBlur::default();
        let mut ops = vec![wallpaper(), DrawOp::XrayBlur { blur }];
        ops.extend(windows);
        below_windows(&ops, CANVAS)
    }

    fn shows(below: &Below, x: f32, y: f32) -> bool {
        let at = poise_math::Point::new(x, y);
        below.pieces.iter().any(|p| p.contains(at))
    }

    const TILE: Rect = Rect {
        x: 10.0,
        y: 10.0,
        w: 900.0,
        h: 700.0,
    };

    #[test]
    fn only_the_inside_of_a_window_hides_the_wallpaper() {
        let below = below([window(TILE, true, 1.0)]).unwrap();
        assert_eq!(below.ops, 1);
        assert!(!shows(&below, 500.0, 400.0));
        // At the middle of an edge, but not on it nor in a corner.
        assert!(!shows(&below, 500.0, 13.0));
        for (x, y) in [(500.0, 11.0), (15.0, 15.0), (905.0, 705.0), (950.0, 400.0)] {
            assert!(shows(&below, x, y), "{x} {y}");
        }
    }

    #[test]
    fn pieces_do_not_overlap() {
        let other = Rect::new(300.0, 200.0, 690.0, 590.0);
        let below = below([window(TILE, true, 1.0), window(other, true, 1.0)]).unwrap();
        for (i, a) in below.pieces.iter().enumerate() {
            assert!(below.pieces[..i].iter().all(|b| !a.intersects(*b)), "{a:?}");
        }
    }

    #[test]
    fn a_window_that_lets_the_wallpaper_through_hides_nothing() {
        assert!(below([window(TILE, true, 0.99)]).is_none());
        assert!(below([window(TILE, false, 1.0)]).is_none());
    }

    #[test]
    fn what_a_real_blur_reads_is_there() {
        // It comes first, so it samples the wallpaper that the window over it hides later.
        let floating = Rect::new(400.0, 300.0, 100.0, 100.0);
        assert!(below([window(floating, false, 1.0), window(TILE, true, 1.0)]).is_none());
        assert!(below([window(TILE, true, 1.0), window(floating, false, 1.0)]).is_some());
    }
}
