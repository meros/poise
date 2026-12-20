use std::collections::BTreeMap;

use poise_math::{
    ColorDescription, LinearRgba, Mat4, Point, Rect, RenderingIntent, Spring, SpringConfig,
    SpringRect, Squircle, Srgba,
};
use poise_wm::{FillKey, LayerEffects, NodeId, WindowBlur, WindowId};
use serde::{Deserialize, Serialize};

use crate::damage::DamageTracker;
use crate::surface::{
    BufferHandle, EffectShape, InputRegion, SurfaceEffectShapeState, SurfaceId, SurfaceStore,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SceneNodeId(pub u64);

/// Parameters for a single-pass overlap-only resize crossfade (`SceneNodeKind::CrossfadeSurface`),
/// boxed to keep `SceneNodeKind` and `SceneOverride` compact on the stack.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrossfadeParams {
    pub old_buffer: BufferHandle,
    pub old_src_rect: Option<Rect>,
    pub old_logical_size: (f32, f32),
    pub blend: f32,
    pub scale_both: bool,
    pub edge_fill_color: Option<LinearRgba>,
    pub edge_fill_alpha: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SceneNodeKind {
    Root,
    /// Grouping node; `offscreen_required` automatically triggers when a rounded clip
    /// wraps multi-subsurface content to eliminate subsurface bleed.
    Group {
        offscreen_required: bool,
    },
    SurfaceInstance {
        surface: SurfaceId,
        window: Option<WindowId>,
        use_frozen_snapshot: bool,
    },
    /// Single-pass overlap-only resize crossfade between a retained pre-resize snapshot and the
    /// live surface (SwayFX PR #48 + PR #54):
    /// - Pure shrink/grow (`scale_both == false`): both frames render at 1:1 logical pixels
    ///   clipped to `local_rect`; the overlap blends linearly without double-darkening, while
    ///   `edge_fill_color` covers any newly exposed unpainted grow strip.
    /// - Mixed-sign resize (`scale_both == true`, e.g. `layout toggle split`): both frames scale
    ///   to `local_rect` and crossfade linearly so no corner is left uncovered.
    CrossfadeSurface {
        surface: SurfaceId,
        window: Option<WindowId>,
        params: Box<CrossfadeParams>,
    },
    /// `wlr-layer-shell` surface (bar, panel, OSD, lock, greeter) carrying namespace glass effects.
    LayerSurface {
        surface: SurfaceId,
        namespace: String,
    },
    /// Zero-copy secondary instance referencing an existing `SurfaceSource`.
    CloneNode {
        source: SurfaceId,
        window: Option<WindowId>,
        prefer_mipmapped: bool,
    },
    SolidRect {
        color: LinearRgba,
    },
    /// Hollow $C^2$ squircle outline ring with optional specular rim highlight
    /// (used for Oklch agent presence rims, provenance pulses, and ghost layout outlines).
    HaloOutline {
        color: LinearRgba,
        thickness: f32,
        rim_highlight: f32,
    },
    /// What lies behind the window of `surface`, blurred. Not painted while the surface is opaque.
    BackdropBlur {
        surface: SurfaceId,
        blur: WindowBlur,
        /// Show only what lies below every window. Nodes that do share one blur of the output.
        xray: bool,
    },
    /// Shadow of a window, outside the window only. The node is the window, moved by `offset` and
    /// grown by `blur_radius` on each side.
    WindowShadow {
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
    },
    /// Self-contained frosted Liquid Glass card/pill rendered via Dual-Kawase blur +
    /// `liquid_glass` refraction/bezel/specular shaders without requiring a Wayland layer surface.
    LiquidGlassRect {
        material: Box<poise_wm::LayerEffects>,
        radii: [f32; 4],
        feather: f32,
    },
    /// Interactive tab/stack header slot carrying its logical container/child target so Plane 3
    /// (`poise-input`) hit-tests tabs in paint order alongside windows, floating layers, and overlays.
    TabSlot {
        container: NodeId,
        child: NodeId,
        window: Option<WindowId>,
        is_leaf: bool,
        active: bool,
        focused: bool,
        color: LinearRgba,
    },
    /// Crisp compositor-rendered single-line text label (used for tab titles and chrome).
    TextLabel {
        text: String,
        color: LinearRgba,
        font_size: f32,
    },
}

#[derive(Debug, Clone)]
pub struct SceneNode {
    pub id: SceneNodeId,
    pub parent: Option<SceneNodeId>,
    pub children: Vec<SceneNodeId>,
    pub kind: SceneNodeKind,
    pub local_rect: Rect,
    pub transform: Mat4,
    pub opacity: f32,
    pub desaturation: f32,
    pub clip: Option<Squircle>,
    pub z_index: i32,
    pub visible: bool,
    /// When `Some`, this node is only drawn on the output covering this rectangle (used so a
    /// `workspace_transform` pushed past its output's edge does not bleed onto a neighbour).
    pub only_output: Option<Rect>,
    /// Presentation scale baked into `local_rect` (e.g. from `workspace_transform`), default `1.0`.
    pub surface_scale: f32,
    pub anim_rect: Option<SpringRect>,
    pub anim_opacity: Option<Spring>,
}

/// Non-destructive presentation override produced by the Composition Mode Stack
/// (e.g. `OverviewMode` / `ExposeMode`) without mutating `poise-wm` or base scene nodes.
#[derive(Debug, Clone)]
pub enum SceneOverride {
    /// Dim or hide base layer nodes while an overlay composition mode is active.
    HideBaseLayer { backdrop_color: LinearRgba },
    /// Inject a transient clone or decoration node for the current frame.
    InjectNode {
        id: SceneNodeId,
        kind: SceneNodeKind,
        local_rect: Rect,
        transform: Mat4,
        opacity: f32,
        clip: Option<Squircle>,
        z_index: i32,
    },
}

/// Resolved liquid-glass / backdrop effect attached to a rendered surface node.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGlass {
    /// Exact rounded/feathered shapes in surface-local logical coordinates.
    pub shapes: Vec<EffectShape>,
    /// Active per-namespace material parameters.
    pub material: LayerEffects,
    /// Alpha multiplier (`wp_alpha_modifier_v1` × node opacity) scaling glass frost & tint together.
    pub effective_alpha: f32,
}

