//! From the nodes of the scene to the operations that draw them.

use std::collections::{BTreeMap, HashSet};

#[cfg(any(feature = "gles", feature = "vulkan"))]
use poise_math::whole_pixel;
use poise_math::{LinearRgba, Rect};
use poise_scene::{BufferHandle, HeavySides, ResolvedNode, SceneGraph, SceneNodeKind, SurfaceId};
use poise_types::WindowBlur;

use super::culling::{
    CullNode, backdrop_opacities, expand_damage_for_region, node_visible_on_output,
};
use super::planes::collect_subsurface_group_ops;
use super::{PassId, RenderPass};
use crate::copies::COPY_BELOW;
use crate::{DrawOp, PassKind};

/// What a compile records for a kept graph to patch it ([`crate::KeptGraph`]).
#[derive(Debug, Default)]
pub(crate) struct Recorded {
    pub(crate) culled: Vec<bool>,
    pub(crate) cull: Vec<CullNode>,
    pub(crate) overlay: HashSet<usize>,
    /// For each entry of the paint order, what of the main pass and the passes it wrote.
    pub(crate) records: Vec<NodeRecord>,
    pub(crate) growths: Vec<(usize, Rect, f32)>,
    /// For each entry, whether an x-ray blur was drawn in front of it when culling decided it:
    /// what is not part of a window is kept behind one.
    pub(crate) xray_seen: Vec<bool>,
    /// The x-ray blur of the whole output, and the entry it was drawn with.
    pub(crate) xray: Option<(WindowBlur, Option<usize>)>,
    /// Nothing in the graph depends on more than its own node (an offscreen group, a shared
    /// mipmap pass) besides the x-ray blur, so that a node can be written again alone.
    pub(crate) patchable: bool,
}

/// What one entry of the paint order wrote into a graph.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct NodeRecord {
    pub(crate) ops: std::ops::Range<usize>,
    pub(crate) passes: std::ops::Range<usize>,
    /// The clip in force after it, which the next entry starts from.
    pub(crate) exit_clip: Option<Rect>,
    /// The surface it draws, which the graph counts among its sources.
    pub(crate) source: Option<SurfaceId>,
}

/// What a compile writes while it walks the paint order, one node at a time
/// ([`Emitter::emit`]). A kept graph ([`crate::KeptGraph`]) writes a changed node again with one.
pub(crate) struct Emitter<'s> {
    pub(crate) scene: &'s SceneGraph,
    pub(crate) paint_list: &'s [ResolvedNode],
    pub(crate) culled: &'s [bool],
    pub(crate) overlay_node_indices: &'s HashSet<usize>,
    pub(crate) output_rect: Rect,
    pub(crate) scale: f32,
    pub(crate) passes: Vec<RenderPass>,
    /// How many passes come before `passes[0]`: a node written again in place keeps its ids.
    pub(crate) pass_base: usize,
    pub(crate) main_deps: Vec<PassId>,
    pub(crate) mipmap_passes: BTreeMap<SurfaceId, PassId>,
    pub(crate) unique_sources: BTreeMap<SurfaceId, ()>,
    pub(crate) expanded_damage: Vec<Rect>,
    /// Each growth of the damage, in order: the node, the region read and how far.
    pub(crate) growths: Vec<(usize, Rect, f32)>,
    pub(crate) ops: Vec<DrawOp>,
    pub(crate) consumed_by_group: HashSet<usize>,
    pub(crate) xray_blur: Option<WindowBlur>,
    pub(crate) current_clip: Option<Rect>,
}

