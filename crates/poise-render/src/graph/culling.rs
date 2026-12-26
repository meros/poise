//! What need not be drawn: windows behind opaque ones, and what is outside of the damage.

use poise_math::{Point, Rect};
use poise_scene::{ResolvedNode, SceneNodeKind};

/// Most damage rectangles a frame keeps before they are merged into their bounding box, as
/// `DamageTracker::add_rect` does.
pub(super) const MAX_EXPANDED_DAMAGE_RECTS: usize = 64;

/// What culling reads of one node of a paint order: whether it takes part, the footprint it may
/// be culled by, and what it reads below and hides while it is drawn.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CullNode {
    /// Drawn on the output, and not a group.
    pub(crate) takes_part: bool,
    pub(crate) is_window: bool,
    /// Its footprint on the output, which nodes in front may cover.
    pub(crate) target: Option<Rect>,
    /// The backdrop regions it samples (glass, blur) while drawn.
    pub(crate) reads: Vec<Rect>,
    /// It draws an x-ray blur, which keeps every non-window node below it.
    pub(crate) xray: bool,
    /// The opaque footprint it hides what is below by while drawn.
    pub(crate) occluder: Option<Rect>,
}

pub(crate) fn cull_node(node: &ResolvedNode, output_rect: Rect, inv_scale: f32) -> CullNode {
    if !node_visible_on_output(node, output_rect)
        || matches!(node.kind, SceneNodeKind::Root | SceneNodeKind::Group { .. })
    {
        return CullNode::default();
    }
    let is_window = matches!(
        node.kind,
        SceneNodeKind::BackdropBlur { .. }
            | SceneNodeKind::WindowShadow { .. }
            | SceneNodeKind::HaloOutline { .. }
            | SceneNodeKind::SurfaceInstance { .. }
            | SceneNodeKind::CrossfadeSurface { .. }
    );
    let target = node
        .world_bounds
        .union(node.surface_bounds)
        .intersection(output_rect);
    let mut reads = Vec::new();
    let mut xray = false;
    if let Some(glass) = &node.glass {
        let reach = glass.material.backdrop_margin();
        for s in &glass.shapes {
            let world_shape = Rect::new(
                node.world_bounds.x + s.rect.x,
                node.world_bounds.y + s.rect.y,
                s.rect.w,
                s.rect.h,
            );
            if let Some(r) = world_shape.expand(reach).intersection(output_rect) {
                reads.push(r);
            }
        }
    }
    if let SceneNodeKind::BackdropBlur { blur, .. } = node.kind {
        let (real, xray_opacity) = backdrop_opacities(node);
        xray = xray_opacity > 0.0;
        if real > 0.0 {
            let reach = blur.reach() * inv_scale;
            if let Some(r) = node.world_bounds.expand(reach).intersection(output_rect) {
                reads.push(r);
            }
        }
    }
    CullNode {
        takes_part: true,
        is_window,
        target,
        reads,
        xray,
        occluder: opaque_occluder_rect(node, output_rect),
    }
}

/// Front-to-back opaque occlusion culling over `paint_list`.
///
/// Culls any visible node whose on-output footprint is completely covered by opaque non-rounded
/// untransformed surfaces in front of it, while preserving any node whose pixels are read by an
/// active (non-culled) `BackdropBlur`, `XrayBlur`, or `LiquidGlass` node in front of it.
pub(super) fn compute_occlusion_culling(
    paint_list: &[ResolvedNode],
    output_rect: Rect,
    scale: f32,
) -> (Vec<bool>, usize, Vec<CullNode>, Vec<bool>) {
    let mut culled = vec![false; paint_list.len()];
    let mut xray_seen = vec![false; paint_list.len()];
    let mut nodes = vec![CullNode::default(); paint_list.len()];
    let mut culled_count = 0usize;
    let mut occluders: Vec<Rect> = Vec::new();
    let mut backdrop_reads: Vec<Rect> = Vec::new();
    let mut xray_active = false;
    let inv_scale = 1.0 / scale.clamp(0.25, 8.0);

    for (idx, node) in paint_list.iter().enumerate().rev() {
        let c = cull_node(node, output_rect, inv_scale);
        xray_seen[idx] = xray_active;
        if c.takes_part {
            let needed_for_xray = xray_active && !c.is_window;
            if let Some(target) = c.target
                && !needed_for_xray
                && !backdrop_reads.iter().any(|r| r.intersects(target))
                && rect_fully_covered_by(target, &occluders)
            {
                culled[idx] = true;
                culled_count += 1;
            } else {
                // Non-culled node: what it samples from below, and what it hides.
                backdrop_reads.extend_from_slice(&c.reads);
                xray_active |= c.xray;
                if let Some(occ) = c.occluder {
                    occluders.push(occ);
                }
            }
        }
        nodes[idx] = c;
    }

    (culled, culled_count, nodes, xray_seen)
}

/// Return the opaque rectangular footprint of `node` clipped to `output_rect`, if `node` is a
/// solid, non-rounded, untransformed, opaque occluder.
fn opaque_occluder_rect(node: &ResolvedNode, output_rect: Rect) -> Option<Rect> {
    if node.opacity < 0.999
        || node.clip.is_some_and(|c| !c.is_sharp())
        || !node.world_transform.is_pure_2d_translation()
        || node.glass.is_some()
        || node.fill_key.is_some()
    {
        return None;
    }
    match &node.kind {
        SceneNodeKind::SurfaceInstance { .. } | SceneNodeKind::LayerSurface { .. } => {
            if node.buffer.is_some_and(|b| b.opaque) {
                node.surface_bounds.intersection(output_rect)
            } else {
                None
            }
        }
        SceneNodeKind::SolidRect { color } if color.a >= 0.999 => {
            node.world_bounds.intersection(output_rect)
        }
        _ => None,
    }
    .and_then(|r| match node.clip_rect {
        // The clip is snapped to whole pixels when drawn: only what stays inside its inner
        // whole-pixel box surely hides what is below.
        Some(c) => r.intersection(c.inset(1.0)),
        None => Some(r),
    })
}