/// Flattened, transform-resolved draw/hit-test item in back-to-front paint order.
#[derive(Debug, Clone)]
pub struct ResolvedNode {
    pub id: SceneNodeId,
    pub kind: SceneNodeKind,
    pub local_rect: Rect,
    pub world_transform: Mat4,
    pub world_bounds: Rect,
    /// World-space bounds actually covered by the surface buffer when rendered 1:1 (equals
    /// `world_bounds` for clones, non-surface nodes, and surfaces that fill their node).
    pub surface_bounds: Rect,
    pub opacity: f32,
    pub desaturation: f32,
    pub clip: Option<Squircle>,
    pub buffer: Option<BufferHandle>,
    /// Optional `wp_viewporter` source crop rectangle in buffer pixels.
    pub src_rect: Option<Rect>,
    /// Surface-local logical input region (`wl_surface.set_input_region`).
    pub input_region: InputRegion,
    pub needs_offscreen_clip: bool,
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
        match self.kind {
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. }
            | SceneNodeKind::LayerSurface { surface, .. }
            | SceneNodeKind::CloneNode {
                source: surface, ..
            } => Some(surface),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_clone(&self) -> bool {
        matches!(self.kind, SceneNodeKind::CloneNode { .. })
    }
}

/// Retained, transformable, multi-instanced scene graph (Plane 2).
#[derive(Debug, Clone)]
pub struct SceneGraph {
    next_id: u64,
    pub root: SceneNodeId,
    pub nodes: BTreeMap<SceneNodeId, SceneNode>,
    pub surfaces: SurfaceStore,
    pub damage: DamageTracker,
    pub overrides: Vec<SceneOverride>,
    /// Per-layer-shell-namespace glass/blur effects synced from `poise-wm`.
    pub layer_effects: BTreeMap<String, LayerEffects>,
}

