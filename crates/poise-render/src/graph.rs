use std::collections::BTreeMap;

use poise_math::{
    ColorDescription, LinearRgba, Mat4, Point, Rect, RenderingIntent, Squircle, Srgba,
};
use poise_scene::{
    BufferHandle, EffectShape, ResolvedNode, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId,
};
use poise_wm::{FillKey, LayerEffects, WindowBlur};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PassId(pub usize);

/// Hardware & policy capabilities for a KMS output, supplied by `poise-backend` without
/// leaking any DRM/Smithay types into `poise-render`.
#[derive(Debug, Clone, PartialEq)]
pub struct KmsCapabilities {
    /// Whether the underlying DRM device supports atomic modesetting.
    pub atomic: bool,
    /// Policy toggle allowing zero-copy primary-plane direct scanout.
    pub direct_scanout_enabled: bool,
    /// Policy toggle allowing dedicated KMS hardware cursor planes.
    pub hardware_cursor_enabled: bool,
    /// Maximum hardware cursor dimensions supported by the KMS driver (typically 64x64 or 256x256).
    pub cursor_max_size: (u32, u32),
    /// Output scale factor (integer or fractional, e.g. `1.0`, `1.25`, `1.5`, `2.0`).
    pub scale: f32,
    /// Whether `ext-session-lock-v1` is active (must prevent regular client scanout).
    pub session_locked: bool,
    /// Output target color space / HDR10 description.
    pub output_color: ColorDescription,
}

impl Default for KmsCapabilities {
    fn default() -> Self {
        Self {
            atomic: true,
            direct_scanout_enabled: true,
            hardware_cursor_enabled: true,
            cursor_max_size: (64, 64),
            scale: 1.0,
            session_locked: false,
            output_color: ColorDescription::srgb(),
        }
    }
}

/// Cursor presentation state passed into the Render Graph fast-path analyzer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorDescriptor {
    /// Pointer location in global logical compositor space.
    pub position: Point,
    /// Hotspot offset inside the cursor buffer in logical pixels.
    pub hotspot: Point,
    /// Client cursor `SurfaceId`, or `None` for the compositor's built-in default cursor.
    pub surface: Option<SurfaceId>,
    /// Client cursor `BufferHandle`, or `None` for the built-in default cursor.
    pub buffer: Option<BufferHandle>,
    /// Cursor image size in physical pixels.
    pub size: (u32, u32),
    /// Whether the cursor is currently visible (`false` when hidden by client).
    pub visible: bool,
}

/// Diagnostic reason why primary-plane Direct Scanout fell back to GPU composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanoutDemotionReason {
    DisabledByConfig,
    NonAtomicDevice,
    SessionLocked,
    SoftwareCursorRequired,
    NoFullscreenCandidate,
    MultipleVisibleSurfaces,
    GlassEffectActive,
    FractionalOpacity,
    RoundedClip,
    NonAxisAlignedTransform,
    BoundsMismatch,
    NonOpaqueBuffer,
    NoBufferAttached,
    ColorSpaceMismatch,
    AtomicTestRejected,
}

/// Planned assignment for an output's KMS primary plane.
#[derive(Debug, Clone, PartialEq)]
pub enum PrimaryPlanePlan {
    /// Zero-copy direct scanout of a fullscreen client buffer onto the KMS primary plane.
    DirectScanout {
        surface: SurfaceId,
        buffer: BufferHandle,
        /// Source crop in buffer pixels.
        src_rect: Rect,
        /// Destination rectangle on CRTC in physical pixels.
        dst_rect: Rect,
    },
    /// GPU composition into the primary plane swapchain.
    GpuComposite { reason: ScanoutDemotionReason },
}

/// Planned assignment for an output's cursor presentation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CursorPlanePlan {
    /// Cursor is hidden or does not intersect this output.
    Hidden,
    /// Offload cursor to the dedicated KMS hardware cursor plane (compatible with Direct Scanout).
    HardwarePlane {
        surface: Option<SurfaceId>,
        buffer: Option<BufferHandle>,
        /// Top-left position on the CRTC in physical pixels.
        dst_x: i32,
        dst_y: i32,
        width: u32,
        height: u32,
    },
    /// Fall back to compositing the cursor in the GPU pass.
    SoftwareComposite {
        surface: Option<SurfaceId>,
        buffer: Option<BufferHandle>,
        logical_x: f32,
        logical_y: f32,
        width: u32,
        height: u32,
    },
}