/// Subtract `cut` from `rect`, pushing non-empty residual rectangles into `out`.
pub(crate) fn subtract_rect(rect: Rect, cut: Rect, out: &mut Vec<Rect>) {
    let Some(hit) = rect.intersection(cut) else {
        out.push(rect);
        return;
    };
    const EPS: f32 = 1e-3;
    // Top strip
    let top_h = hit.y - rect.y;
    if top_h > EPS {
        out.push(Rect::new(rect.x, rect.y, rect.w, top_h));
    }
    // Bottom strip
    let bot_h = rect.bottom() - hit.bottom();
    if bot_h > EPS {
        out.push(Rect::new(rect.x, hit.bottom(), rect.w, bot_h));
    }
    // Left middle strip
    let left_w = hit.x - rect.x;
    if left_w > EPS {
        out.push(Rect::new(rect.x, hit.y, left_w, hit.h));
    }
    // Right middle strip
    let right_w = rect.right() - hit.right();
    if right_w > EPS {
        out.push(Rect::new(hit.right(), hit.y, right_w, hit.h));
    }
}

/// Returns `true` when `target` is 100% covered by the union of `occluders`.
///
/// Caps residual fragmentation at 64 pieces so worst-case runtime stays bounded.
pub(crate) fn rect_fully_covered_by(target: Rect, occluders: &[Rect]) -> bool {
    if target.is_empty() || occluders.is_empty() {
        return false;
    }
    let mut remaining = vec![target];
    let mut next = Vec::new();
    for &occ in occluders {
        if remaining.is_empty() {
            return true;
        }
        next.clear();
        for r in &remaining {
            subtract_rect(*r, occ, &mut next);
            if next.len() > 64 {
                return false;
            }
        }
        std::mem::swap(&mut remaining, &mut next);
    }
    remaining.is_empty()
}

/// Grow the damage that meets `region` by `radius`, because a backdrop read there changes as far
/// as it samples. A grown piece that an existing rectangle already covers is dropped, and a list
/// longer than [`MAX_EXPANDED_DAMAGE_RECTS`] collapses to its bounding box, so many overlapping
/// blur regions cannot multiply the list once per node.
pub(crate) fn expand_damage_for_region(
    damage: &mut Vec<Rect>,
    region: Rect,
    radius: f32,
    output_rect: Rect,
) {
    if radius <= 0.0 || region.is_empty() {
        return;
    }
    let existing = damage.len();
    for i in 0..existing {
        let Some(hit) = damage[i].intersection(region) else {
            continue;
        };
        let Some(clipped) = hit.expand(radius).intersection(output_rect) else {
            continue;
        };
        if damage.iter().any(|d| rect_covers(*d, clipped)) {
            continue;
        }
        // The new piece may swallow pieces this call added before it.
        let mut j = existing;
        while j < damage.len() {
            if rect_covers(clipped, damage[j]) {
                damage.swap_remove(j);
            } else {
                j += 1;
            }
        }
        damage.push(clipped);
    }
    if damage.len() > MAX_EXPANDED_DAMAGE_RECTS {
        let merged = damage.drain(..).fold(Rect::ZERO, |acc, r| acc.union(r));
        damage.push(merged);
    }
}

/// True when the node's scene `clip_rect` hides some of what it draws (half a pixel of slack).
pub(super) fn clip_rect_cuts(node: &ResolvedNode) -> bool {
    node.clip_rect
        .is_some_and(|c| !rect_covers(c.expand(0.5), node.world_bounds.union(node.surface_bounds)))
}

pub(super) fn rect_covers(outer: Rect, inner: Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// The opacities at which a `BackdropBlur` draws what really lies under it and, over that, the
/// x-ray blur, so that together they cover as `node.opacity` does and `content_below` of what
/// shows is real. One of them is 0 except while a tile goes from one to the other.
pub(super) fn backdrop_opacities(node: &ResolvedNode) -> (f32, f32) {
    let real = match node.kind {
        SceneNodeKind::BackdropBlur { xray: true, .. } => node.content_below,
        _ => 1.0,
    };
    if real <= 0.0 {
        return (0.0, node.opacity);
    }
    if real >= 1.0 {
        return (node.opacity, 0.0);
    }
    let over = (1.0 - real) * node.opacity;
    (1.0 - (1.0 - node.opacity) / (1.0 - over), over)
}

pub(crate) fn node_visible_on_output(node: &ResolvedNode, output_rect: Rect) -> bool {
    if !node.world_bounds.intersects(output_rect) {
        return false;
    }
    if node.clip_rect.is_some_and(|c| {
        !c.intersects(output_rect) || !c.intersects(node.world_bounds.union(node.surface_bounds))
    }) {
        return false;
    }
    if let Some(only) = node.only_output {
        let center = Point::new(
            output_rect.x + output_rect.w * 0.5,
            output_rect.y + output_rect.h * 0.5,
        );
        if !only.contains(center) {
            return false;
        }
    }
    true
}
