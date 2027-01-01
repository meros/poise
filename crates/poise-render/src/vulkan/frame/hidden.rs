//! What later ops paint over is not drawn first.
//!
//! An opaque window, a window that fades between two opaque pictures, and the copy of the blurred
//! wallpaper behind a tiled window with blur: what lies below their inside never shows. Drawing it
//! all the same costs most while a window changes its size over a whole screen, and that is when a
//! frame has the least time: the clock of a laptop's GPU is still low then.

use poise_math::{Rect, Squircle};

use super::{Canvas, Limits};
use crate::geometry::{op_physical_bounds, snap_to_pixels};
use crate::graph::{DrawOp, subtract_rect};

/// More pieces than this cost more in draws than they save.
const MAX_PIECES: usize = 24;

/// The share of the output that must be hidden of an op for its pieces to pay.
const WORTH: f32 = 0.05;

/// Where each op of a frame shows, in whole pixels of the output and without overlap.
pub(super) struct Shown {
    /// Of what is drawn before the first op.
    pub below: Vec<Rect>,
    /// With the bounds of the op. `None` for an op that is drawn whole.
    ops: Vec<Option<(Rect, Vec<Rect>)>>,
}

impl Shown {
    pub fn of(&self, op: usize) -> Option<&(Rect, Vec<Rect>)> {
        self.ops.get(op)?.as_ref()
    }

    /// How many pixels inside `limits` are not drawn of what `pieces` are left of, which is `whole`.
    pub fn hidden(pieces: &[Rect], whole: Rect, limits: Limits) -> u64 {
        let area = |slice: Rect| (slice.w * slice.h) as u64;
        let all = limits.slice.map_or(Some(whole), |s| s.intersection(whole));
        let shown = within(pieces, limits).filter_map(|l| l.slice);
        all.map_or(0, area).saturating_sub(shown.map(area).sum())
    }
}

/// The limits of a draw for each of `pieces` that shows inside `limits`.
pub(super) fn within(pieces: &[Rect], limits: Limits) -> impl Iterator<Item = Limits> {
    pieces.iter().filter_map(move |piece| {
        let slice = limits
            .slice
            .map_or(Some(*piece), |s| s.intersection(*piece))?;
        Some(Limits {
            slice: Some(slice),
            ..limits
        })
    })
}