impl Emitter<'_> {
    /// `surface` is drawn from its copy at `at`.
    fn copy(&mut self, surface: SurfaceId, buffer: BufferHandle, place: Rect) {
        if let Some(PassId(id)) = self.mipmap_passes.get(&surface) {
            let pass = &mut self.passes[id - self.pass_base];
            if let PassKind::MipmapDownscale { at, .. } = &mut pass.kind {
                *at = at.union(place);
            }
            return;
        }
        let kind = PassKind::MipmapDownscale {
            source: surface,
            buffer,
            at: place,
        };
        let id = self.copy_pass(kind);
        self.mipmap_passes.insert(surface, id);
    }

    fn copy_pass(&mut self, kind: PassKind) -> PassId {
        let id = PassId(self.pass_base + self.passes.len());
        self.passes.push(RenderPass {
            id,
            depends_on: Vec::new(),
            kind,
        });
        self.main_deps.push(id);
        id
    }

    /// Grow the damage where node `node_idx` reads `region` as far as `radius`.
    fn grow(&mut self, node_idx: usize, region: Rect, radius: f32) {
        self.growths.push((node_idx, region, radius));
        expand_damage_for_region(&mut self.expanded_damage, region, radius, self.output_rect);
    }

    /// The passes and operations of the node at `node_idx`, which is drawn.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn emit(&mut self, node_idx: usize) {
        let paint_list = self.paint_list;
        let node = &paint_list[node_idx];
        if node.clip_rect != self.current_clip {
            self.current_clip = node.clip_rect;
            self.ops.push(DrawOp::Clip {
                rect: self.current_clip,
            });
        }
        if part_of_window(&node.kind)
            && let Some(blur) = self.xray_blur.take()
        {
            let pass_id = PassId(self.pass_base + self.passes.len());
            self.passes.push(RenderPass {
                id: pass_id,
                depends_on: Vec::new(),
                kind: PassKind::BackdropBlur {
                    region: self.output_rect,
                    blur,
                    xray: true,
                },
            });
            self.main_deps.push(pass_id);
            self.ops.push(DrawOp::XrayBlur { blur });
        }

        // Emit Liquid Glass pass before the surface if resolved glass is active.
        if let Some(glass) = &node.glass {
            let scaled_frost = glass.material.effective_blur_radius() * glass.effective_alpha;
            let pass_id = PassId(self.pass_base + self.passes.len());
            self.passes.push(RenderPass {
                id: pass_id,
                depends_on: Vec::new(),
                kind: PassKind::LiquidGlass {
                    node_id: node.id,
                    shapes: glass.shapes.clone(),
                    material: glass.material.clone(),
                    effective_alpha: glass.effective_alpha,
                    scaled_frost_radius: scaled_frost,
                },
            });
            self.main_deps.push(pass_id);

            // A change under or near a card changes the card as far as the material reads.
            let reach = glass.material.backdrop_reach();
            if reach > 0.0 {
                for s in &glass.shapes {
                    let world_shape = Rect::new(
                        node.world_bounds.x + s.rect.x,
                        node.world_bounds.y + s.rect.y,
                        s.rect.w,
                        s.rect.h,
                    );
                    self.grow(node_idx, world_shape, reach);
                }
            }

            self.ops.push(DrawOp::LiquidGlassOverlay {
                node_id: node.id,
                origin: node.surface_bounds,
                shapes: glass.shapes.clone(),
                material: glass.material.clone(),
                effective_alpha: glass.effective_alpha,
                surface_buffer: node.buffer,
                surface_src_rect: node.src_rect,
            });
        }

        match &node.kind {
            SceneNodeKind::SolidRect { color } => {
                self.ops.push(DrawOp::SolidRect {
                    rect: node.world_bounds,
                    local_rect: node.local_rect,
                    world_transform: node.world_transform,
                    color: *color,
                    opacity: node.opacity,
                    clip: node.clip,
                });
            }
            SceneNodeKind::Wallpaper => {
                self.ops.push(DrawOp::Wallpaper {
                    rect: node.world_bounds,
                    opacity: node.opacity,
                });
            }
            SceneNodeKind::TabSlot { color, .. } => {
                if color.a > 0.001 {
                    self.ops.push(DrawOp::SolidRect {
                        rect: node.world_bounds,
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        color: *color,
                        opacity: node.opacity,
                        clip: node.clip,
                    });
                }
            }
            SceneNodeKind::TextLabel {
                text,
                color,
                font_size,
                font,
                ..
            } => {
                if !text.is_empty() {
                    self.ops.push(DrawOp::Text {
                        rect: node.world_bounds,
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        text: text.clone(),
                        color: *color,
                        font_size: *font_size,
                        font: font.clone(),
                        opacity: node.opacity,
                    });
                }
            }
            SceneNodeKind::HaloOutline {
                color,
                thickness,
                rim_highlight,
                heavy,
            } => {
                let (own, inherited) =
                    split_opacity(node.opacity, self.scene.get(node.id).map(|n| n.opacity));
                self.ops.push(DrawOp::HaloOutline {
                    rect: node.world_bounds,
                    local_rect: node.local_rect,
                    world_transform: node.world_transform,
                    color: LinearRgba {
                        a: color.a * own,
                        ..*color
                    },
                    thickness: *thickness,
                    heavy: heavy.as_deref().map(|heavy| HeavySides {
                        color: LinearRgba {
                            a: heavy.color.a * own,
                            ..heavy.color
                        },
                        ..*heavy
                    }),
                    opacity: inherited,
                    clip: node.clip,
                    rim_highlight: *rim_highlight,
                });
            }
            SceneNodeKind::LiquidGlassRect { .. } => {
                // Backdrop Liquid Glass pass already emitted via `node.glass`.
            }
            SceneNodeKind::BackdropBlur { blur, .. } => {
                let (real, xray) = backdrop_opacities(node);
                if real > 0.0 {
                    let pass_id = PassId(self.pass_base + self.passes.len());
                    self.passes.push(RenderPass {
                        id: pass_id,
                        depends_on: Vec::new(),
                        kind: PassKind::BackdropBlur {
                            region: node.world_bounds,
                            blur: *blur,
                            xray: false,
                        },
                    });
                    self.main_deps.push(pass_id);
                }
                let reach = blur.reach() / self.scale;
                self.grow(node_idx, node.world_bounds.expand(reach), reach);
                // The real one first: it reads the scene, which must not hold the other yet.
                for (xray, opacity) in [(false, real), (true, xray)] {
                    if opacity > 0.0 {
                        self.ops.push(DrawOp::BackdropBlurOverlay {
                            node_id: node.id,
                            rect: node.world_bounds,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            blur: *blur,
                            xray,
                            opacity,
                            clip: node.clip,
                        });
                    }
                }
            }
            SceneNodeKind::WindowShadow {
                color,
                blur_radius,
                offset,
            } => {
                let grown = node.world_bounds.inset(*blur_radius);
                self.ops.push(DrawOp::WindowShadow {
                    window: Rect::new(grown.x - offset[0], grown.y - offset[1], grown.w, grown.h),
                    clip: node.clip,
                    color: *color,
                    blur_radius: *blur_radius,
                    offset: *offset,
                    opacity: node.opacity,
                });
            }
            SceneNodeKind::CrossfadeSurface {
                surface, params, ..
            } => {
                let new_buffer = node.buffer.unwrap_or(params.old_buffer);
                self.unique_sources.insert(*surface, ());
                let crossfade_op = DrawOp::CrossfadeSurface {
                    node_id: node.id,
                    surface: *surface,
                    old_buffer: params.old_buffer,
                    old_src_rect: params.old_src_rect,
                    old_logical_size: params.old_logical_size,
                    new_buffer,
                    new_src_rect: node.src_rect,
                    new_logical_size: (
                        node.surface_bounds.w.max(1.0),
                        node.surface_bounds.h.max(1.0),
                    ),
                    local_rect: node.local_rect,
                    world_transform: node.world_transform,
                    world_bounds: node.world_bounds,
                    blend: params.blend,
                    edge_fill_color: params.edge_fill_color,
                    edge_fill_alpha: params.edge_fill_alpha,
                    opacity: if node.needs_offscreen_clip && node.clip.is_some() {
                        1.0
                    } else {
                        node.opacity
                    },
                    clip: if node.needs_offscreen_clip && node.clip.is_some() {
                        None
                    } else {
                        node.clip
                    },
                    srgb_blend: true,
                    color_description: node.color_description.clone(),
                    rendering_intent: node.rendering_intent,
                };
                if node.needs_offscreen_clip
                    && let Some(clip) = node.clip
                {
                    let mut group_ops = vec![crossfade_op];
                    collect_subsurface_group_ops(
                        self.scene,
                        *surface,
                        self.paint_list,
                        node_idx,
                        self.culled,
                        self.overlay_node_indices,
                        &mut self.consumed_by_group,
                        &mut self.unique_sources,
                        &mut group_ops,
                    );
                    let pass_id = PassId(self.pass_base + self.passes.len());
                    self.passes.push(RenderPass {
                        id: pass_id,
                        depends_on: Vec::new(),
                        kind: PassKind::OffscreenGroup {
                            node_id: node.id,
                            surface: *surface,
                            clip,
                            bounds: node.world_bounds,
                            ops: group_ops,
                        },
                    });
                    self.main_deps.push(pass_id);
                    self.ops.push(DrawOp::OffscreenGroup {
                        pass_id,
                        bounds: node.world_bounds,
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        clip,
                        opacity: node.opacity,
                    });
                } else {
                    self.ops.push(crossfade_op);
                }
            }
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::LayerSurface { surface, .. } => {
                if let Some(buffer) = node.buffer {
                    self.unique_sources.insert(*surface, ());
                    let use_offscreen = node.needs_offscreen_clip && node.clip.is_some();
                    let small = drawn_small(node, buffer);
                    if small {
                        self.copy(*surface, buffer, node.surface_bounds);
                    }
                    let surf_op = DrawOp::Surface {
                        node_id: node.id,
                        surface: *surface,
                        buffer,
                        src_rect: node.src_rect,
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        world_bounds: node.surface_bounds,
                        opacity: if use_offscreen { 1.0 } else { node.opacity },
                        clip: if use_offscreen { None } else { node.clip },
                        rounded: None,
                        fill_key: node.fill_key,
                        srgb_blend: matches!(node.kind, SceneNodeKind::SurfaceInstance { .. }),
                        is_clone: false,
                        mipmapped: small,
                        color_description: node.color_description.clone(),
                        rendering_intent: node.rendering_intent,
                    };
                    if use_offscreen && let Some(clip) = node.clip {
                        let mut group_ops = vec![surf_op];
                        collect_subsurface_group_ops(
                            self.scene,
                            *surface,
                            self.paint_list,
                            node_idx,
                            self.culled,
                            self.overlay_node_indices,
                            &mut self.consumed_by_group,
                            &mut self.unique_sources,
                            &mut group_ops,
                        );
                        for op in &group_ops[1..] {
                            if let DrawOp::Surface {
                                surface,
                                buffer,
                                world_bounds,
                                mipmapped: true,
                                ..
                            } = op
                            {
                                self.copy(*surface, *buffer, *world_bounds);
                            }
                        }
                        // The group covers what the surface alone would: its quad, not
                        // the node's bounds, which a buffer a pixel wider than the logical
                        // size makes a fraction larger and which would move the clip's
                        // anti-aliased edge out by a pixel when a subsurface appears.
                        let pass_id = PassId(self.pass_base + self.passes.len());
                        self.passes.push(RenderPass {
                            id: pass_id,
                            depends_on: Vec::new(),
                            kind: PassKind::OffscreenGroup {
                                node_id: node.id,
                                surface: *surface,
                                clip,
                                bounds: node.surface_bounds,
                                ops: group_ops,
                            },
                        });
                        self.main_deps.push(pass_id);
                        self.ops.push(DrawOp::OffscreenGroup {
                            pass_id,
                            bounds: node.surface_bounds,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            clip,
                            opacity: node.opacity,
                        });
                    } else {
                        self.ops.push(surf_op);
                    }
                }
            }
            SceneNodeKind::CloneNode { source, cut, .. } => {
                if let Some(buffer) = node.buffer {
                    self.unique_sources.insert(*source, ());
                    let small = clone_from_copy(node, self.scale);
                    if small {
                        self.copy(*source, buffer, node.world_bounds);
                    }
                    self.ops.push(DrawOp::Surface {
                        node_id: node.id,
                        surface: *source,
                        buffer,
                        src_rect: node.src_rect,
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        world_bounds: node.world_bounds,
                        opacity: node.opacity,
                        clip: node.clip,
                        rounded: cut.as_ref().and_then(|cut| cut.rounded),
                        fill_key: node.fill_key,
                        srgb_blend: true,
                        is_clone: true,
                        mipmapped: small,
                        color_description: node.color_description.clone(),
                        rendering_intent: node.rendering_intent,
                    });
                }
            }
            SceneNodeKind::Root | SceneNodeKind::Group { .. } => {}
        }
    }
}

