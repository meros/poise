use std::collections::BTreeMap;

use poise_math::{LinearRgba, Mat4, Rect, Squircle};
use poise_scene::{
    BufferHandle, EffectShape, ResolvedNode, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId,
};
use poise_wm::LayerEffects;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PassId(pub usize);

#[derive(Debug, Clone, PartialEq)]
pub enum DrawOp {
    SolidRect {
        rect: Rect,
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
    },
    Surface {
        node_id: SceneNodeId,
        surface: SurfaceId,
        buffer: BufferHandle,
        local_rect: Rect,
        world_transform: Mat4,
        world_bounds: Rect,
        opacity: f32,
        clip: Option<Squircle>,
        is_clone: bool,
        mipmapped: bool,
    },
    LiquidGlassOverlay {
        node_id: SceneNodeId,
        origin: Rect,
        shapes: Vec<EffectShape>,
        material: LayerEffects,
        effective_alpha: f32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PassKind {
    /// Zero-copy DRM/KMS direct scanout: bypasses GPU composition completely.
    DirectScanout {
        surface: SurfaceId,
        buffer: BufferHandle,
    },
    /// Deduplicated mipmap chain pre-pass for downscaled clone thumbnails.
    MipmapDownscale {
        source: SurfaceId,
        buffer: BufferHandle,
    },
    /// Offscreen group render pass preventing rounded-clip subsurface bleed.
    OffscreenGroup {
        node_id: SceneNodeId,
        surface: SurfaceId,
        clip: Squircle,
    },
    /// Dual-Kawase backdrop blur pass.
    BackdropBlur {
        node_id: SceneNodeId,
        region: Rect,
        radius: f32,
        xray: bool,
    },
    /// Swaypplet-compatible Liquid Glass pass driven by `wlrfx-background-effect-shape-v1`
    /// and `wp-alpha-modifier-v1` (frost radius scales down proportionally with `effective_alpha`).
    LiquidGlass {
        node_id: SceneNodeId,
        shapes: Vec<EffectShape>,
        material: LayerEffects,
        effective_alpha: f32,
        scaled_frost_radius: f32,
    },
    /// Final output composition pass.
    MainComposite { ops: Vec<DrawOp> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderPass {
    pub id: PassId,
    pub depends_on: Vec<PassId>,
    pub kind: PassKind,
}

/// Compiled explicit Render Graph DAG for one output frame.
#[derive(Debug, Clone)]
pub struct RenderGraph {
    pub output_rect: Rect,
    pub passes: Vec<RenderPass>,
    pub expanded_damage: Vec<Rect>,
    pub direct_scanout: bool,
    pub unique_surface_sources: usize,
}

impl RenderGraph {
    /// Compile `scene` for `output_rect` into an explicit pass DAG.
    #[must_use]
    pub fn compile(scene: &SceneGraph, output_rect: Rect, initial_damage: Vec<Rect>) -> Self {
        let paint_list = scene.collect_paint_order();

        // Step 1: Fast-path Direct Scanout Analyzer.
        if let Some((surface, buffer)) = try_direct_scanout(&paint_list, output_rect) {
            return Self {
                output_rect,
                passes: vec![RenderPass {
                    id: PassId(0),
                    depends_on: Vec::new(),
                    kind: PassKind::DirectScanout { surface, buffer },
                }],
                expanded_damage: initial_damage,
                direct_scanout: true,
                unique_surface_sources: 1,
            };
        }

        let mut passes = Vec::new();
        let mut main_deps = Vec::new();
        let mut mipmap_passes: BTreeMap<SurfaceId, PassId> = BTreeMap::new();
        let mut unique_sources = BTreeMap::<SurfaceId, ()>::new();
        let mut expanded_damage = initial_damage;
        let mut ops = Vec::new();

        for node in &paint_list {
            if !node.world_bounds.intersects(output_rect) {
                continue;
            }

            // Emit Liquid Glass pass before the surface if resolved glass is active.
            if let Some(glass) = &node.glass {
                let scaled_frost = glass.material.effective_blur_radius() * glass.effective_alpha;
                let pass_id = PassId(passes.len());
                passes.push(RenderPass {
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
                main_deps.push(pass_id);

                // Expand frame damage around each explicit shape by scaled frost radius.
                if scaled_frost > 0.0 {
                    for s in &glass.shapes {
                        let world_shape = Rect::new(
                            node.world_bounds.x + s.rect.x,
                            node.world_bounds.y + s.rect.y,
                            s.rect.w,
                            s.rect.h,
                        );
                        expand_damage_for_region(
                            &mut expanded_damage,
                            world_shape,
                            scaled_frost,
                            output_rect,
                        );
                    }
                }

                ops.push(DrawOp::LiquidGlassOverlay {
                    node_id: node.id,
                    origin: node.world_bounds,
                    shapes: glass.shapes.clone(),
                    material: glass.material.clone(),
                    effective_alpha: glass.effective_alpha,
                });
            }

            match &node.kind {
                SceneNodeKind::SolidRect { color } => {
                    ops.push(DrawOp::SolidRect {
                        rect: node.world_bounds,
                        color: *color,
                        opacity: node.opacity,
                        clip: node.clip,
                    });
                }
                SceneNodeKind::BackdropBlur { radius, xray } => {
                    let pass_id = PassId(passes.len());
                    passes.push(RenderPass {
                        id: pass_id,
                        depends_on: Vec::new(),
                        kind: PassKind::BackdropBlur {
                            node_id: node.id,
                            region: node.world_bounds,
                            radius: *radius,
                            xray: *xray,
                        },
                    });
                    main_deps.push(pass_id);
                    expand_damage_for_region(
                        &mut expanded_damage,
                        node.world_bounds,
                        *radius,
                        output_rect,
                    );
                }
                SceneNodeKind::SurfaceInstance { surface, .. }
                | SceneNodeKind::LayerSurface { surface, .. } => {
                    if let Some(buffer) = node.buffer {
                        unique_sources.insert(*surface, ());
                        if node.needs_offscreen_clip
                            && let Some(clip) = node.clip
                        {
                            let pass_id = PassId(passes.len());
                            passes.push(RenderPass {
                                id: pass_id,
                                depends_on: Vec::new(),
                                kind: PassKind::OffscreenGroup {
                                    node_id: node.id,
                                    surface: *surface,
                                    clip,
                                },
                            });
                            main_deps.push(pass_id);
                        }
                        ops.push(DrawOp::Surface {
                            node_id: node.id,
                            surface: *surface,
                            buffer,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            world_bounds: node.world_bounds,
                            opacity: node.opacity,
                            clip: node.clip,
                            is_clone: false,
                            mipmapped: false,
                        });
                    }
                }
                SceneNodeKind::CloneNode {
                    source,
                    prefer_mipmapped,
                    ..
                } => {
                    if let Some(buffer) = node.buffer {
                        unique_sources.insert(*source, ());
                        if *prefer_mipmapped && !mipmap_passes.contains_key(source) {
                            let pass_id = PassId(passes.len());
                            passes.push(RenderPass {
                                id: pass_id,
                                depends_on: Vec::new(),
                                kind: PassKind::MipmapDownscale {
                                    source: *source,
                                    buffer,
                                },
                            });
                            mipmap_passes.insert(*source, pass_id);
                            main_deps.push(pass_id);
                        }
                        ops.push(DrawOp::Surface {
                            node_id: node.id,
                            surface: *source,
                            buffer,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            world_bounds: node.world_bounds,
                            opacity: node.opacity,
                            clip: node.clip,
                            is_clone: true,
                            mipmapped: *prefer_mipmapped,
                        });
                    }
                }
                SceneNodeKind::Root | SceneNodeKind::Group { .. } => {}
            }
        }

        let main_id = PassId(passes.len());
        passes.push(RenderPass {
            id: main_id,
            depends_on: main_deps,
            kind: PassKind::MainComposite { ops },
        });

        Self {
            output_rect,
            passes,
            expanded_damage,
            direct_scanout: false,
            unique_surface_sources: unique_sources.len(),
        }
    }
}

fn try_direct_scanout(
    paint_list: &[ResolvedNode],
    output_rect: Rect,
) -> Option<(SurfaceId, BufferHandle)> {
    // Ignore pure background solid rects that sit strictly underneath everything.
    let foreground: Vec<&ResolvedNode> = paint_list
        .iter()
        .filter(|n| n.world_bounds.intersects(output_rect))
        .filter(|n| !matches!(n.kind, SceneNodeKind::SolidRect { .. }))
        .collect();

    if foreground.len() != 1 {
        return None;
    }
    let candidate = foreground[0];
    if candidate.glass.is_some()
        || candidate.opacity < 0.999
        || candidate.clip.is_some_and(|c| !c.is_sharp())
        || !candidate.world_transform.is_pure_2d_translation()
        || !candidate.world_bounds.approx_eq(output_rect, 0.5)
    {
        return None;
    }
    let SceneNodeKind::SurfaceInstance { surface, .. } = candidate.kind else {
        return None;
    };
    let buffer = candidate.buffer?;
    if !buffer.opaque {
        return None;
    }
    Some((surface, buffer))
}

fn expand_damage_for_region(damage: &mut Vec<Rect>, region: Rect, radius: f32, output_rect: Rect) {
    if radius <= 0.0 || region.is_empty() {
        return;
    }
    let mut additions = Vec::new();
    for d in damage.iter() {
        if let Some(hit) = d.intersection(region)
            && let Some(clipped) = hit.expand(radius).intersection(output_rect)
        {
            additions.push(clipped);
        }
    }
    damage.extend(additions);
}
