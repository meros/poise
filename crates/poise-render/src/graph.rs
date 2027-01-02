//! The render graph: turns a scene into the list of passes and draws that either renderer runs.

mod culling;
mod emit;
mod planes;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat4, OutputColorTransform, Rect,
    RenderingIntent, Squircle, Srgba, SurfaceColorTransform, TransferFunction,
};
use poise_scene::{
    BufferHandle, Covers, EffectShape, HeavySides, ResolvedNode, RoundedRect, SceneGraph,
    SceneNodeId,
};
use poise_types::{FillKey, LayerEffects, SurfaceId, TextFont, WindowBlur};

use culling::compute_occlusion_culling;
pub use culling::shown_below;

pub(crate) use culling::{
    CullNode, cull_node, expand_damage_for_region, node_visible_on_output, subtract_rect,
};
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub(crate) use emit::snap_span;
pub use emit::snapped_src;
pub(crate) use emit::{
    Emitter, NodeRecord, Recorded, clone_from_copy, drawn_source, part_of_window, shared_xray_blur,
};
pub use planes::{
    CursorDescriptor, CursorPlanePlan, KmsCapabilities, KmsScanoutPlan, OverlayPlanePlan,
    PrimaryPlanePlan, ScanoutDemotionReason,
};
pub(crate) use planes::{analyze_direct_scanout, plan_cursor_plane, plan_overlay_planes};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PassId(pub usize);

