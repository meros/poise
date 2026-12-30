//! From a node to what the renderer draws: in the coordinates of the world, with its buffer, its
//! clips and its glass.

use std::sync::{Arc, LazyLock};

use poise_math::{ColorDescription, Mat4, Rect, RenderingIntent, Squircle};
use poise_types::{FillKey, LayerEffects, WindowId};

use super::SceneGraph;
use super::node::{CrossfadeParams, HeavySides, HitTag, SceneNode, SceneNodeId, SceneNodeKind};
use crate::blur_region::shapes_within;
use crate::surface::{
    BufferHandle, EffectShape, InputRegion, SurfaceEffectShapeState, SurfaceId, SurfaceSource,
};

/// What a client gets that asks for a blur and has no `layer_effects` of its own.
static ASKED_BLUR: LazyLock<LayerEffects> = LazyLock::new(|| LayerEffects {
    blur: true,
    ..LayerEffects::default()
});

/// Flattened, transform-resolved draw/hit-test item in back-to-front paint order.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedNode {
    pub id: SceneNodeId,
    pub kind: SceneNodeKind,
    pub local_rect: Rect,
    pub world_transform: Mat4,
    pub world_bounds: Rect,
    /// World-space bounds actually covered by the surface buffer when rendered 1:1 (equals
    /// `world_bounds` for clones, non-surface nodes, and surfaces that fill their node).
    pub surface_bounds: Rect,
    /// Local-space rect `src_rect` of `buffer` is drawn into (`local_rect` unless the surface is
    /// smaller than its node); `surface_bounds` is its world-space bound.
    pub draw_rect: Rect,
    pub opacity: f32,
    pub desaturation: f32,
    /// Effective world-scaled $C^2$ squircle clip (for renderers drawing `world_bounds`).
    pub clip: Option<Squircle>,
    /// Unscaled local-space $C^2$ squircle clip matching `local_rect` (for exact hit-testing).
    pub local_clip: Option<Squircle>,
    /// Ancestor `Group` squircle clips that also bound hit-testing on this node. Shared by every
    /// node under the same groups.
    pub ancestor_clips: Arc<[ResolvedClip]>,
    /// World-space intersection of this node's and its ancestors' `clip_rect`s: nothing of the
    /// node is drawn or hit outside it.
    pub clip_rect: Option<Rect>,
    pub buffer: Option<BufferHandle>,
    /// Optional `wp_viewporter` source crop rectangle in buffer pixels.
    pub src_rect: Option<Rect>,
    /// Surface-local logical input region (`wl_surface.set_input_region`).
    pub input_region: InputRegion,
    pub needs_offscreen_clip: bool,
    /// The node's [`HitTag`]; `Auto` for nodes a composition mode injected.
    pub hit: HitTag,
    /// For an x-ray `BackdropBlur`: how much of its backdrop is what really lies under it, not the
    /// x-ray blur. 0 while no other window's content does, 1 once enough of it does.
    pub content_below: f32,
    /// Nothing below shows through the surface: its buffer has no alpha, or the client's opaque
    /// region covers all that is drawn of it. (`buffer.opaque` is the buffer's format alone.)
    pub opaque: bool,
    /// Present when this surface has an active backdrop glass/blur effect.
    pub glass: Option<ResolvedGlass>,
    /// Marker paint to take out of `buffer` because glass stands in for it.
    pub fill_key: Option<FillKey>,
    /// When `Some`, restrict rendering of this node to the output matching this rect.
    pub only_output: Option<Rect>,
    /// Effective colorimetry of this surface (default sRGB when unset or non-surface).
    pub color_description: ColorDescription,
    /// Preferred rendering intent for mapping this surface's colorimetry to an output.
    pub rendering_intent: RenderingIntent,
}

impl ResolvedNode {
    /// World-space rect where `damage`, a rect of `buffer` in buffer pixels, is drawn: the part
    /// of it inside `src_rect` (the crop that `xdg_surface.set_window_geometry` and
    /// `wp_viewporter` make) mapped onto `draw_rect`, clipped to what of the node is drawn.
    /// `None` when none of it is on screen.
    #[must_use]
    pub fn buffer_damage_to_world(&self, damage: Rect) -> Option<Rect> {
        let buf = self.buffer?;
        let src = self
            .src_rect
            .unwrap_or_else(|| Rect::new(0.0, 0.0, buf.width as f32, buf.height as f32));
        if src.w <= 0.0 || src.h <= 0.0 {
            return None;
        }
        let hit = damage.intersection(src)?;
        let dst = self.draw_rect;
        let (sx, sy) = (dst.w / src.w, dst.h / src.h);
        let local = Rect::new(
            dst.x + (hit.x - src.x) * sx,
            dst.y + (hit.y - src.y) * sy,
            hit.w * sx,
            hit.h * sy,
        );
        let world = self.world_transform.transform_rect_aabb(local);
        let visible = self.clip_rect.map_or(Some(self.world_bounds), |c| {
            c.intersection(self.world_bounds)
        })?;
        world.intersection(visible)
    }

