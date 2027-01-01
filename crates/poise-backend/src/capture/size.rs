//! How large a picture is, what it shows, and what of it changed.

use std::hash::{DefaultHasher, Hash, Hasher};

use poise_math::Rect;
use poise_types::WindowId;
use poise_wayland::CaptureSource;

use crate::state::PoiseState;

/// Accumulated damage lists are collapsed into one bounding box past this length.
const MAX_DAMAGE_RECTS: usize = 32;

/// Size and placement of one capture in global logical compositor space (of a window: in its own,
/// from (0, 0)).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CaptureGeometry {
    pub(super) logical: Rect,
    pub(super) size: (u32, u32),
    pub(super) scale: f32,
}

pub(super) fn source_geometry(
    state: &PoiseState,
    source: CaptureSource,
    region: Option<Rect>,
) -> Option<CaptureGeometry> {
    match source {
        CaptureSource::Screen(id) => {
            let out = state.output_rect_for(id)?;
            let logical = match region {
                Some(r) => r.intersection(out)?,
                None => out,
            };
            let scale = state.output_scale(id).max(0.25);
            let size = (
                (logical.w * scale).round().max(1.0) as u32,
                (logical.h * scale).round().max(1.0) as u32,
            );
            Some(CaptureGeometry {
                logical,
                size,
                scale,
            })
        }
        CaptureSource::Window(win) => {
            let sid = state.window_surface_id(win)?;
            let plan = state.window_plan(win);
            let output_scale = plan
                .and_then(|p| p.output)
                .map_or(1.0, |o| state.output_scale(o));
            let shown = state.scene.surfaces.get(sid).and_then(|s| s.shown(false));
            let (w, h, scale) = match shown {
                // The window without the shadow its client draws, in the pixels it drew.
                Some((buffer, placement)) => {
                    let content = placement.content_bounds(buffer);
                    let drawn = (placement.sample_rect(buffer))
                        .map_or(buffer.width as f32, |sample| sample.w);
                    // One pixel stretched over the window: what shows is in the subsurfaces.
                    let flat = buffer.width == 1 || buffer.height == 1;
                    let scale = if flat || content.w <= 0.0 {
                        output_scale
                    } else {
                        drawn / content.w
                    };
                    (content.w, content.h, scale)
                }
                // Back after a live switch and not drawn yet: `window_content` holds the capture.
                None => {
                    let frame = plan?.frame;
                    (frame.w, frame.h, output_scale)
                }
            };
            if w < 1.0 || h < 1.0 || scale <= 0.0 {
                return None;
            }
            Some(CaptureGeometry {
                logical: Rect::new(0.0, 0.0, w, h),
                size: (
                    (w * scale).round().max(1.0) as u32,
                    (h * scale).round().max(1.0) as u32,
                ),
                scale,
            })
        }
    }
}

/// A number that changes when the picture of `window` does; `None` before it has drawn.
pub(super) fn window_content(state: &PoiseState, window: WindowId) -> Option<u64> {
    let surfaces = state.window_surfaces(window);
    if surfaces.is_empty() {
        return None;
    }
    let mut hash = DefaultHasher::new();
    for (sid, at) in surfaces {
        let bits = |r: Rect| [r.x, r.y, r.w, r.h].map(f32::to_bits);
        (sid, bits(at)).hash(&mut hash);
        // Not the store's revision of the surface: Poise's own notes on it, such as a frame kept
        // for a resize, change that too.
        if let Some(surface) = state.scene.surfaces.get(sid) {
            (surface.commit_count, surface.alpha_multiplier.to_bits()).hash(&mut hash);
            if let Some((buffer, placement)) = surface.shown(false) {
                (buffer.id, placement.sample_rect(buffer).map(bits)).hash(&mut hash);
            }
        }
    }
    Some(hash.finish())
}

/// Global logical damage rects → buffer-local physical rects of `geo`.
pub(super) fn damage_to_buffer(
    geo: &CaptureGeometry,
    damage: &[Rect],
) -> Vec<(i32, i32, i32, i32)> {
    let full = vec![(0, 0, geo.size.0 as i32, geo.size.1 as i32)];
    if damage.is_empty() {
        return full;
    }
    let mut out = Vec::new();
    for d in damage {
        let Some(hit) = d.intersection(geo.logical) else {
            continue;
        };
        let x0 = ((hit.x - geo.logical.x) * geo.scale).floor().max(0.0) as i32;
        let y0 = ((hit.y - geo.logical.y) * geo.scale).floor().max(0.0) as i32;
        let x1 =
            (((hit.x + hit.w - geo.logical.x) * geo.scale).ceil() as i32).min(geo.size.0 as i32);
        let y1 =
            (((hit.y + hit.h - geo.logical.y) * geo.scale).ceil() as i32).min(geo.size.1 as i32);
        if x1 > x0 && y1 > y0 {
            out.push((x0, y0, x1 - x0, y1 - y0));
        }
    }
    if out.is_empty() { full } else { out }
}

pub(super) fn damage_hits(geo: &CaptureGeometry, damage: &[Rect]) -> bool {
    damage.iter().any(|d| d.intersects(geo.logical))
}

pub(super) fn push_damage(list: &mut Vec<Rect>, rects: &[Rect]) {
    list.extend_from_slice(rects);
    if list.len() > MAX_DAMAGE_RECTS {
        let union = list.iter().copied().reduce(Rect::union);
        list.clear();
        list.extend(union);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo() -> CaptureGeometry {
        CaptureGeometry {
            logical: Rect::new(100.0, 0.0, 200.0, 100.0),
            size: (400, 200),
            scale: 2.0,
        }
    }

    #[test]
    fn empty_damage_reports_full_buffer() {
        assert_eq!(damage_to_buffer(&geo(), &[]), vec![(0, 0, 400, 200)]);
    }

    #[test]
    fn damage_is_translated_scaled_and_clipped() {
        let d = [Rect::new(90.0, 10.0, 20.0, 10.0)];
        assert_eq!(damage_to_buffer(&geo(), &d), vec![(0, 20, 20, 20)]);
        assert!(damage_hits(&geo(), &d));
        assert!(!damage_hits(&geo(), &[Rect::new(0.0, 0.0, 50.0, 50.0)]));
    }

    #[test]
    fn damage_lists_collapse_when_long() {
        let mut list = Vec::new();
        for i in 0..(MAX_DAMAGE_RECTS + 1) {
            push_damage(&mut list, &[Rect::new(i as f32, 0.0, 1.0, 1.0)]);
        }
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0],
            Rect::new(0.0, 0.0, (MAX_DAMAGE_RECTS + 1) as f32, 1.0)
        );
    }
}