/// Complete atomic KMS plane plan produced by `poise-render`'s fast-path analyzer.
#[derive(Debug, Clone, PartialEq)]
pub struct KmsScanoutPlan {
    pub primary: PrimaryPlanePlan,
    pub cursor: CursorPlanePlan,
    pub scale: f32,
}

impl KmsScanoutPlan {
    #[must_use]
    pub fn is_direct_scanout(&self) -> bool {
        matches!(self.primary, PrimaryPlanePlan::DirectScanout { .. })
    }

    #[must_use]
    pub fn uses_hardware_cursor(&self) -> bool {
        matches!(self.cursor, CursorPlanePlan::HardwarePlane { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DrawOp {
    SolidRect {
        rect: Rect,
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
    },
    HaloOutline {
        rect: Rect,
        color: LinearRgba,
        thickness: f32,
        opacity: f32,
        clip: Option<Squircle>,
        rim_highlight: f32,
    },
    Text {
        rect: Rect,
        text: String,
        color: LinearRgba,
        font_size: f32,
        opacity: f32,
    },
    Surface {
        node_id: SceneNodeId,
        surface: SurfaceId,
        buffer: BufferHandle,
        /// Optional `wp_viewporter` source crop rectangle in buffer pixels.
        src_rect: Option<Rect>,
        local_rect: Rect,
        world_transform: Mat4,
        world_bounds: Rect,
        opacity: f32,
        clip: Option<Squircle>,
        fill_key: Option<FillKey>,
        /// Blend a translucent window as clients expect, in sRGB. Layer surfaces keep the linear
        /// blend their glass is tuned for.
        srgb_blend: bool,
        is_clone: bool,
        mipmapped: bool,
        /// Per-surface colorimetry from `wp-color-management-v1` (default sRGB).
        color_description: ColorDescription,
        /// Per-surface rendering intent from `wp-color-management-v1`.
        rendering_intent: RenderingIntent,
    },
    /// Single-pass overlap-only resize crossfade (SwayFX PR #48 + PR #54) blending `old_buffer`
    /// and `new_buffer` at native 1:1 pixels (or scaled for mixed-sign resizes), with optional
    /// dominant edge-color fill covering the newly exposed unpainted grow strip.
    CrossfadeSurface {
        node_id: SceneNodeId,
        surface: SurfaceId,
        old_buffer: BufferHandle,
        old_src_rect: Option<Rect>,
        old_logical_size: (f32, f32),
        new_buffer: BufferHandle,
        new_src_rect: Option<Rect>,
        new_logical_size: (f32, f32),
        world_bounds: Rect,
        blend: f32,
        scale_both: bool,
        edge_fill_color: Option<LinearRgba>,
        edge_fill_alpha: f32,
        opacity: f32,
        clip: Option<Squircle>,
        srgb_blend: bool,
        /// Per-surface colorimetry from `wp-color-management-v1` (default sRGB).
        color_description: ColorDescription,
        /// Per-surface rendering intent from `wp-color-management-v1`.
        rendering_intent: RenderingIntent,
    },
    LiquidGlassOverlay {
        node_id: SceneNodeId,
        origin: Rect,
        shapes: Vec<EffectShape>,
        material: LayerEffects,
        effective_alpha: f32,
        /// Optional backing surface buffer for fill-key detection / alpha fallback.
        surface_buffer: Option<BufferHandle>,
        /// The part of it on screen (`wp_viewporter`), in buffer pixels.
        surface_src_rect: Option<Rect>,
    },
    /// Blur the output as it is below every window, for the overlays with `xray`.
    XrayBlur { blur: WindowBlur },
    BackdropBlurOverlay {
        node_id: SceneNodeId,
        rect: Rect,
        blur: WindowBlur,
        /// Take the result of `XrayBlur`, not what is under `rect` now.
        xray: bool,
        opacity: f32,
        clip: Option<Squircle>,
    },
    WindowShadow {
        /// The window, which the shadow leaves out.
        window: Rect,
        clip: Option<Squircle>,
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
        opacity: f32,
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
    /// Dual-Kawase blur of `region`: the output once for all `xray` nodes, or behind one window.
    BackdropBlur {
        region: Rect,
        blur: WindowBlur,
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
    pub kms_plan: KmsScanoutPlan,
    /// Active target color space / HDR10 description for this output frame.
    pub output_color: ColorDescription,
}

impl RenderGraph {
    /// Compile `scene` for `output_rect` into an explicit pass DAG using default KMS capabilities.
    #[must_use]
    pub fn compile(scene: &SceneGraph, output_rect: Rect, initial_damage: Vec<Rect>) -> Self {
        Self::compile_for_output(
            scene,
            output_rect,
            initial_damage,
            KmsCapabilities::default(),
            None,
        )
    }

    /// Compile `scene` for one physical output with explicit KMS capabilities, fractional scale,
    /// and cursor state so `poise-backend` can directly execute atomic KMS direct scanout and
    /// hardware cursor planes.
    #[must_use]
    pub fn compile_for_output(
        scene: &SceneGraph,
        output_rect: Rect,
        initial_damage: Vec<Rect>,
        caps: KmsCapabilities,
        cursor: Option<CursorDescriptor>,
    ) -> Self {
        let paint_list = scene.collect_paint_order();
        let scale = caps.scale.clamp(0.25, 8.0);
        let cursor_plan = plan_cursor_plane(cursor, output_rect, &caps);
        let output_color = caps.output_color.clone();

        // Step 1: Fast-path Direct Scanout Analyzer.
        match analyze_direct_scanout(&paint_list, output_rect, &caps, cursor_plan) {
            Ok((surface, buffer, src_rect, dst_rect)) => {
                let kms_plan = KmsScanoutPlan {
                    primary: PrimaryPlanePlan::DirectScanout {
                        surface,
                        buffer,
                        src_rect,
                        dst_rect,
                    },
                    cursor: cursor_plan,
                    scale,
                };
                Self {
                    output_rect,
                    passes: vec![RenderPass {
                        id: PassId(0),
                        depends_on: Vec::new(),
                        kind: PassKind::DirectScanout { surface, buffer },
                    }],
                    expanded_damage: initial_damage,
                    direct_scanout: true,
                    unique_surface_sources: 1,
                    kms_plan,
                    output_color,
                }
            }
            Err(demotion_reason) => Self::compile_composited_internal(
                &paint_list,
                output_rect,
                initial_damage,
                KmsScanoutPlan {
                    primary: PrimaryPlanePlan::GpuComposite {
                        reason: demotion_reason,
                    },
                    cursor: cursor_plan,
                    scale,
                },
                output_color,
            ),
        }
    }

    /// Force GPU composition (used when KMS atomic `test_state` rejects a direct-scanout candidate
    /// due to unsupported format/modifier/bandwidth constraints).
    #[must_use]
    pub fn compile_composited_fallback(
        scene: &SceneGraph,
        output_rect: Rect,
        initial_damage: Vec<Rect>,
        caps: KmsCapabilities,
        cursor: Option<CursorDescriptor>,
        reason: ScanoutDemotionReason,
    ) -> Self {
        let paint_list = scene.collect_paint_order();
        let scale = caps.scale.clamp(0.25, 8.0);
        let cursor_plan = plan_cursor_plane(cursor, output_rect, &caps);
        let output_color = caps.output_color;
        Self::compile_composited_internal(
            &paint_list,
            output_rect,
            initial_damage,
            KmsScanoutPlan {
                primary: PrimaryPlanePlan::GpuComposite { reason },
                cursor: cursor_plan,
                scale,
            },
            output_color,
        )
    }

    fn compile_composited_internal(
        paint_list: &[ResolvedNode],
        output_rect: Rect,
        initial_damage: Vec<Rect>,
        kms_plan: KmsScanoutPlan,
        output_color: ColorDescription,
    ) -> Self {
        let mut passes = Vec::new();
        let mut main_deps = Vec::new();
        let mut mipmap_passes: BTreeMap<SurfaceId, PassId> = BTreeMap::new();
        let mut unique_sources = BTreeMap::<SurfaceId, ()>::new();
        let mut expanded_damage = initial_damage;
        let mut ops = Vec::new();
        let mut xray_blur = paint_list.iter().find_map(|n| match n.kind {
            SceneNodeKind::BackdropBlur {
                blur, xray: true, ..
            } if node_visible_on_output(n, output_rect) => Some(blur),
            _ => None,
        });

        for node in paint_list {
            if !node_visible_on_output(node, output_rect) {
                continue;
            }
            let of_window = matches!(
                node.kind,
                SceneNodeKind::BackdropBlur { .. }
                    | SceneNodeKind::WindowShadow { .. }
                    | SceneNodeKind::HaloOutline { .. }
                    | SceneNodeKind::SurfaceInstance { .. }
                    | SceneNodeKind::CrossfadeSurface { .. }
            );
            if of_window && let Some(blur) = xray_blur.take() {
                let pass_id = PassId(passes.len());
                passes.push(RenderPass {
                    id: pass_id,
                    depends_on: Vec::new(),
                    kind: PassKind::BackdropBlur {
                        region: output_rect,
                        blur,
                        xray: true,
                    },
                });
                main_deps.push(pass_id);
                ops.push(DrawOp::XrayBlur { blur });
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
                        expand_damage_for_region(
                            &mut expanded_damage,
                            world_shape,
                            reach,
                            output_rect,
                        );
                    }
                }

                ops.push(DrawOp::LiquidGlassOverlay {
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
                    ops.push(DrawOp::SolidRect {
                        rect: node.world_bounds,
                        color: *color,
                        opacity: node.opacity,
                        clip: node.clip,
                    });
                }
                SceneNodeKind::TabSlot { color, .. } => {
                    if color.a > 0.001 {
                        ops.push(DrawOp::SolidRect {
                            rect: node.world_bounds,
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
                } => {
                    if !text.is_empty() {
                        ops.push(DrawOp::Text {
                            rect: node.world_bounds,
                            text: text.clone(),
                            color: *color,
                            font_size: *font_size,
                            opacity: node.opacity,
                        });
                    }
                }
                SceneNodeKind::HaloOutline {
                    color,
                    thickness,
                    rim_highlight,
                } => {
                    ops.push(DrawOp::HaloOutline {
                        rect: node.world_bounds,
                        color: *color,
                        thickness: *thickness,
                        opacity: node.opacity,
                        clip: node.clip,
                        rim_highlight: *rim_highlight,
                    });
                }
                SceneNodeKind::LiquidGlassRect { .. } => {
                    // Backdrop Liquid Glass pass already emitted via `node.glass`.
                }
                SceneNodeKind::BackdropBlur { blur, xray, .. } => {
                    if !xray {
                        let pass_id = PassId(passes.len());
                        passes.push(RenderPass {
                            id: pass_id,
                            depends_on: Vec::new(),
                            kind: PassKind::BackdropBlur {
                                region: node.world_bounds,
                                blur: *blur,
                                xray: false,
                            },
                        });
                        main_deps.push(pass_id);
                    }
                    let reach = blur.reach() / kms_plan.scale;
                    expand_damage_for_region(
                        &mut expanded_damage,
                        node.world_bounds.expand(reach),
                        reach,
                        output_rect,
                    );
                    ops.push(DrawOp::BackdropBlurOverlay {
                        node_id: node.id,
                        rect: node.world_bounds,
                        blur: *blur,
                        xray: *xray,
                        opacity: node.opacity,
                        clip: node.clip,
                    });
                }
                SceneNodeKind::WindowShadow {
                    color,
                    blur_radius,
                    offset,
                } => {
                    let grown = node.world_bounds.inset(*blur_radius);
                    ops.push(DrawOp::WindowShadow {
                        window: Rect::new(
                            grown.x - offset[0],
                            grown.y - offset[1],
                            grown.w,
                            grown.h,
                        ),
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
                    ops.push(DrawOp::CrossfadeSurface {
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
                        world_bounds: node.world_bounds,
                        blend: params.blend,
                        scale_both: params.scale_both,
                        edge_fill_color: params.edge_fill_color,
                        edge_fill_alpha: params.edge_fill_alpha,
                        opacity: node.opacity,
                        clip: node.clip,
                        srgb_blend: true,
                        color_description: node.color_description.clone(),
                        rendering_intent: node.rendering_intent,
                    });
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
                            src_rect: node.src_rect,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            world_bounds: node.surface_bounds,
                            opacity: node.opacity,
                            clip: node.clip,
                            fill_key: node.fill_key,
                            srgb_blend: matches!(node.kind, SceneNodeKind::SurfaceInstance { .. }),
                            is_clone: false,
                            mipmapped: false,
                            color_description: node.color_description.clone(),
                            rendering_intent: node.rendering_intent,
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
                            src_rect: node.src_rect,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            world_bounds: node.world_bounds,
                            opacity: node.opacity,
                            clip: node.clip,
                            fill_key: node.fill_key,
                            srgb_blend: true,
                            is_clone: true,
                            mipmapped: *prefer_mipmapped,
                            color_description: node.color_description.clone(),
                            rendering_intent: node.rendering_intent,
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
            kms_plan,
            output_color,
        }
    }
}

fn node_visible_on_output(node: &ResolvedNode, output_rect: Rect) -> bool {
    if !node.world_bounds.intersects(output_rect) {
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

fn plan_cursor_plane(
    cursor: Option<CursorDescriptor>,
    output_rect: Rect,
    caps: &KmsCapabilities,
) -> CursorPlanePlan {
    let Some(cur) = cursor else {
        return CursorPlanePlan::Hidden;
    };
    if !cur.visible || cur.size.0 == 0 || cur.size.1 == 0 {
        return CursorPlanePlan::Hidden;
    }

    let scale = caps.scale.clamp(0.25, 8.0);
    let logical_x = cur.position.x - cur.hotspot.x;
    let logical_y = cur.position.y - cur.hotspot.y;
    let logical_w = (cur.size.0 as f32) / scale;
    let logical_h = (cur.size.1 as f32) / scale;
    let cursor_rect = Rect::new(logical_x, logical_y, logical_w, logical_h);
    if !cursor_rect.intersects(output_rect) {
        return CursorPlanePlan::Hidden;
    }

    let fits_hw_plane = caps.atomic
        && caps.hardware_cursor_enabled
        && cur.size.0 <= caps.cursor_max_size.0
        && cur.size.1 <= caps.cursor_max_size.1;

    if fits_hw_plane {
        let dst_x = ((logical_x - output_rect.x) * scale).round() as i32;
        let dst_y = ((logical_y - output_rect.y) * scale).round() as i32;
        CursorPlanePlan::HardwarePlane {
            surface: cur.surface,
            buffer: cur.buffer,
            dst_x,
            dst_y,
            width: cur.size.0,
            height: cur.size.1,
        }
    } else {
        CursorPlanePlan::SoftwareComposite {
            surface: cur.surface,
            buffer: cur.buffer,
            logical_x,
            logical_y,
            width: cur.size.0,
            height: cur.size.1,
        }
    }
}

fn analyze_direct_scanout(
    paint_list: &[ResolvedNode],
    output_rect: Rect,
    caps: &KmsCapabilities,
    cursor_plan: CursorPlanePlan,
) -> Result<(SurfaceId, BufferHandle, Rect, Rect), ScanoutDemotionReason> {
    if !caps.direct_scanout_enabled {
        return Err(ScanoutDemotionReason::DisabledByConfig);
    }
    if !caps.atomic {
        return Err(ScanoutDemotionReason::NonAtomicDevice);
    }
    if caps.session_locked {
        return Err(ScanoutDemotionReason::SessionLocked);
    }
    if matches!(cursor_plan, CursorPlanePlan::SoftwareComposite { .. }) {
        return Err(ScanoutDemotionReason::SoftwareCursorRequired);
    }

    // Ignore pure background solid rects that sit strictly underneath everything, and what the
    // shadow or blur of a window on the next output puts under a fullscreen surface here.
    let last_surface = paint_list
        .iter()
        .rposition(|n| n.surface_id().is_some() && node_visible_on_output(n, output_rect));
    let foreground: Vec<&ResolvedNode> = paint_list
        .iter()
        .enumerate()
        .filter(|(_, n)| node_visible_on_output(n, output_rect))
        .filter(|(i, n)| match n.kind {
            SceneNodeKind::SolidRect { .. } => false,
            SceneNodeKind::WindowShadow { .. } | SceneNodeKind::BackdropBlur { .. } => {
                last_surface.is_none_or(|last| *i > last)
            }
            _ => true,
        })
        .map(|(_, n)| n)
        .collect();

    if foreground.is_empty() {
        return Err(ScanoutDemotionReason::NoFullscreenCandidate);
    }
    if foreground.len() != 1 {
        return Err(ScanoutDemotionReason::MultipleVisibleSurfaces);
    }
    let candidate = foreground[0];
    if candidate.glass.is_some() {
        return Err(ScanoutDemotionReason::GlassEffectActive);
    }
    if candidate.opacity < 0.999 {
        return Err(ScanoutDemotionReason::FractionalOpacity);
    }
    if candidate.clip.is_some_and(|c| !c.is_sharp()) {
        return Err(ScanoutDemotionReason::RoundedClip);
    }
    if !candidate.world_transform.is_pure_2d_translation() {
        return Err(ScanoutDemotionReason::NonAxisAlignedTransform);
    }
    if !candidate.surface_bounds.approx_eq(output_rect, 0.5) {
        return Err(ScanoutDemotionReason::BoundsMismatch);
    }
    let SceneNodeKind::SurfaceInstance { surface, .. } = candidate.kind else {
        return Err(ScanoutDemotionReason::NoFullscreenCandidate);
    };
    let buffer = candidate
        .buffer
        .ok_or(ScanoutDemotionReason::NoBufferAttached)?;
    if !buffer.opaque {
        return Err(ScanoutDemotionReason::NonOpaqueBuffer);
    }
    if !candidate
        .color_description
        .scanout_compatible_with(&caps.output_color)
    {
        return Err(ScanoutDemotionReason::ColorSpaceMismatch);
    }

    let scale = caps.scale.clamp(0.25, 8.0);
    let src_rect = candidate
        .src_rect
        .unwrap_or_else(|| Rect::new(0.0, 0.0, buffer.width as f32, buffer.height as f32));
    let dst_rect = Rect::new(
        0.0,
        0.0,
        (output_rect.w * scale).round().max(1.0),
        (output_rect.h * scale).round().max(1.0),
    );
    Ok((surface, buffer, src_rect, dst_rect))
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

#[cfg(test)]
mod tests {
    use super::*;
    use poise_scene::{ReconcilerConfig, SceneReconciler};
    use poise_wm::WmState;

    #[test]
    fn workspace_transform_clips_to_own_output_on_multi_output() {
        let mut wm = WmState::new();
        let out1 = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let out2 = Rect::new(1280.0, 0.0, 1280.0, 720.0);
        wm.add_output("eDP-1", out1, 1.0);
        let (w1, _) = wm.open_window("left", "Alacritty");
        wm.add_output("DP-1", out2, 1.0);
        let (_, res) = wm.run_commands("focus output DP-1");
        assert!(res.iter().all(Result::is_ok), "focus DP-1");
        let (w2, _) = wm.open_window("right", "Alacritty");
        let (_, res) = wm.run_commands("fullscreen enable");
        assert!(res.iter().all(Result::is_ok), "fullscreen on out2");

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let s1 = reconciler.surface_for_window(w1).unwrap();
        let s2 = reconciler.surface_for_window(w2).unwrap();
        scene.surfaces.commit_buffer(
            s1,
            Some(BufferHandle {
                id: 1,
                generation: 1,
                width: 1280,
                height: 720,
                opaque: true,
            }),
            Vec::new(),
        );
        scene.surfaces.commit_buffer(
            s2,
            Some(BufferHandle {
                id: 2,
                generation: 1,
                width: 1280,
                height: 720,
                opaque: true,
            }),
            Vec::new(),
        );

        // Push workspace 1 right by +1061px so its world_bounds overlap out2 (1280..2560).
        let (_, res) = wm.run_commands(r#"workspace_transform "1" 0.8 0.85 1061 0"#);
        assert!(res.iter().all(Result::is_ok), "transform ws 1");
        reconciler.reconcile(&wm, &mut scene, 16);

        let g1 = RenderGraph::compile(&scene, out1, vec![out1]);
        let g2 = RenderGraph::compile(&scene, out2, vec![out2]);

        let out1_has_s1 = g1.passes.iter().any(|p| match &p.kind {
            PassKind::MainComposite { ops } => ops
                .iter()
                .any(|op| matches!(op, DrawOp::Surface { surface, .. } if *surface == s1)),
            _ => false,
        });
        assert!(out1_has_s1, "ws 1 must still render on its own output");
        assert!(
            g2.direct_scanout,
            "ws 1 spilling past out1's right edge must not bleed into out2 or break its direct scanout"
        );
    }
}