/// `None` where everything is drawn everywhere. `xray_kept` says that the frame takes the x-ray blur
/// as it is: to make it again, all that is below it must be there. `drawn` says whether a buffer has
/// a texture.
pub(super) fn shown(
    ops: &[DrawOp],
    canvas: Canvas,
    xray_kept: bool,
    drawn: impl Fn(u64) -> bool,
) -> Option<Shown> {
    let mut clip = None;
    let clips: Vec<Option<Rect>> = ops
        .iter()
        .map(|op| {
            if let DrawOp::Clip { rect } = op {
                clip = rect.map(|r| snap_to_pixels(canvas.to_phys(r)));
            }
            clip
        })
        .collect();
    let [w, h] = canvas.size_f32();
    let output = Rect::new(0.0, 0.0, w, h);
    let worth = w * h * WORTH;
    let mut pieces = vec![output];
    let mut parts = vec![None; ops.len()];
    let mut any = false;
    // From the front: what the ops after this one leave to be seen of it.
    for (i, op) in ops.iter().enumerate().rev() {
        let bounds = op_physical_bounds(op, canvas.origin.0, canvas.origin.1, canvas.scale)
            .and_then(|b| b.expand(2.0).intersection(output));
        if let Some(read) = reads(op, canvas, xray_kept) {
            // It is made in passes of its own, which run once. What it reads must be there.
            add(&mut pieces, read.intersection(output).unwrap_or(output));
            if pieces.len() > MAX_PIECES {
                pieces = vec![output];
            }
            continue;
        }
        // A blur's copy ends the pass and begins it again, so it is drawn whole too.
        let whole = matches!(op, DrawOp::BackdropBlurOverlay { .. });
        if let Some(bounds) = bounds.filter(|_| !whole) {
            let shows: Vec<Rect> = pieces
                .iter()
                .filter_map(|piece| piece.intersection(bounds))
                .collect();
            let area = |rects: &[Rect]| rects.iter().map(|r| r.w * r.h).sum::<f32>();
            if area(&[bounds]) - area(&shows) >= worth {
                parts[i] = Some((bounds, shows));
                any = true;
            }
        }
        for covered in covered(op, canvas, &drawn) {
            let Some(covered) = clips[i].map_or(Some(covered), |c| covered.intersection(c)) else {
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
    any |= w * h - pieces.iter().map(|r| r.w * r.h).sum::<f32>() >= worth;
    any.then_some(Shown {
        below: pieces,
        ops: parts,
    })
}

/// Adds to `pieces` what of `rect` they leave out.
fn add(pieces: &mut Vec<Rect>, rect: Rect) {
    // Whole pixels, as all of them.
    let (x0, y0) = (rect.x.floor(), rect.y.floor());
    let (x1, y1) = (rect.right().ceil(), rect.bottom().ceil());
    let mut missing = vec![Rect::new(x0, y0, x1 - x0, y1 - y0)];
    for piece in pieces.iter() {
        let mut left = Vec::with_capacity(missing.len() + 3);
        for part in &missing {
            subtract_rect(*part, *piece, &mut left);
        }
        missing = left;
    }
    pieces.append(&mut missing);
}

/// The pixels of the scene that `op` samples, if it samples any but the one it draws. They may reach
/// over the output.
fn reads(op: &DrawOp, canvas: Canvas, xray_kept: bool) -> Option<Rect> {
    let reach = match op {
        DrawOp::BackdropBlurOverlay {
            blur, xray: false, ..
        } => blur.reach() + 16.0,
        DrawOp::LiquidGlassOverlay { material, .. } => {
            material.backdrop_reach() * canvas.scale + 16.0
        }
        DrawOp::XrayBlur { .. } if !xray_kept => {
            let [w, h] = canvas.size_f32();
            return Some(Rect::new(0.0, 0.0, w, h));
        }
        _ => return None,
    };
    let at = op_physical_bounds(op, canvas.origin.0, canvas.origin.1, canvas.scale);
    // Glass without a shape draws nothing.
    Some(at.unwrap_or(Rect::ZERO).expand(reach))
}

/// Where `op` surely paints over every pixel, in whole pixels. Two rects that leave out the corners,
/// as round ones let show what is below.
fn covered(op: &DrawOp, canvas: Canvas, drawn: impl Fn(u64) -> bool) -> impl Iterator<Item = Rect> {
    let (rect, transform, opacity, clip) = match op {
        DrawOp::BackdropBlurOverlay {
            rect,
            world_transform,
            xray: true,
            opacity,
            clip,
            ..
        } => (Some(rect), world_transform, *opacity, clip),
        DrawOp::Surface {
            buffer,
            world_bounds,
            world_transform,
            opacity,
            clip,
            rounded: None,
            fill_key: None,
            ..
        } if buffer.opaque && drawn(buffer.id) => {
            (Some(world_bounds), world_transform, *opacity, clip)
        }
        // Each picture fills the whole frame: where one does not reach, its last pixels repeat.
        DrawOp::CrossfadeSurface {
            old_buffer,
            new_buffer,
            world_bounds,
            world_transform,
            opacity,
            clip,
            ..
        } if old_buffer.opaque
            && new_buffer.opaque
            && drawn(old_buffer.id)
            && drawn(new_buffer.id) =>
        {
            (Some(world_bounds), world_transform, *opacity, clip)
        }
        _ => (None, &poise_math::Mat4::IDENTITY, 0.0, &None),
    };
    let inside = rect
        .filter(|_| opacity >= 1.0 && transform.is_pure_2d_translation())
        .map(|rect| {
            (
                canvas.to_phys(*rect),
                clip.map_or(0.0, |c: Squircle| c.radius) * canvas.scale,
            )
        });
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

    fn below(windows: impl IntoIterator<Item = DrawOp>) -> Option<Shown> {
        let blur = WindowBlur::default();
        let mut ops = vec![wallpaper(), DrawOp::XrayBlur { blur }];
        ops.extend(windows);
        super::shown(&ops, CANVAS, true, |_| true)
    }

    fn shows(shown: &Shown, x: f32, y: f32) -> bool {
        let at = poise_math::Point::new(x, y);
        shown.below.iter().any(|p| p.contains(at))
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
        assert!(below.of(0).is_some() && below.of(2).is_none());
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
        for (i, a) in below.below.iter().enumerate() {
            assert!(below.below[..i].iter().all(|b| !a.intersects(*b)), "{a:?}");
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
        let under = below([window(floating, false, 1.0), window(TILE, true, 1.0)]).unwrap();
        let reach = WindowBlur::default().reach();
        for x in [450.0, 400.0 - reach, 500.0 + reach] {
            assert!(shows(&under, x, 350.0), "{x}");
        }
        assert!(!shows(&under, 30.0, 350.0));
        // The other way around it reads the window.
        let over = below([window(TILE, true, 1.0), window(floating, false, 1.0)]).unwrap();
        assert!(!shows(&over, 30.0, 350.0));
        assert!(over.of(3).is_none(), "its passes run once");
    }

    #[test]
    fn an_xray_blur_that_is_made_again_reads_all_below() {
        let blur = WindowBlur::default();
        let ops = [
            wallpaper(),
            DrawOp::XrayBlur { blur },
            window(TILE, true, 1.0),
        ];
        assert!(super::shown(&ops, CANVAS, true, |_| true).is_some());
        assert!(super::shown(&ops, CANVAS, false, |_| true).is_none());
    }

    fn fade(old: bool, new: bool) -> DrawOp {
        let picture = |id, opaque| poise_scene::BufferHandle {
            id,
            width: 100,
            height: 100,
            opaque,
            generation: 1,
            turn: poise_types::OutputTransform::Normal,
        };
        DrawOp::CrossfadeSurface {
            node_id: SceneNodeId(2),
            surface: poise_types::SurfaceId(1),
            old_buffer: picture(1, old),
            old_src_rect: None,
            old_logical_size: (100.0, 100.0),
            new_buffer: picture(2, new),
            new_src_rect: None,
            new_logical_size: (100.0, 100.0),
            local_rect: TILE,
            world_transform: Mat4::IDENTITY,
            world_bounds: TILE,
            blend: 0.5,
            opacity: 1.0,
            clip: None,
            srgb_blend: true,
            color_description: poise_math::ColorDescription::srgb(),
            rendering_intent: poise_math::RenderingIntent::Perceptual,
        }
    }

    #[test]
    fn a_fade_hides_what_is_below_unless_something_shows_through() {
        let hides = |op, drawn: fn(u64) -> bool| {
            super::shown(&[wallpaper(), op], CANVAS, true, drawn).is_some()
        };
        assert!(hides(fade(true, true), |_| true));
        assert!(!hides(fade(false, true), |_| true));
        assert!(!hides(fade(true, false), |_| true));
        assert!(!hides(fade(true, true), |id| id == 2), "no texture yet");
    }
}