    #[must_use]
    pub fn window_id(&self) -> Option<WindowId> {
        match self.kind {
            SceneNodeKind::SurfaceInstance { window, .. }
            | SceneNodeKind::CrossfadeSurface { window, .. }
            | SceneNodeKind::CloneNode { window, .. } => window,
            _ => None,
        }
    }

    #[must_use]
    pub fn surface_id(&self) -> Option<SurfaceId> {
        self.kind.surface_id()
    }

    #[must_use]
    pub fn is_clone(&self) -> bool {
        matches!(self.kind, SceneNodeKind::CloneNode { .. })
    }
}

/// Resolved ancestor `WindowGroup` clip mask carried down to descendants for exact hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedClip {
    pub world_transform: Mat4,
    pub local_rect: Rect,
    pub clip: Squircle,
}

/// Resolved liquid-glass / backdrop effect attached to a rendered surface node.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGlass {
    /// Exact rounded/feathered shapes from the corner of what is drawn, in logical pixels of the
    /// output: as large as the views above the node show them.
    pub shapes: Vec<EffectShape>,
    /// Active per-namespace material parameters.
    pub material: LayerEffects,
    /// Alpha multiplier (`wp_alpha_modifier_v1` × node opacity) scaling glass frost & tint together.
    pub effective_alpha: f32,
}

impl ResolvedGlass {
    /// As a view that scales by `sx` and `sy` shows it.
    pub(super) fn scaled(mut self, sx: f32, sy: f32) -> Self {
        if (sx - 1.0).abs() > 1e-4 || (sy - 1.0).abs() > 1e-4 {
            let s = sx.min(sy);
            for shape in &mut self.shapes {
                let r = shape.rect;
                shape.rect = Rect::new(r.x * sx, r.y * sy, r.w * sx, r.h * sy);
                shape.radii = shape.radii.map(|r| r * s);
                shape.feather *= s;
            }
        }
        self
    }
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedMedia {
    pub(super) buffer: Option<BufferHandle>,
    pub(super) src_rect: Option<Rect>,
    pub(super) draw_rect: Rect,
    pub(super) input_region: InputRegion,
    pub(super) needs_offscreen: bool,
    pub(super) surf_alpha: f32,
    pub(super) glass: Option<ResolvedGlass>,
    pub(super) color_description: ColorDescription,
    pub(super) rendering_intent: RenderingIntent,
}

impl ResolvedMedia {
    /// No client's picture: all of `local_rect` is the renderer's.
    fn plain(local_rect: Rect) -> Self {
        Self {
            buffer: None,
            src_rect: None,
            draw_rect: local_rect,
            input_region: InputRegion::Infinite,
            needs_offscreen: false,
            surf_alpha: 1.0,
            glass: None,
            color_description: ColorDescription::srgb(),
            rendering_intent: RenderingIntent::Perceptual,
        }
    }