#[derive(Debug, Clone, PartialEq)]
pub enum DrawOp {
    /// Draw the ops that follow only inside `rect` (global logical coordinates, snapped to whole
    /// physical pixels by the backend), until the next `Clip`. `None` lifts the clip. Backdrop
    /// materials under a clip also sample only inside it. Emitted from scene `clip_rect`s.
    Clip { rect: Option<Rect> },
    /// The output's wallpaper once more, over what is drawn so far; black without a wallpaper.
    /// `rect` is the whole output.
    Wallpaper { rect: Rect, opacity: f32 },
    SolidRect {
        rect: Rect,
        local_rect: Rect,
        world_transform: Mat4,
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
    },
    HaloOutline {
        rect: Rect,
        local_rect: Rect,
        world_transform: Mat4,
        color: LinearRgba,
        thickness: f32,
        /// As in the scene: sides on which it is wider.
        heavy: Option<HeavySides>,
        /// What it inherits from its window or space, which fades in sRGB as their content does.
        /// The outline's own opacity is in the alpha of `color`, which blends in linear light.
        opacity: f32,
        clip: Option<Squircle>,
        rim_highlight: f32,
    },
    Text {
        rect: Rect,
        local_rect: Rect,
        world_transform: Mat4,
        text: String,
        color: LinearRgba,
        font_size: f32,
        font: TextFont,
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
        /// The shape a view of a window is cut by, in the coordinates of `local_rect`.
        rounded: Option<RoundedRect>,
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
    /// and `new_buffer` at native 1:1 pixels, each repeating its last pixels where it does not
    /// reach. With one buffer as both, a window whose client lags behind its size.
    CrossfadeSurface {
        node_id: SceneNodeId,
        surface: SurfaceId,
        old_buffer: BufferHandle,
        old_src_rect: Option<Rect>,
        old_logical_size: (f32, f32),
        new_buffer: BufferHandle,
        new_src_rect: Option<Rect>,
        new_logical_size: (f32, f32),
        local_rect: Rect,
        world_transform: Mat4,
        world_bounds: Rect,
        blend: f32,
        opacity: f32,
        clip: Option<Squircle>,
        srgb_blend: bool,
        /// Per-surface colorimetry from `wp-color-management-v1` (default sRGB).
        color_description: ColorDescription,
        /// Per-surface rendering intent from `wp-color-management-v1`.
        rendering_intent: RenderingIntent,
    },
    /// Composite the linear `F16` offscreen group rendered by `PassKind::OffscreenGroup` through
    /// its shared $C^2$ squircle clip once (eliminating subsurface corner bleed).
    OffscreenGroup {
        pass_id: PassId,
        bounds: Rect,
        local_rect: Rect,
        world_transform: Mat4,
        clip: Squircle,
        opacity: f32,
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
        local_rect: Rect,
        world_transform: Mat4,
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
    /// Deduplicated mipmap / Lanczos-2 downscale chain pre-pass for clone thumbnails and
    /// for windows drawn much smaller than they are (`copies.rs`).
    MipmapDownscale {
        source: SurfaceId,
        buffer: BufferHandle,
        /// Where it is drawn: around all the places.
        at: Rect,
    },
    /// Offscreen group render pass preventing rounded-clip subsurface bleed.
    OffscreenGroup {
        node_id: SceneNodeId,
        surface: SurfaceId,
        clip: Squircle,
        bounds: Rect,
        ops: Vec<DrawOp>,
    },
    /// Dual-Kawase blur of `region`: the output once for all `xray` nodes, or behind one window.
    BackdropBlur {
        region: Rect,
        blur: WindowBlur,
        xray: bool,
    },
    /// Posture-compatible Liquid Glass pass driven by `wlrfx-background-effect-shape-v1`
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
    /// Number of visible nodes culled before GPU submission by front-to-back opaque occlusion.
    pub culled_nodes: usize,
    pub kms_plan: KmsScanoutPlan,
    /// Active target color space / HDR10 description for this output frame.
    pub output_color: ColorDescription,
    /// See [`KmsCapabilities::sdr_ramp`]; renderers read [`RenderGraph::ramp`].
    pub sdr_ramp: Option<Arc<[u16]>>,
}

impl RenderGraph {
    /// The apps' buffers that it draws or shows, each as often as it does.
    pub fn collect_buffer_ids(&self, out: &mut Vec<u64>) {
        for pass in &self.passes {
            match &pass.kind {
                PassKind::MipmapDownscale { buffer, .. }
                | PassKind::DirectScanout { buffer, .. } => {
                    out.push(buffer.id);
                }
                PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. } => {
                    for op in ops {
                        match op {
                            DrawOp::Surface { buffer, .. } => out.push(buffer.id),
                            DrawOp::CrossfadeSurface {
                                old_buffer,
                                new_buffer,
                                ..
                            } => {
                                out.push(old_buffer.id);
                                out.push(new_buffer.id);
                            }
                            DrawOp::LiquidGlassOverlay {
                                surface_buffer: Some(b),
                                ..
                            } => out.push(b.id),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if let CursorPlanePlan::SoftwareComposite {
            buffer: Some(b), ..
        } = self.kms_plan.cursor
        {
            out.push(b.id);
        }
    }
}

/// How colours are held in the scene of one frame. Both renderers take their surface transforms
/// from here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneSpace {
    pub primaries: ColorPrimaries,
    /// The last pass applies the display curve ([`RenderGraph::shows_display_curve`]).
    pub display_curve: bool,
}

impl SceneSpace {
    /// Whether `color` is SDR light, which the display curve is for. Other content undoes the
    /// curve, and cannot use the thumbnail pyramid, which is decoded as sRGB.
    #[must_use]
    pub fn is_sdr_light(color: &ColorDescription) -> bool {
        !color.is_hdr()
    }

    #[must_use]
    pub fn surface_transform(
        &self,
        color: &ColorDescription,
        intent: RenderingIntent,
    ) -> SurfaceColorTransform {
        SurfaceColorTransform::new(color, &self.primaries, intent)
            .undoing_display_curve(self.display_curve && !Self::is_sdr_light(color))
    }
}

/// `ramp` as one row of linear RGBA texels, for the last pass's `u_ramp_tex`.
#[must_use]
pub fn ramp_texels(ramp: &[u16]) -> Vec<[f32; 4]> {
    let size = ramp.len() / 3;
    let at = |c: usize, i: usize| f32::from(ramp[c * size + i]) / f32::from(u16::MAX);
    (0..size)
        .map(|i| [at(0, i), at(1, i), at(2, i), 1.0])
        .collect()
}

impl RenderGraph {
    #[must_use]
    pub fn scene_space(&self) -> SceneSpace {
        SceneSpace {
            primaries: self.working_primaries(),
            display_curve: self.shows_display_curve(),
        }
    }

    /// The last pass's colours. `scene_peak_ref`: the brightest light drawn, in SDR white.
    #[must_use]
    pub fn output_transform(&self, scene_peak_ref: f32) -> OutputColorTransform {
        OutputColorTransform::new(
            &self.working_primaries(),
            &self.output_color,
            scene_peak_ref,
        )
        .with_display_curve(self.shows_display_curve())
    }

    /// The gamma-control ramp the last pass applies: `u_ramp_size` is a third of its length, or 0
    /// for `None`.
    #[must_use]
    pub fn ramp(&self) -> Option<&Arc<[u16]>> {
        self.sdr_ramp
            .as_ref()
            .filter(|r| self.shows_display_curve() && r.len() >= 6)
    }

    /// The primaries the scene is drawn in. On an HDR output they are sRGB's, as on an SDR one:
    /// SDR content gives the same scene, in 0..1, whatever the output is, and only the last pass
    /// differs. Wider colours are negative there, which half floats hold
    /// ([`Self::needs_float_scene`]).
    #[must_use]
    pub fn working_primaries(&self) -> ColorPrimaries {
        if self.shows_display_curve() {
            ColorPrimaries::SRGB
        } else {
            self.output_color.primaries.chromaticities()
        }
    }

    /// Whether the last pass shows SDR light with the gamma of an SDR screen
    /// (`poise_math::sdr_display_light`), since the output is told absolute light.
    #[must_use]
    pub const fn shows_display_curve(&self) -> bool {
        matches!(
            self.output_color.transfer,
            TransferFunction::St2084Pq | TransferFunction::Hlg
        )
    }

    /// Whether the scene holds light that 8-bit targets cannot: HDR content, or on an HDR output
    /// also colours wider than sRGB.
    #[must_use]
    pub fn needs_float_scene(&self) -> bool {
        let wide = self.shows_display_curve();
        let needs = |c: &ColorDescription| {
            c.is_hdr() || c.peak_in_ref_white_units() > 1.001 || (wide && c.is_wide_gamut())
        };
        self.passes.iter().any(|pass| match &pass.kind {
            PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. } => {
                ops.iter().any(|op| match op {
                    DrawOp::Surface {
                        color_description, ..
                    }
                    | DrawOp::CrossfadeSurface {
                        color_description, ..
                    } => needs(color_description),
                    _ => false,
                })
            }
            PassKind::DirectScanout { .. } => needs(&self.output_color),
            _ => false,
        })
    }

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
                let async_flip = caps.async_flip_supported && caps.tearing_requested;
                let kms_plan = KmsScanoutPlan {
                    primary: PrimaryPlanePlan::DirectScanout {
                        surface,
                        buffer,
                        src_rect,
                        dst_rect,
                    },
                    overlays: Vec::new(),
                    cursor: cursor_plan,
                    scale,
                    async_flip,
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
                    culled_nodes: 0,
                    kms_plan,
                    output_color,
                    sdr_ramp: caps.sdr_ramp.clone(),
                }
            }
            Err(demotion_reason) => Self::compile_composited_internal(
                scene,
                &paint_list,
                output_rect,
                initial_damage,
                &caps,
                KmsScanoutPlan {
                    primary: PrimaryPlanePlan::GpuComposite {
                        reason: demotion_reason,
                    },
                    overlays: Vec::new(),
                    cursor: cursor_plan,
                    scale,
                    async_flip: false,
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
        let output_color = caps.output_color.clone();
        Self::compile_composited_internal(
            scene,
            &paint_list,
            output_rect,
            initial_damage,
            &caps,
            KmsScanoutPlan {
                primary: PrimaryPlanePlan::GpuComposite { reason },
                overlays: Vec::new(),
                cursor: cursor_plan,
                scale,
                async_flip: false,
            },
            output_color,
        )
    }

    /// The graph of a picture that does not show what `covers` hides, always composited.
    #[must_use]
    pub fn compile_covered(
        scene: &SceneGraph,
        covers: &Covers,
        output_rect: Rect,
        caps: KmsCapabilities,
        cursor: Option<CursorDescriptor>,
    ) -> Self {
        let paint_list = scene.covered_paint_order(covers);
        let kms_plan = KmsScanoutPlan {
            primary: PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::DisabledByConfig,
            },
            overlays: Vec::new(),
            cursor: plan_cursor_plane(cursor, output_rect, &caps),
            scale: caps.scale.clamp(0.25, 8.0),
            async_flip: false,
        };
        let output_color = caps.output_color.clone();
        Self::compile_composited_internal(
            scene,
            &paint_list,
            output_rect,
            vec![output_rect],
            &caps,
            kms_plan,
            output_color,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_composited_internal(
        scene: &SceneGraph,
        paint_list: &[ResolvedNode],
        output_rect: Rect,
        initial_damage: Vec<Rect>,
        caps: &KmsCapabilities,
        kms_plan: KmsScanoutPlan,
        output_color: ColorDescription,
    ) -> Self {
        Self::compile_composited_recorded(
            scene,
            paint_list,
            output_rect,
            initial_damage,
            caps,
            kms_plan,
            output_color,
            None,
        )
    }

    /// [`Self::compile_composited_internal`], and with `rec` what a kept graph needs to patch it
    /// ([`crate::KeptGraph`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_composited_recorded(
        scene: &SceneGraph,
        paint_list: &[ResolvedNode],
        output_rect: Rect,
        initial_damage: Vec<Rect>,
        caps: &KmsCapabilities,
        mut kms_plan: KmsScanoutPlan,
        output_color: ColorDescription,
        mut rec: Option<&mut Recorded>,
    ) -> Self {
        let (culled, culled_nodes, cull, xray_seen) =
            compute_occlusion_culling(paint_list, output_rect, kms_plan.scale);
        let (overlays, overlay_node_indices) =
            plan_overlay_planes(paint_list, &culled, output_rect, caps, kms_plan.cursor);
        kms_plan.overlays = overlays;

        let xray_blur = shared_xray_blur(paint_list, &culled, output_rect);

        let mut emit = Emitter {
            scene,
            paint_list,
            culled: &culled,
            overlay_node_indices: &overlay_node_indices,
            output_rect,
            scale: kms_plan.scale,
            passes: Vec::new(),
            pass_base: 0,
            main_deps: Vec::new(),
            mipmap_passes: BTreeMap::new(),
            unique_sources: BTreeMap::new(),
            expanded_damage: initial_damage,
            growths: Vec::new(),
            // Hardly ever more than an operation for each node.
            ops: Vec::with_capacity(paint_list.len() + 4),
            consumed_by_group: HashSet::new(),
            xray_blur,
            current_clip: None,
        };
        // The node the x-ray blur of the whole output is drawn with: the first part of a window.
        let mut xray_at = None;
        if let Some(rec) = rec.as_deref_mut() {
            rec.records.clear();
            rec.records.reserve(paint_list.len());
        }
        for (node_idx, node) in paint_list.iter().enumerate() {
            let drawn = emit.draws(node_idx);
            let (ops, passes) = (emit.ops.len(), emit.passes.len());
            if drawn {
                let had_xray = emit.xray_blur.is_some();
                emit.emit(node_idx);
                if had_xray && emit.xray_blur.is_none() {
                    xray_at = Some(node_idx);
                }
            }
            if let Some(rec) = rec.as_deref_mut() {
                rec.records.push(NodeRecord {
                    ops: ops..emit.ops.len(),
                    passes: passes..emit.passes.len(),
                    exit_clip: emit.current_clip,
                    source: if drawn { drawn_source(node) } else { None },
                });
            }
        }
        let Emitter {
            mut passes,
            main_deps,
            unique_sources,
            expanded_damage,
            mut ops,
            current_clip,
            growths,
            mipmap_passes,
            consumed_by_group,
            ..
        } = emit;
        if let Some(rec) = rec {
            rec.patchable = consumed_by_group.is_empty()
                && mipmap_passes.is_empty()
                && !passes
                    .iter()
                    .any(|p| matches!(p.kind, PassKind::OffscreenGroup { .. }));
            rec.growths = growths;
            rec.culled = culled;
            rec.cull = cull;
            rec.xray_seen = xray_seen;
            rec.xray = xray_blur.map(|blur| (blur, xray_at));
            rec.overlay = overlay_node_indices;
        }
        if current_clip.is_some() {
            ops.push(DrawOp::Clip { rect: None });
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
            culled_nodes,
            kms_plan,
            output_color,
            sdr_ramp: caps.sdr_ramp.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