/// Whether a node is part of a window, which the x-ray pass is drawn before.
pub(crate) fn part_of_window(kind: &SceneNodeKind) -> bool {
    matches!(
        kind,
        SceneNodeKind::BackdropBlur { .. }
            | SceneNodeKind::WindowShadow { .. }
            | SceneNodeKind::HaloOutline { .. }
            | SceneNodeKind::SurfaceInstance { .. }
            | SceneNodeKind::CrossfadeSurface { .. }
    )
}

/// The blur of the x-ray pass, which blurs the whole output once for every x-ray backdrop: the
/// first x-ray backdrop that is drawn decides it.
pub(crate) fn shared_xray_blur(
    paint_list: &[ResolvedNode],
    culled: &[bool],
    output_rect: Rect,
) -> Option<WindowBlur> {
    paint_list
        .iter()
        .enumerate()
        .find_map(|(i, n)| match n.kind {
            SceneNodeKind::BackdropBlur { blur, .. }
                if backdrop_opacities(n).1 > 0.0
                    && !culled[i]
                    && node_visible_on_output(n, output_rect) =>
            {
                Some(blur)
            }
            _ => None,
        })
}

/// The surface a drawn node counts among the graph's sources, as [`Emitter::emit`] does.
pub(crate) fn drawn_source(node: &ResolvedNode) -> Option<SurfaceId> {
    match node.kind {
        SceneNodeKind::SurfaceInstance { surface, .. }
        | SceneNodeKind::LayerSurface { surface, .. } => node.buffer.map(|_| surface),
        SceneNodeKind::CrossfadeSurface { surface, .. } => Some(surface),
        SceneNodeKind::CloneNode { source, .. } => node.buffer.map(|_| source),
        _ => None,
    }
}