    /// The whole picture of `src` in all of `local_rect`, without glass, taking input everywhere.
    fn of_surface(
        src: Option<&SurfaceSource>,
        frozen: bool,
        local_rect: Rect,
        rounded: bool,
    ) -> Self {
        let plain = Self::plain(local_rect);
        let Some(src) = src else {
            return plain;
        };
        Self {
            buffer: src.effective_buffer(frozen),
            needs_offscreen: rounded && src.has_subsurfaces(),
            surf_alpha: src.alpha_multiplier,
            color_description: src.effective_color_description(),
            rendering_intent: src.rendering_intent,
            ..plain
        }
    }
}

/// What to sample of the picture of `src`, and where: as large as its client drew it, cut where it
/// is larger than `local_rect`.
fn clipped_sample(
    src: Option<&SurfaceSource>,
    frozen: bool,
    local_rect: Rect,
) -> (Option<Rect>, Rect) {
    let Some((buffer, placement)) = src.and_then(|s| s.shown(frozen)) else {
        return (None, local_rect);
    };
    let (crop, (w, h)) = placement.clipped_sample(buffer, (local_rect.w, local_rect.h));
    (crop, Rect::new(local_rect.x, local_rect.y, w, h))
}

fn input_region_of(src: Option<&SurfaceSource>) -> InputRegion {
    src.map_or(InputRegion::Infinite, |s| s.input_region.clone())
}

impl SceneGraph {
    /// What `node` draws, given what it inherits; `None` when it is faded out completely.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_node(
        &self,
        node: &SceneNode,
        world_transform: Mat4,
        opacity: f32,
        desaturation: f32,
        only_output: Option<Rect>,
        child_offscreen_clip: bool,
        clip_rect: Option<Rect>,
        ancestor_clips: &Arc<[ResolvedClip]>,
    ) -> Option<ResolvedNode> {
        let resolved = self.resolve_kind_media(&node.kind, node.clip, node.local_rect, opacity);
        let final_opacity = (opacity * resolved.surf_alpha).clamp(0.0, 1.0);
        if final_opacity <= 0.001 {
            return None;
        }
        let world_bounds = world_transform.transform_rect_aabb(node.local_rect);
        let surface_bounds = world_transform.transform_rect_aabb(resolved.draw_rect);
        let (sx, sy) = world_transform.approx_2d_scale();
        let world_scale = sx.min(sy).max(1e-4);
        let world_clip = scale_squircle(node.clip, world_scale);
        let world_kind = self
            .repeats_edges(node, &resolved)
            .unwrap_or_else(|| scale_kind_geometry(&node.kind, sx, sy));
        Some(ResolvedNode {
            id: node.id,
            kind: world_kind,
            local_rect: node.local_rect,
            world_transform,
            world_bounds,
            surface_bounds,
            draw_rect: resolved.draw_rect,
            opacity: final_opacity,
            desaturation,
            clip: world_clip,
            local_clip: node.clip,
            ancestor_clips: Arc::clone(ancestor_clips),
            clip_rect,
            buffer: resolved.buffer,
            opaque: self.is_opaque(&node.kind, resolved.buffer),
            src_rect: resolved.src_rect,
            input_region: resolved.input_region,
            needs_offscreen_clip: resolved.needs_offscreen
                || (child_offscreen_clip
                    && matches!(
                        node.kind,
                        SceneNodeKind::SurfaceInstance { .. }
                            | SceneNodeKind::CrossfadeSurface { .. }
                    )),
            hit: node.hit,
            content_below: 0.0,
            glass: resolved.glass.map(|g| g.scaled(sx, sy)),
            fill_key: self.fill_key_for(&node.kind),
            only_output,
            color_description: resolved.color_description,
            rendering_intent: resolved.rendering_intent,
        })
    }

    /// A window whose client has not drawn the size it was asked for, and whose picture is too
    /// small for its place, is drawn as a cross-fade from that picture to itself: at its own size,
    /// with its last pixels repeated over the rest.
    fn repeats_edges(&self, node: &SceneNode, drawn: &ResolvedMedia) -> Option<SceneNodeKind> {
        let SceneNodeKind::SurfaceInstance {
            surface,
            window: Some(window),
            ..
        } = node.kind
        else {
            return None;
        };
        let (place, picture) = (node.local_rect, drawn.draw_rect);
        let short = picture.w < place.w - 0.5 || picture.h < place.h - 0.5;
        if !short || picture.is_empty() || !self.surfaces.get(surface)?.lags {
            return None;
        }
        Some(SceneNodeKind::CrossfadeSurface {
            surface,
            window: Some(window),
            params: Box::new(CrossfadeParams {
                old_buffer: drawn.buffer?,
                old_src_rect: drawn.src_rect,
                old_logical_size: (picture.w, picture.h),
                blend: 1.0,
            }),
        })
    }

    /// See [`ResolvedNode::opaque`].
    pub(super) fn is_opaque(&self, kind: &SceneNodeKind, buffer: Option<BufferHandle>) -> bool {
        let Some(buffer) = buffer else {
            return false;
        };
        if buffer.opaque {
            return true;
        }
        // The region belongs to the buffer that is live, not to a frozen picture.
        kind.surface_id()
            .and_then(|id| self.surfaces.get(id))
            .is_some_and(|s| s.live_buffer == Some(buffer) && !s.is_translucent())
    }