impl Default for SceneGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneGraph {
    /// Where a node's surface-local (0,0) lies in the node's coordinates. It is the node's corner,
    /// except for a window that draws shadow margins: those hang outside the node.
    #[must_use]
    pub fn surface_origin(&self, id: SceneNodeId) -> Option<Point> {
        let node = self.nodes.get(&id)?;
        let offset = match node.kind {
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. } => self
                .surfaces
                .get(surface)
                .map_or(Point::ZERO, crate::surface::SurfaceSource::content_offset),
            _ => Point::ZERO,
        };
        Some(Point::new(
            node.local_rect.x - offset.x,
            node.local_rect.y - offset.y,
        ))
    }

    #[must_use]
    pub fn new() -> Self {
        let root = SceneNodeId(1);
        let mut nodes = BTreeMap::new();
        nodes.insert(
            root,
            SceneNode {
                id: root,
                parent: None,
                children: Vec::new(),
                kind: SceneNodeKind::Root,
                local_rect: Rect::ZERO,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                desaturation: 0.0,
                clip: None,
                z_index: 0,
                visible: true,
                only_output: None,
                surface_scale: 1.0,
                anim_rect: None,
                anim_opacity: None,
            },
        );
        Self {
            next_id: 2,
            root,
            nodes,
            surfaces: SurfaceStore::new(),
            damage: DamageTracker::new(),
            overrides: Vec::new(),
            layer_effects: BTreeMap::new(),
        }
    }

    pub fn add_node(
        &mut self,
        parent: SceneNodeId,
        kind: SceneNodeKind,
        local_rect: Rect,
    ) -> SceneNodeId {
        let id = SceneNodeId(self.next_id);
        self.next_id += 1;
        let node = SceneNode {
            id,
            parent: Some(parent),
            children: Vec::new(),
            kind,
            local_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            desaturation: 0.0,
            clip: None,
            z_index: 0,
            visible: true,
            only_output: None,
            surface_scale: 1.0,
            anim_rect: None,
            anim_opacity: None,
        };
        self.nodes.insert(id, node);
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(id);
        }
        self.damage.add_rect(local_rect);
        id
    }

    /// Create a zero-copy `CloneNode` pointing to an existing `SurfaceSource`.
    pub fn add_clone(
        &mut self,
        parent: SceneNodeId,
        source: SurfaceId,
        window: Option<WindowId>,
        local_rect: Rect,
        prefer_mipmapped: bool,
    ) -> SceneNodeId {
        self.add_node(
            parent,
            SceneNodeKind::CloneNode {
                source,
                window,
                prefer_mipmapped,
            },
            local_rect,
        )
    }

    pub fn remove_node(&mut self, id: SceneNodeId) {
        if id == self.root {
            return;
        }
        if let Some(node) = self.nodes.remove(&id) {
            self.damage.add_rect(node.local_rect);
            if let Some(parent_id) = node.parent
                && let Some(parent) = self.nodes.get_mut(&parent_id)
            {
                parent.children.retain(|&c| c != id);
            }
            for child in node.children {
                self.remove_node(child);
            }
        }
    }

    #[must_use]
    pub fn get(&self, id: SceneNodeId) -> Option<&SceneNode> {
        self.nodes.get(&id)
    }

    pub fn get_mut(&mut self, id: SceneNodeId) -> Option<&mut SceneNode> {
        self.nodes.get_mut(&id)
    }

    /// Set a spring-animated target rect for `id`, preserving any in-flight velocity.
    pub fn animate_rect_to(&mut self, id: SceneNodeId, target: Rect, config: SpringConfig) {
        if let Some(node) = self.nodes.get_mut(&id) {
            match &mut node.anim_rect {
                Some(spring) => {
                    spring.x.config = config;
                    spring.y.config = config;
                    spring.w.config = config;
                    spring.h.config = config;
                    spring.set_target(target);
                }
                None => {
                    let mut spring = SpringRect::new(node.local_rect, config);
                    spring.set_target(target);
                    node.anim_rect = Some(spring);
                }
            }
        }
    }

    /// Set non-destructive composition overrides (e.g. active OverviewMode).
    pub fn set_overrides(&mut self, overrides: Vec<SceneOverride>) {
        if !self.overrides.is_empty() || !overrides.is_empty() {
            self.damage.mark_full();
        }
        self.overrides = overrides;
    }

    /// Returns `true` if any node in the graph currently has an unsettled spring animation.
    #[must_use]
    pub fn has_active_animations(&self) -> bool {
        self.nodes.values().any(|n| {
            n.anim_rect.as_ref().is_some_and(|s| !s.is_settled())
                || n.anim_opacity.as_ref().is_some_and(|s| !s.is_settled())
        })
    }

    /// Advance all spring animations by `dt_secs`. Returns `true` if any animation is still running.
    pub fn tick(&mut self, dt_secs: f32) -> bool {
        let mut animating = false;
        let mut dirty_rects = Vec::new();
        for node in self.nodes.values_mut() {
            if let Some(spring) = &mut node.anim_rect {
                let prev = node.local_rect;
                let still = spring.step(dt_secs);
                let next = spring.current();
                if !prev.approx_eq(next, 0.01) {
                    dirty_rects.push(prev);
                    dirty_rects.push(next);
                    node.local_rect = next;
                }
                animating |= still;
            }
            if let Some(op_spring) = &mut node.anim_opacity {
                let prev = node.opacity;
                let still = op_spring.step(dt_secs);
                if (prev - op_spring.value).abs() > 1e-3 {
                    dirty_rects.push(node.local_rect);
                    node.opacity = op_spring.value.clamp(0.0, 1.0);
                }
                animating |= still;
            }
        }
        for r in dirty_rects {
            self.damage.add_rect(r);
        }
        animating
    }

    /// Compute the flattened back-to-front paint list (used by both `poise-render` and `poise-input`).
    #[must_use]
    pub fn collect_paint_order(&self) -> Vec<ResolvedNode> {
        let mut out = Vec::new();
        let hide_base = self.overrides.iter().find_map(|ov| match ov {
            SceneOverride::HideBaseLayer { backdrop_color } => Some(*backdrop_color),
            SceneOverride::InjectNode { .. } => None,
        });

        if let Some(backdrop_color) = hide_base {
            let root_rect = self
                .nodes
                .get(&self.root)
                .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |n| n.local_rect);
            out.push(ResolvedNode {
                id: SceneNodeId(u64::MAX - 1),
                kind: SceneNodeKind::SolidRect {
                    color: backdrop_color,
                },
                local_rect: root_rect,
                world_transform: Mat4::IDENTITY,
                world_bounds: root_rect,
                surface_bounds: root_rect,
                opacity: 1.0,
                desaturation: 0.0,
                clip: None,
                buffer: None,
                src_rect: None,
                input_region: InputRegion::Infinite,
                needs_offscreen_clip: false,
                glass: None,
                fill_key: None,
                only_output: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            });
        } else {
            self.walk_node(self.root, Mat4::IDENTITY, 1.0, 0.0, None, &mut out);
        }

        // Append non-destructive injected override nodes sorted by z_index.
        let mut injected: Vec<&SceneOverride> = self
            .overrides
            .iter()
            .filter(|ov| matches!(ov, SceneOverride::InjectNode { .. }))
            .collect();
        injected.sort_by_key(|ov| match ov {
            SceneOverride::InjectNode { z_index, .. } => *z_index,
            SceneOverride::HideBaseLayer { .. } => i32::MIN,
        });

        for ov in injected {
            if let SceneOverride::InjectNode {
                id,
                kind,
                local_rect,
                transform,
                opacity,
                clip,
                ..
            } = ov
            {
                let resolved = self.resolve_kind_media(kind, *clip, *local_rect, 1.0, *opacity);
                let world_bounds = transform_rect_aabb(*transform, *local_rect);
                let surface_bounds = transform_rect_aabb(*transform, resolved.draw_rect);
                out.push(ResolvedNode {
                    id: *id,
                    kind: kind.clone(),
                    local_rect: *local_rect,
                    world_transform: *transform,
                    world_bounds,
                    surface_bounds,
                    opacity: (*opacity * resolved.surf_alpha).clamp(0.0, 1.0),
                    desaturation: 0.0,
                    clip: *clip,
                    buffer: resolved.buffer,
                    src_rect: resolved.src_rect,
                    input_region: resolved.input_region,
                    needs_offscreen_clip: resolved.needs_offscreen,
                    glass: resolved.glass,
                    fill_key: self.fill_key_for(kind),
                    only_output: None,
                    color_description: resolved.color_description,
                    rendering_intent: resolved.rendering_intent,
                });
            }
        }

        out
    }

    fn walk_node(
        &self,
        id: SceneNodeId,
        parent_transform: Mat4,
        parent_opacity: f32,
        parent_desat: f32,
        parent_only_output: Option<Rect>,
        out: &mut Vec<ResolvedNode>,
    ) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if !node.visible || node.opacity <= 0.001 {
            return;
        }
        if let SceneNodeKind::BackdropBlur { surface, .. } = node.kind
            && !self
                .surfaces
                .get(surface)
                .is_some_and(crate::surface::SurfaceSource::is_translucent)
        {
            return;
        }
        let world_transform = parent_transform * node.transform;
        let opacity = (parent_opacity * node.opacity).clamp(0.0, 1.0);
        let desaturation = (parent_desat + node.desaturation).clamp(0.0, 1.0);
        let only_output = node.only_output.or(parent_only_output);

        if !matches!(node.kind, SceneNodeKind::Root | SceneNodeKind::Group { .. }) {
            let resolved = self.resolve_kind_media(
                &node.kind,
                node.clip,
                node.local_rect,
                node.surface_scale,
                opacity,
            );
            let final_opacity = (opacity * resolved.surf_alpha).clamp(0.0, 1.0);
            if final_opacity > 0.001 {
                let world_bounds = transform_rect_aabb(world_transform, node.local_rect);
                let surface_bounds = transform_rect_aabb(world_transform, resolved.draw_rect);
                out.push(ResolvedNode {
                    id: node.id,
                    kind: node.kind.clone(),
                    local_rect: node.local_rect,
                    world_transform,
                    world_bounds,
                    surface_bounds,
                    opacity: final_opacity,
                    desaturation,
                    clip: node.clip,
                    buffer: resolved.buffer,
                    src_rect: resolved.src_rect,
                    input_region: resolved.input_region,
                    needs_offscreen_clip: resolved.needs_offscreen,
                    glass: resolved.glass,
                    fill_key: self.fill_key_for(&node.kind),
                    only_output,
                    color_description: resolved.color_description,
                    rendering_intent: resolved.rendering_intent,
                });
            }
        }

        let mut children = node.children.clone();
        children.sort_by_key(|cid| self.nodes.get(cid).map_or(0, |c| c.z_index));
        for child_id in children {
            self.walk_node(
                child_id,
                world_transform,
                opacity,
                desaturation,
                only_output,
                out,
            );
        }
    }

    fn resolve_kind_media(
        &self,
        kind: &SceneNodeKind,
        clip: Option<Squircle>,
        local_rect: Rect,
        surface_scale: f32,
        node_opacity: f32,
    ) -> ResolvedMedia {
        let rounded = clip.is_some_and(|c| !c.is_sharp());
        let scale = surface_scale.max(1e-4);
        match kind {
            SceneNodeKind::SurfaceInstance {
                surface,
                use_frozen_snapshot,
                ..
            } => {
                let src = self.surfaces.get(*surface);
                let buffer = src.and_then(|s| s.effective_buffer(*use_frozen_snapshot));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let (src_rect, draw_rect) = match (src, buffer) {
                    (Some(s), Some(b)) => {
                        let (crop, (w, h)) =
                            s.clipped_sample(b, (local_rect.w / scale, local_rect.h / scale));
                        (
                            crop,
                            Rect::new(local_rect.x, local_rect.y, w * scale, h * scale),
                        )
                    }
                    _ => (None, local_rect),
                };
                let input_region = src.map_or(InputRegion::Infinite, |s| s.input_region.clone());
                let glass = src.and_then(|s| {
                    self.resolve_surface_glass(s, None, local_rect, node_opacity * surf_alpha)
                });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect,
                    input_region,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::CrossfadeSurface {
                surface, params, ..
            } => {
                let src = self.surfaces.get(*surface);
                let buffer = src
                    .and_then(|s| s.effective_buffer(false))
                    .or(Some(params.old_buffer));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let (src_rect, draw_rect) = match (src, buffer) {
                    (Some(s), Some(b)) => {
                        let content = s.content_bounds(b);
                        (
                            s.sample_rect(b),
                            Rect::new(
                                local_rect.x,
                                local_rect.y,
                                content.w.max(1.0) * scale,
                                content.h.max(1.0) * scale,
                            ),
                        )
                    }
                    _ => (None, local_rect),
                };
                let input_region = src.map_or(InputRegion::Infinite, |s| s.input_region.clone());
                let glass = src.and_then(|s| {
                    self.resolve_surface_glass(s, None, local_rect, node_opacity * surf_alpha)
                });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect,
                    input_region,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::LayerSurface { surface, namespace } => {
                let src = self.surfaces.get(*surface);
                let buffer = src.and_then(|s| s.effective_buffer(false));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let (src_rect, draw_rect) = match (src, buffer) {
                    (Some(s), Some(b)) => {
                        let (crop, (w, h)) =
                            s.clipped_sample(b, (local_rect.w / scale, local_rect.h / scale));
                        (
                            crop,
                            Rect::new(local_rect.x, local_rect.y, w * scale, h * scale),
                        )
                    }
                    _ => (None, local_rect),
                };
                let input_region = src.map_or(InputRegion::Infinite, |s| s.input_region.clone());
                let glass = src.and_then(|s| {
                    self.resolve_surface_glass(
                        s,
                        Some(namespace.as_str()),
                        local_rect,
                        node_opacity * surf_alpha,
                    )
                });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect,
                    input_region,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::CloneNode { source, .. } => {
                let src = self.surfaces.get(*source);
                let buffer = src.and_then(|s| s.effective_buffer(false));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let src_rect = src.and_then(|s| s.sample_rect(buffer?));
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect: local_rect,
                    input_region: InputRegion::Infinite,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass: None,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::Group { offscreen_required } => ResolvedMedia {
                buffer: None,
                src_rect: None,
                draw_rect: local_rect,
                input_region: InputRegion::Infinite,
                needs_offscreen: *offscreen_required || rounded,
                surf_alpha: 1.0,
                glass: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            },
            SceneNodeKind::LiquidGlassRect {
                material,
                radii,
                feather,
            } => {
                let glass = if node_opacity > 0.001
                    && !local_rect.is_empty()
                    && material.has_backdrop_effect()
                {
                    Some(ResolvedGlass {
                        shapes: vec![EffectShape {
                            rect: Rect::new(0.0, 0.0, local_rect.w, local_rect.h),
                            radii: *radii,
                            feather: *feather,
                        }],
                        material: (**material).clone(),
                        effective_alpha: node_opacity,
                    })
                } else {
                    None
                };
                ResolvedMedia {
                    buffer: None,
                    src_rect: None,
                    draw_rect: local_rect,
                    input_region: InputRegion::Infinite,
                    needs_offscreen: false,
                    surf_alpha: 1.0,
                    glass,
                    color_description: ColorDescription::srgb(),
                    rendering_intent: RenderingIntent::Perceptual,
                }
            }
            _ => ResolvedMedia {
                buffer: None,
                src_rect: None,
                draw_rect: local_rect,
                input_region: InputRegion::Infinite,
                needs_offscreen: false,
                surf_alpha: 1.0,
                glass: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            },
        }
    }

    fn fill_key_for(&self, kind: &SceneNodeKind) -> Option<FillKey> {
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

    fn resolve_surface_glass(
        &self,
        src: &crate::surface::SurfaceSource,
        explicit_ns: Option<&str>,
        local_rect: Rect,
        effective_alpha: f32,
    ) -> Option<ResolvedGlass> {
        if effective_alpha <= 0.001 {
            return None;
        }
        let ns = explicit_ns.or(src.layer_namespace.as_deref())?;
        let material = self.layer_effects.get(ns)?;
        if !material.has_backdrop_effect() {
            return None;
        }
        let shapes = match &src.effect_shape {
            SurfaceEffectShapeState::Explicit(list) => {
                if list.is_empty() {
                    // Explicit empty shape list means zero background effect this commit.
                    return None;
                }
                list.clone()
            }
            SurfaceEffectShapeState::Unset => {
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
        Some(ResolvedGlass {
            shapes,
            material: material.clone(),
            effective_alpha,
        })
    }
}

#[derive(Debug, Clone)]
struct ResolvedMedia {
    buffer: Option<BufferHandle>,
    src_rect: Option<Rect>,
    draw_rect: Rect,
    input_region: InputRegion,
    needs_offscreen: bool,
    surf_alpha: f32,
    glass: Option<ResolvedGlass>,
    color_description: ColorDescription,
    rendering_intent: RenderingIntent,
}

#[must_use]
pub fn transform_rect_aabb(m: Mat4, r: Rect) -> Rect {
    let corners = [
        m.transform_point_2d(Point::new(r.x, r.y)),
        m.transform_point_2d(Point::new(r.right(), r.y)),
        m.transform_point_2d(Point::new(r.right(), r.bottom())),
        m.transform_point_2d(Point::new(r.x, r.bottom())),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for c in corners {
        min_x = min_x.min(c.x);
        min_y = min_y.min(c.y);
        max_x = max_x.max(c.x);
        max_y = max_y.max(c.y);
    }
    if min_x.is_finite() && min_y.is_finite() {
        Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        )
    } else {
        Rect::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_node_shares_surface_source_without_duplicating_buffers() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let buf = BufferHandle {
            id: 42,
            width: 640,
            height: 480,
            opaque: true,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surf, Some(buf), vec![]);

        let primary = graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 640.0, 480.0),
        );
        let clone = graph.add_clone(
            graph.root,
            surf,
            Some(WindowId(1)),
            Rect::new(700.0, 50.0, 320.0, 240.0),
            true,
        );
        assert_ne!(primary, clone);

        let list = graph.collect_paint_order();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].buffer, Some(buf));
        assert_eq!(list[1].buffer, Some(buf));
        assert!(!list[0].is_clone());
        assert!(list[1].is_clone());
    }

    #[test]
    fn rounded_multi_subsurface_flags_offscreen_group_clip() {
        let mut graph = SceneGraph::new();
        let parent_surf = graph.surfaces.create_surface();
        let child_surf = graph.surfaces.create_surface();
        graph.surfaces.attach_subsurface(parent_surf, child_surf);

        let node_id = graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: parent_surf,
                window: Some(WindowId(7)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 400.0, 300.0),
        );
        graph.get_mut(node_id).unwrap().clip = Some(Squircle::smooth(12.0));

        let list = graph.collect_paint_order();
        assert!(list[0].needs_offscreen_clip);
    }

    #[test]
    fn surface_instance_clips_one_to_one_while_clone_scales_full_surface() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let buf = BufferHandle {
            id: 7,
            width: 800,
            height: 600,
            opaque: true,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surf, Some(buf), vec![]);

        graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(10.0, 20.0, 640.0, 720.0),
        );
        graph.add_clone(
            graph.root,
            surf,
            Some(WindowId(1)),
            Rect::new(700.0, 50.0, 320.0, 240.0),
            true,
        );

        let list = graph.collect_paint_order();
        assert_eq!(list.len(), 2);
        // Live SurfaceInstance: cropped to 640 wide, natural 600 tall (not squashed or stretched).
        assert_eq!(list[0].world_bounds, Rect::new(10.0, 20.0, 640.0, 720.0));
        assert_eq!(list[0].surface_bounds, Rect::new(10.0, 20.0, 640.0, 600.0));
        assert_eq!(list[0].src_rect, Some(Rect::new(0.0, 0.0, 640.0, 600.0)));
        // CloneNode thumbnail: scales the entire buffer into its 320x240 card.
        assert_eq!(list[1].surface_bounds, Rect::new(700.0, 50.0, 320.0, 240.0));
        assert_eq!(list[1].src_rect, None);

        // Workspace transform at 0.5x scales the clipped surface instead of double-cropping it.
        let scaled = graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(2)),
                use_frozen_snapshot: false,
            },
            Rect::new(100.0, 100.0, 320.0, 360.0),
        );
        graph.get_mut(scaled).unwrap().surface_scale = 0.5;
        let list = graph.collect_paint_order();
        assert_eq!(
            list[2].surface_bounds,
            Rect::new(100.0, 100.0, 320.0, 300.0)
        );
        assert_eq!(list[2].src_rect, Some(Rect::new(0.0, 0.0, 640.0, 600.0)));
    }
}