/// Whether `node` is drawn so much smaller than its window that it is drawn from a copy.
pub(super) fn drawn_small(node: &ResolvedNode, buffer: BufferHandle) -> bool {
    let (sx, sy) = node.world_transform.approx_2d_scale();
    sx.min(sy) < COPY_BELOW && buffer.width.max(buffer.height) > 32
}

/// Whether the clone `node` is drawn from the small copy of its window at `scale`. The cut picture
/// of a window can have any size, so it asks for a copy only below the size a window does.
pub(crate) fn clone_from_copy(node: &ResolvedNode, scale: f32) -> bool {
    let SceneNodeKind::CloneNode {
        prefer_mipmapped: true,
        cut,
        ..
    } = &node.kind
    else {
        return false;
    };
    let Some(buffer) = node.buffer else {
        return false;
    };
    if cut.is_none() {
        return true;
    }
    let (w, h) = node
        .src_rect
        .map_or((buffer.width as f32, buffer.height as f32), |r| (r.w, r.h));
    let shown = node.world_bounds;
    buffer.width.max(buffer.height) > 32
        && (shown.w * scale < w * COPY_BELOW || shown.h * scale < h * COPY_BELOW)
}

/// The physical start and length of the logical span `[start, start + len)` at `scale`, with
/// both edges rounded to whole pixels (wlroots' `scale_box`), so neighbours still meet exactly.
///
/// At a fractional scale a logical origin can land between two pixels (5 at 1.5 is 7.5); a
/// buffer drawn at the output's scale and sampled linearly there would be smeared across two
/// pixels in each axis.
///
/// [`whole_pixel`] keeps the result moving with a whole-pixel shift of the origin: an offscreen
/// group, whose origin is an output pixel, snaps its contents exactly as the output
/// does (a span at 1.5 on the output starts at -0.5000001 in a group whose origin is pixel 2).
#[cfg(any(feature = "gles", feature = "vulkan"))]
#[must_use]
pub(crate) fn snap_span(start: f32, len: f32, scale: f32) -> (f32, f32) {
    let p0 = whole_pixel(start * scale);
    let p1 = whole_pixel((start + len) * scale);
    (p0, (p1 - p0).max(0.0))
}