    /// What a node of this `kind` shows, before the views above it.
    pub(super) fn resolve_kind_media(
        &self,
        kind: &SceneNodeKind,
        clip: Option<Squircle>,
        local_rect: Rect,
        node_opacity: f32,
    ) -> ResolvedMedia {
        let rounded = clip.is_some_and(|c| !c.is_sharp());
        match kind {
            SceneNodeKind::SurfaceInstance {
                surface,
                use_frozen_snapshot,
                ..
            } => {
                let src = self.surfaces.get(*surface);
                let media =
                    ResolvedMedia::of_surface(src, *use_frozen_snapshot, local_rect, rounded);
                let (src_rect, draw_rect) = clipped_sample(src, *use_frozen_snapshot, local_rect);
                // No buffer, nothing on screen: see `resolve_surface_glass`.
                let glass = media.buffer.and(src).and_then(|s| {
                    self.resolve_surface_glass(
                        s,
                        None,
                        (local_rect, clip),
                        node_opacity * media.surf_alpha,
                    )
                });
                ResolvedMedia {
                    src_rect,
                    draw_rect,
                    input_region: input_region_of(src),
                    glass,
                    ..media
                }
            }
            SceneNodeKind::CrossfadeSurface {
                surface, params, ..
            } => {
                let src = self.surfaces.get(*surface);
                let media = ResolvedMedia::of_surface(src, false, local_rect, rounded);
                let (src_rect, draw_rect) = match src.and_then(|s| s.shown(false)) {
                    Some((b, placement)) => {
                        let content = placement.content_bounds(b);
                        (
                            placement.sample_rect(b),
                            Rect::new(
                                local_rect.x,
                                local_rect.y,
                                content.w.max(1.0),
                                content.h.max(1.0),
                            ),
                        )
                    }
                    _ => (None, local_rect),
                };
                let glass = src.and_then(|s| {
                    self.resolve_surface_glass(
                        s,
                        None,
                        (local_rect, clip),
                        node_opacity * media.surf_alpha,
                    )
                });
                ResolvedMedia {
                    buffer: media.buffer.or(Some(params.old_buffer)),
                    src_rect,
                    draw_rect,
                    input_region: input_region_of(src),
                    glass,
                    ..media
                }
            }
            SceneNodeKind::LayerSurface { surface, namespace } => {
                let src = self.surfaces.get(*surface);
                let media = ResolvedMedia::of_surface(src, false, local_rect, rounded);
                let (src_rect, draw_rect) = clipped_sample(src, false, local_rect);
                let glass = media.buffer.and(src).and_then(|s| {
                    self.resolve_surface_glass(
                        s,
                        Some(namespace.as_str()),
                        (local_rect, clip),
                        node_opacity * media.surf_alpha,
                    )
                });
                ResolvedMedia {
                    src_rect,
                    draw_rect,
                    input_region: input_region_of(src),
                    glass,
                    ..media
                }
            }
            SceneNodeKind::CloneNode { source, cut, .. } => {
                let src = self.surfaces.get(*source);
                let src_rect =
                    src.and_then(|s| s.shown(false))
                        .and_then(|(b, placement)| match cut {
                            Some(cut) => Some(cut.sample(local_rect, placement.sample_rect(b), b)),
                            None => placement.sample_rect(b),
                        });
                ResolvedMedia {
                    src_rect,
                    ..ResolvedMedia::of_surface(src, false, local_rect, rounded)
                }
            }
            SceneNodeKind::Group { offscreen_required } => ResolvedMedia {
                needs_offscreen: *offscreen_required || rounded,
                ..ResolvedMedia::plain(local_rect)
            },
            SceneNodeKind::LiquidGlassRect {
                material,
                radii,
                feather,
            } => {
                let shows = node_opacity > 0.001
                    && !local_rect.is_empty()
                    && material.has_backdrop_effect();
                ResolvedMedia {
                    glass: shows.then(|| ResolvedGlass {
                        shapes: vec![EffectShape {
                            rect: Rect::new(0.0, 0.0, local_rect.w, local_rect.h),
                            radii: *radii,
                            feather: *feather,
                        }],
                        material: (**material).clone(),
                        effective_alpha: node_opacity,
                    }),
                    ..ResolvedMedia::plain(local_rect)
                }
            }
            _ => ResolvedMedia::plain(local_rect),
        }
    }

