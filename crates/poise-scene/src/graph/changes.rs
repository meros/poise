//! What changed on the screen between two frames: each node's place and a fingerprint of how it
//! looks are compared.

use std::collections::BTreeMap;
use std::hash::Hash;
use std::hash::Hasher;

use poise_math::{LinearRgba, Mat4, Rect, Squircle};
use poise_types::LayerEffects;

use super::SceneGraph;
use super::node::{SceneNodeKind, SceneOverride};
use super::order::PaintCacheKey;
use super::resolve::ResolvedNode;
use crate::damage::NodeDamageState;
use crate::fingerprint::Fingerprint;

impl SceneGraph {
    /// Diff the current resolved paint order against the previous committed frame snapshot in
    /// world space, automatically emitting exact `old_world_aabb ∪ new_world_aabb` damage rects
    /// for added, removed, moved/resized, animated, visually modified, or reordered nodes.
    ///
    /// Returns the world-space damage rects emitted by this diff (empty when unchanged).
    pub fn commit_damage_diff(&mut self) -> Vec<Rect> {
        let key = self.cache_key();
        if self.last_damage_key == Some(key) && self.last_damage_snapshot.is_some() {
            return Vec::new();
        }

        let (paint_list, damage) = self.paint_order_and_damage();
        if let Some(emitted) = self.diff_patched(key, &paint_list, &damage) {
            return emitted;
        }
        let curr: Vec<NodeDamageState> = paint_list
            .iter()
            .zip(damage.iter())
            .enumerate()
            .map(
                |(idx, (node, &(world_aabb, visual_fingerprint)))| NodeDamageState {
                    id: node.id,
                    world_aabb,
                    visual_fingerprint,
                    buffer: node.buffer,
                    paint_order: idx as u32,
                },
            )
            .collect();

        let emitted = if let Some(prev) = &self.last_damage_snapshot {
            let mut consumed_surfaces = Vec::new();
            let rects = self.damage.diff_snapshots(prev, &curr, |_, next| {
                let node = &paint_list[next.paint_order as usize];
                let sid = node.surface_id()?;
                let src = self.surfaces.get(sid)?;
                if src.pending_damage.is_empty() {
                    return None;
                }
                let buf = node.buffer?;
                if buf.width == 0 || buf.height == 0 {
                    return None;
                }
                let world_rects: Vec<Rect> = src
                    .pending_damage
                    .iter()
                    .filter_map(|&d| node.buffer_damage_to_world(d))
                    .collect();
                consumed_surfaces.push(sid);
                // Empty when the client damaged only what is not seen: nothing to redraw.
                Some(world_rects)
            });
            for sid in consumed_surfaces {
                let _ = self.surfaces.take_damage(sid);
            }
            rects
        } else {
            let mut initial = Vec::with_capacity(curr.len());
            for state in &curr {
                if !state.world_aabb.is_empty() {
                    self.damage.add_rect(state.world_aabb);
                    initial.push(state.world_aabb);
                }
            }
            initial
        };

        self.last_damage_snapshot = Some(curr);
        self.last_damage_key = Some(self.cache_key());
        self.diffed_at(key);
        emitted
    }

    /// The paint order of `key` was diffed: what is patched from now on differs from that.
    fn diffed_at(&mut self, key: PaintCacheKey) {
        let cache = (self.paint_cache.get_mut()).unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.key == Some(key) {
            cache.since = Some(key);
            cache.patched.clear();
        }
    }