/// The part of a buffer to sample into a quad that [`snap_span`] snapped to `snapped` physical
/// pixels, so that the buffer keeps the texels-per-pixel it had at the logical `world` size.
///
/// A window narrower than its buffer is cropped to a fractional width while its clip moves; a
/// crop of 689.6 texels drawn into the 690 pixels of the snapped quad would be stretched by a
/// hair, which smears a 1 px pattern across the window. Growing the crop with the quad keeps
/// every texel on its own pixel (docs/ENGINE_AND_SHELL.md, "Never stretch").
#[must_use]
pub fn snapped_src(src: Rect, world: Rect, scale: f32, snapped: (f32, f32)) -> Rect {
    let (lw, lh) = (world.w * scale, world.h * scale);
    if lw <= 0.0 || lh <= 0.0 {
        return src;
    }
    Rect::new(
        src.x,
        src.y,
        src.w * (snapped.0 / lw),
        src.h * (snapped.1 / lh),
    )
}

/// The `(own, inherited)` parts of a node's resolved opacity. A node that is not in the scene (one
/// a mode injects) has nothing to inherit from.
fn split_opacity(resolved: f32, own: Option<f32>) -> (f32, f32) {
    match own {
        Some(own) if own > 0.001 => (own.min(1.0), (resolved / own.min(1.0)).clamp(0.0, 1.0)),
        _ => (resolved, 1.0),
    }
}