    pub(super) fn fill_key_for(&self, kind: &SceneNodeKind) -> Option<FillKey> {
        let ns = match kind {
            SceneNodeKind::LayerSurface { namespace, .. } => namespace.as_str(),
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. }
            | SceneNodeKind::CloneNode {
                source: surface, ..
            } => self.surfaces.get(*surface)?.layer_namespace.as_deref()?,
            _ => return None,
        };
        self.layer_effects.get(ns)?.active_fill_key()
    }

    /// The glass of a client's surface that has something to show.
    ///
    /// Only for a surface with a buffer. A client that hides a layer surface and opens it again
    /// keeps the `wl_surface`, and with it the shapes of the last time: glass drawn before the
    /// first new buffer stood where the card was then, which may be on a larger output, and jumped
    /// when the buffer came. The shapes stay, because a client that opens at the same place does
    /// not send them again.
    ///
    /// A material that the config has for the namespace goes before the plain blur of a client
    /// that asks for one, also when it says no. Of the two protocols that say where,
    /// `wlrfx_background_effect_shape_v1` goes first: its shapes are exact.
    fn resolve_surface_glass(
        &self,
        src: &SurfaceSource,
        explicit_ns: Option<&str>,
        (local_rect, clip): (Rect, Option<Squircle>),
        effective_alpha: f32,
    ) -> Option<ResolvedGlass> {
        if effective_alpha <= 0.001 {
            return None;
        }
        let region = src.blur_region.as_deref();
        let configured = explicit_ns
            .or(src.layer_namespace.as_deref())
            .and_then(|ns| self.layer_effects.get(ns));
        let material = match (configured, region) {
            (Some(material), _) => material,
            (None, Some(_)) => &ASKED_BLUR,
            (None, None) => return None,
        };
        if !material.has_backdrop_effect() {
            return None;
        }
        let shapes = match (&src.effect_shape, region) {
            (SurfaceEffectShapeState::Explicit(list), _) => list.clone(),
            (SurfaceEffectShapeState::Unset, Some(region)) => {
                let offset = src.content_offset();
                let corner = clip.map_or(0.0, |c| c.radius);
                let size = (local_rect.w, local_rect.h);
                shapes_within(region, (offset.x, offset.y), size, corner)
            }
            (SurfaceEffectShapeState::Unset, None) => {
                // As in SwayFX, glass needs the client to say where its cards are: filling the
                // whole surface would turn a transparent apron into glass.
                if material.liquid_glass || local_rect.is_empty() {
                    return None;
                }
                vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, local_rect.w, local_rect.h),
                    radii: [material.corner_radius; 4],
                    feather: 0.0,
                }]
            }
        };
        // No shapes: the client wants no effect this commit.
        if shapes.is_empty() {
            return None;
        }
        // A client that says where its blur is has the last word: what it leaves clear there is
        // meant to show the blur. An opaque buffer has no clear parts, and its alpha may be anything.
        let says_where =
            region.is_some() || matches!(src.effect_shape, SurfaceEffectShapeState::Explicit(_));
        let opaque = src.shown(false).is_some_and(|(buffer, _)| buffer.opaque);
        Some(ResolvedGlass {
            shapes,
            material: LayerEffects {
                blur_ignore_transparent: material.blur_ignore_transparent && !says_where && !opaque,
                ..material.clone()
            },
            effective_alpha,
        })
    }
}

pub(super) fn scale_squircle(clip: Option<Squircle>, scale: f32) -> Option<Squircle> {
    if (scale - 1.0).abs() <= 1e-4 {
        return clip;
    }
    clip.map(|c| c.scaled(scale))
}

pub(super) fn scale_kind_geometry(kind: &SceneNodeKind, sx: f32, sy: f32) -> SceneNodeKind {
    if (sx - 1.0).abs() <= 1e-4 && (sy - 1.0).abs() <= 1e-4 {
        return kind.clone();
    }
    let s = sx.min(sy).max(1e-4);
    match kind {
        SceneNodeKind::HaloOutline {
            color,
            thickness,
            rim_highlight,
            heavy,
        } => SceneNodeKind::HaloOutline {
            color: *color,
            thickness: (*thickness) * s,
            rim_highlight: *rim_highlight,
            heavy: heavy.as_deref().map(|heavy| {
                Box::new(HeavySides {
                    by: heavy.by.map(|by| by * s),
                    ..*heavy
                })
            }),
        },
        SceneNodeKind::WindowShadow {
            color,
            blur_radius,
            offset,
        } => SceneNodeKind::WindowShadow {
            color: *color,
            blur_radius: (*blur_radius) * s,
            offset: [offset[0] * sx, offset[1] * sy],
        },
        SceneNodeKind::LiquidGlassRect {
            material,
            radii,
            feather,
        } => SceneNodeKind::LiquidGlassRect {
            material: material.clone(),
            radii: radii.map(|r| r * s),
            feather: (*feather) * s,
        },
        _ => kind.clone(),
    }
}