    /// The damage diff of a paint order that was only patched since the last diff: only the
    /// patched entries are compared, and written into the snapshot. `None` when that cannot be
    /// (the list was built anew, or the snapshot is of another list).
    fn diff_patched(
        &mut self,
        key: PaintCacheKey,
        paint_list: &[ResolvedNode],
        damage: &[(Rect, u64)],
    ) -> Option<Vec<Rect>> {
        let cache = (self.paint_cache.get_mut()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let since = cache.since?;
        if cache.key != Some(key) || self.last_damage_key != Some(since) {
            return None;
        }
        let prev = self.last_damage_snapshot.as_mut()?;
        if prev.len() != paint_list.len() {
            return None;
        }
        let mut patched = std::mem::take(&mut cache.patched);
        patched.sort_unstable();
        patched.dedup();
        if patched
            .iter()
            .any(|&i| prev.get(i).is_none_or(|p| p.id != paint_list[i].id))
        {
            cache.patched = patched;
            return None;
        }
        let mut emitted = Vec::new();
        let mut consumed_surfaces = Vec::new();
        for &idx in &patched {
            let node = &paint_list[idx];
            let (world_aabb, visual_fingerprint) = damage[idx];
            let next = NodeDamageState {
                id: node.id,
                world_aabb,
                visual_fingerprint,
                buffer: node.buffer,
                paint_order: idx as u32,
            };
            let surfaces = &self.surfaces;
            // A patched entry keeps its index: it is never reordered.
            self.damage.diff_node(
                Some(&prev[idx]),
                &next,
                false,
                &mut |_, _| {
                    let sid = node.surface_id()?;
                    let src = surfaces.get(sid)?;
                    if src.pending_damage.is_empty() {
                        return None;
                    }
                    let buf = node.buffer?;
                    if buf.width == 0 || buf.height == 0 {
                        return None;
                    }
                    let world_rects: Vec<Rect> = (src.pending_damage.iter())
                        .filter_map(|&d| node.buffer_damage_to_world(d))
                        .collect();
                    consumed_surfaces.push(sid);
                    Some(world_rects)
                },
                &mut emitted,
            );
            prev[idx] = next;
        }
        for sid in consumed_surfaces {
            let _ = self.surfaces.take_damage(sid);
        }
        patched.clear();
        cache.patched = patched;
        self.last_damage_key = Some(key);
        cache.since = Some(key);
        Some(emitted)
    }
}

fn build_node_damage_state(node: &ResolvedNode, paint_order: u32) -> NodeDamageState {
    let mut world_aabb = node.world_bounds.union(node.surface_bounds);
    if let Some(clip) = node.clip_rect {
        world_aabb = world_aabb.intersection(clip).unwrap_or(Rect::ZERO);
    }
    if let SceneNodeKind::BackdropBlur { blur, .. } = node.kind {
        let reach = blur.reach();
        if reach > 0.0 && !world_aabb.is_empty() {
            world_aabb = world_aabb.expand(reach);
        }
    }
    if let Some(glass) = &node.glass {
        let reach = glass.material.backdrop_reach();
        if reach > 0.0 && !world_aabb.is_empty() {
            world_aabb = world_aabb.expand(reach);
        }
    }

    let mut h = Fingerprint::default();
    hash_kind(&mut h, &node.kind);
    hash_mat4(&mut h, node.world_transform);
    hash_f32(&mut h, node.opacity);
    hash_f32(&mut h, node.desaturation);
    hash_squircle(&mut h, node.clip);
    hash_squircle(&mut h, node.local_clip);
    if let Some(c) = node.clip_rect {
        1u8.hash(&mut h);
        hash_rect(&mut h, c);
    } else {
        0u8.hash(&mut h);
    }
    if let Some(sr) = node.src_rect {
        1u8.hash(&mut h);
        hash_rect(&mut h, sr);
    } else {
        0u8.hash(&mut h);
    }
    node.needs_offscreen_clip.hash(&mut h);
    if let Some(g) = &node.glass {
        1u8.hash(&mut h);
        hash_f32(&mut h, g.effective_alpha);
        hash_layer_effect(&mut h, &g.material);
        g.shapes.len().hash(&mut h);
        for s in &g.shapes {
            hash_rect(&mut h, s.rect);
            for r in s.radii {
                hash_f32(&mut h, r);
            }
            hash_f32(&mut h, s.feather);
        }
    } else {
        0u8.hash(&mut h);
    }
    if let Some(fk) = node.fill_key {
        1u8.hash(&mut h);
        for c in fk.color {
            hash_f32(&mut h, c);
        }
        hash_f32(&mut h, fk.alpha);
        hash_f32(&mut h, fk.tolerance);
        hash_f32(&mut h, fk.ramp);
    } else {
        0u8.hash(&mut h);
    }
    if let Some(oo) = node.only_output {
        1u8.hash(&mut h);
        hash_rect(&mut h, oo);
    } else {
        0u8.hash(&mut h);
    }
    std::mem::discriminant(&node.rendering_intent).hash(&mut h);
    node.color_description.is_hdr().hash(&mut h);

    NodeDamageState {
        id: node.id,
        world_aabb,
        visual_fingerprint: h.finish(),
        buffer: node.buffer,
        paint_order,
    }
}

pub(super) fn damage_key(node: &ResolvedNode) -> (Rect, u64) {
    let state = build_node_damage_state(node, 0);
    (state.world_aabb, state.visual_fingerprint)
}

fn hash_kind(h: &mut Fingerprint, kind: &SceneNodeKind) {
    std::mem::discriminant(kind).hash(h);
    match kind {
        SceneNodeKind::Root | SceneNodeKind::Wallpaper => {}
        SceneNodeKind::Group { offscreen_required } => offscreen_required.hash(h),
        SceneNodeKind::SurfaceInstance {
            surface,
            window,
            use_frozen_snapshot,
        } => {
            surface.hash(h);
            window.hash(h);
            use_frozen_snapshot.hash(h);
        }
        SceneNodeKind::CrossfadeSurface {
            surface,
            window,
            params,
        } => {
            surface.hash(h);
            window.hash(h);
            params.old_buffer.id.hash(h);
            params.old_buffer.generation.hash(h);
            if let Some(r) = params.old_src_rect {
                1u8.hash(h);
                hash_rect(h, r);
            } else {
                0u8.hash(h);
            }
            hash_f32(h, params.old_logical_size.0);
            hash_f32(h, params.old_logical_size.1);
            hash_f32(h, params.blend);
            if let Some(c) = params.edge_fill_color {
                1u8.hash(h);
                hash_linear_rgba(h, c);
            } else {
                0u8.hash(h);
            }
            hash_f32(h, params.edge_fill_alpha);
        }
        SceneNodeKind::LayerSurface { surface, namespace } => {
            surface.hash(h);
            namespace.hash(h);
        }
        SceneNodeKind::CloneNode {
            source,
            window,
            prefer_mipmapped,
            cut,
        } => {
            source.hash(h);
            window.hash(h);
            prefer_mipmapped.hash(h);
            cut.is_some().hash(h);
            if let Some(cut) = cut {
                hash_rect(h, cut.full);
                cut.rounded.is_some().hash(h);
                if let Some(rounded) = cut.rounded {
                    hash_rect(h, rounded.rect);
                    for radius in rounded.radii {
                        hash_f32(h, radius);
                    }
                }
            }
        }
        SceneNodeKind::SolidRect { color } => hash_linear_rgba(h, *color),
        SceneNodeKind::HaloOutline {
            color,
            thickness,
            rim_highlight,
            heavy,
        } => {
            hash_linear_rgba(h, *color);
            hash_f32(h, *thickness);
            hash_f32(h, *rim_highlight);
            if let Some(heavy) = heavy {
                hash_linear_rgba(h, heavy.color);
                for by in heavy.by {
                    hash_f32(h, by);
                }
            }
        }
        SceneNodeKind::BackdropBlur {
            surface,
            blur,
            xray,
        } => {
            surface.hash(h);
            blur.enabled.hash(h);
            blur.passes.hash(h);
            hash_f32(h, blur.radius);
            hash_f32(h, blur.noise);
            hash_f32(h, blur.brightness);
            hash_f32(h, blur.contrast);
            hash_f32(h, blur.saturation);
            xray.hash(h);
        }
        SceneNodeKind::WindowShadow {
            color,
            blur_radius,
            offset,
        } => {
            hash_f32(h, color.r);
            hash_f32(h, color.g);
            hash_f32(h, color.b);
            hash_f32(h, color.a);
            hash_f32(h, *blur_radius);
            hash_f32(h, offset[0]);
            hash_f32(h, offset[1]);
        }
        SceneNodeKind::LiquidGlassRect {
            material,
            radii,
            feather,
        } => {
            hash_layer_effect(h, material);
            for r in radii {
                hash_f32(h, *r);
            }
            hash_f32(h, *feather);
        }
        SceneNodeKind::TabSlot {
            container,
            child,
            window,
            is_leaf,
            active,
            focused,
            color,
        } => {
            container.hash(h);
            child.hash(h);
            window.hash(h);
            is_leaf.hash(h);
            active.hash(h);
            focused.hash(h);
            hash_linear_rgba(h, *color);
        }
        SceneNodeKind::TextLabel {
            text,
            color,
            font_size,
            font,
            names: _,
        } => {
            text.hash(h);
            hash_linear_rgba(h, *color);
            hash_f32(h, *font_size);
            font.hash(h);
        }
    }
}

pub(super) fn hash_overrides(overrides: &[SceneOverride]) -> u64 {
    let mut h = Fingerprint::default();
    overrides.len().hash(&mut h);
    for ov in overrides {
        match ov {
            SceneOverride::HideBaseLayer { backdrop_color } => {
                0u8.hash(&mut h);
                hash_linear_rgba(&mut h, *backdrop_color);
            }
            SceneOverride::InjectNode {
                id,
                kind,
                local_rect,
                transform,
                opacity,
                clip,
                z_index,
            } => {
                1u8.hash(&mut h);
                id.hash(&mut h);
                hash_kind(&mut h, kind);
                hash_rect(&mut h, *local_rect);
                hash_mat4(&mut h, *transform);
                hash_f32(&mut h, *opacity);
                hash_squircle(&mut h, *clip);
                z_index.hash(&mut h);
            }
        }
    }
    h.finish()
}

pub(super) fn hash_layer_effects(effects: &BTreeMap<String, LayerEffects>) -> u64 {
    let mut h = Fingerprint::default();
    effects.len().hash(&mut h);
    for (ns, fx) in effects {
        ns.hash(&mut h);
        hash_layer_effect(&mut h, fx);
    }
    h.finish()
}

fn hash_layer_effect(h: &mut Fingerprint, fx: &LayerEffects) {
    fx.blur.hash(h);
    fx.blur_ignore_transparent.hash(h);
    hash_f32(h, fx.corner_radius);
    fx.liquid_glass.hash(h);
    fx.surface.as_str().hash(h);
    hash_f32(h, fx.refraction);
    hash_f32(h, fx.dispersion);
    hash_f32(h, fx.samples);
    hash_f32(h, fx.reflection);
    hash_f32(h, fx.lensing);
    hash_f32(h, fx.frost_radius);
    hash_f32(h, fx.absorb);
    hash_f32(h, fx.photochromic);
    hash_f32(h, fx.specular);
    hash_f32(h, fx.frost);
    hash_f32(h, fx.shine);
    hash_f32(h, fx.reflect_blur);
    hash_f32(h, fx.contact_angle);
    hash_f32(h, fx.tail);
    hash_f32(h, fx.tail_length);
    hash_f32(h, fx.bezel);
    hash_f32(h, fx.thickness);
    hash_f32(h, fx.mask_threshold);
    fx.fill_color.hash(h);
    hash_f32(h, fx.fill_alpha);
    fx.fill_key.hash(h);
    hash_f32(h, fx.fill_key_alpha);
    hash_f32(h, fx.fill_key_tolerance);
    hash_f32(h, fx.fill_key_ramp);
}

fn hash_squircle(h: &mut Fingerprint, c: Option<Squircle>) {
    match c {
        Some(sq) => {
            1u8.hash(h);
            hash_f32(h, sq.radius);
            hash_f32(h, sq.exponent);
            hash_f32(h, sq.past[0]);
            hash_f32(h, sq.past[1]);
        }
        None => 0u8.hash(h),
    }
}

fn hash_linear_rgba(h: &mut Fingerprint, c: LinearRgba) {
    hash_f32(h, c.r);
    hash_f32(h, c.g);
    hash_f32(h, c.b);
    hash_f32(h, c.a);
}

fn hash_mat4(h: &mut Fingerprint, m: Mat4) {
    for col in m.cols {
        for v in col {
            hash_f32(h, v);
        }
    }
}

fn hash_rect(h: &mut Fingerprint, r: Rect) {
    hash_f32(h, r.x);
    hash_f32(h, r.y);
    hash_f32(h, r.w);
    hash_f32(h, r.h);
}

#[inline]
pub(super) fn hash_f32(h: &mut Fingerprint, v: f32) {
    // Normalize -0.0 and 0.0 so they hash identically.
    let bits = if v == 0.0 {
        0.0_f32.to_bits()
    } else {
        v.to_bits()
    };
    bits.hash(h);
}
