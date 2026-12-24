use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat4, OutputColorTransform, Point, Rect,
    RenderingIntent, Squircle, Srgba, SurfaceColorTransform, TransferFunction, whole_pixel,
};
use poise_scene::{
    BufferHandle, EffectShape, ResolvedNode, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId,
};
use poise_types::{FillKey, LayerEffects, TextFont, WindowBlur};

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
    /// The gamma-control ramp (red, green, blue, the same number of entries each) that the last
    /// pass must apply, on an output whose CRTC cannot (HDR). `None` for captures.
    pub sdr_ramp: Option<Arc<[u16]>>,
    /// Number of dedicated KMS hardware overlay planes available on this CRTC (`0` disables overlay offload).
    pub overlay_planes_available: usize,
    /// Whether the underlying DRM driver advertises asynchronous tearing page flips (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP`).
    pub async_flip_supported: bool,
    /// Whether the active fullscreen scanout surface requested `wp_tearing_control_v1` `PresentationHint::Async`.
    pub tearing_requested: bool,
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
            sdr_ramp: None,
            overlay_planes_available: 0,
            async_flip_supported: false,
            tearing_requested: false,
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

impl CursorDescriptor {
    /// Where the cursor plane goes on an output of `rect` at `scale`, in output pixels. The
    /// pointer and the hotspot are rounded apart, so the hotspot is a fixed number of pixels
    /// from a window that the pointer holds (`WmState::held_at`).
    #[must_use]
    pub fn plane_position(&self, rect: Rect, scale: f32) -> (i32, i32) {
        let along = |at: f32, origin: f32, hotspot: f32| {
            (whole_pixel((at - origin) * scale) - whole_pixel(hotspot * scale)) as i32
        };
        (
            along(self.position.x, rect.x, self.hotspot.x),
            along(self.position.y, rect.y, self.hotspot.y),
        )
    }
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
    /// A scene `clip_rect` cuts the candidate.
    ClipRectCuts,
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

/// Planned assignment for a dedicated KMS hardware overlay plane sitting above the primary plane.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayPlanePlan {
    pub node_id: SceneNodeId,
    pub surface: SurfaceId,
    pub buffer: BufferHandle,
    /// Source crop in buffer pixels.
    pub src_rect: Rect,
    /// Destination rectangle on CRTC in physical pixels.
    pub dst_rect: Rect,
    /// Plane alpha multiplier (`1.0` for opaque surfaces).
    pub alpha: f32,
}

/// Complete atomic KMS plane plan produced by `poise-render`'s fast-path analyzer.
#[derive(Debug, Clone, PartialEq)]
pub struct KmsScanoutPlan {
    pub primary: PrimaryPlanePlan,
    pub overlays: Vec<OverlayPlanePlan>,
    pub cursor: CursorPlanePlan,
    pub scale: f32,
    /// True when an atomic async tearing page flip (`DRM_MODE_PAGE_FLIP_ASYNC`) should be attempted.
    pub async_flip: bool,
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

    #[must_use]
    pub fn has_overlays(&self) -> bool {
        !self.overlays.is_empty()
    }

    #[must_use]
    pub fn overlay_count(&self) -> usize {
        self.overlays.len()
    }

    #[must_use]
    pub fn uses_async_flip(&self) -> bool {
        self.async_flip
    }
}

/// Typed uniform parameter attached to an extensible [`CustomPassSpec`].
#[derive(Debug, Clone, PartialEq)]
pub enum CustomUniformValue {
    Float(f32),
    Vec2([f32; 2]),
    Vec4([f32; 4]),
    Int(i32),
}

/// Extensible custom fragment shader pass descriptor attached to a compiled [`RenderGraph`].
#[derive(Debug, Clone, PartialEq)]
pub struct CustomPassSpec {
    /// Stable identifier of the fragment shader registered on the render backend.
    pub effect_id: String,
    /// Target region in global logical compositor coordinates (`None` = full output).
    pub region: Option<Rect>,
    /// Custom uniform values uploaded when executing the fragment shader.
    pub uniforms: Vec<(String, CustomUniformValue)>,
    /// When `true`, snapshots the linear `F16` scene buffer into `u_scene_tex` (unit 0) before drawing.
    pub reads_scene: bool,
}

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
        local_rect: Rect,
        world_transform: Mat4,
        world_bounds: Rect,
        blend: f32,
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
    /// Deduplicated mipmap / Lanczos-2 downscale chain pre-pass for minified clone thumbnails.
    MipmapDownscale {
        source: SurfaceId,
        buffer: BufferHandle,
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
    /// Swaypplet-compatible Liquid Glass pass driven by `wlrfx-background-effect-shape-v1`
    /// and `wp-alpha-modifier-v1` (frost radius scales down proportionally with `effective_alpha`).
    LiquidGlass {
        node_id: SceneNodeId,
        shapes: Vec<EffectShape>,
        material: LayerEffects,
        effective_alpha: f32,
        scaled_frost_radius: f32,
    },
    /// Extensible custom fragment shader pass registered on the GPU backend.
    CustomPass(CustomPassSpec),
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

/// The `(own, inherited)` parts of a node's resolved opacity. A node that is not in the scene (one
/// a mode injects) has nothing to inherit from.
fn split_opacity(resolved: f32, own: Option<f32>) -> (f32, f32) {
    match own {
        Some(own) if own > 0.001 => (own.min(1.0), (resolved / own.min(1.0)).clamp(0.0, 1.0)),
        _ => (resolved, 1.0),
    }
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

    /// Attach an extensible custom fragment shader pass to execute after the current final pass
    /// in this render graph DAG (e.g. post-processing, color grading, or compositor overlays).
    pub fn push_custom_pass(&mut self, spec: CustomPassSpec) -> PassId {
        let depends_on = self.passes.last().map(|p| vec![p.id]).unwrap_or_default();
        let id = PassId(self.passes.len());
        self.passes.push(RenderPass {
            id,
            depends_on,
            kind: PassKind::CustomPass(spec),
        });
        id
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

    fn compile_composited_internal(
        scene: &SceneGraph,
        paint_list: &[ResolvedNode],
        output_rect: Rect,
        initial_damage: Vec<Rect>,
        caps: &KmsCapabilities,
        mut kms_plan: KmsScanoutPlan,
        output_color: ColorDescription,
    ) -> Self {
        let (culled, culled_nodes) =
            compute_occlusion_culling(paint_list, output_rect, kms_plan.scale);
        let (overlays, overlay_node_indices) =
            plan_overlay_planes(paint_list, &culled, output_rect, caps);
        kms_plan.overlays = overlays;

        let mut passes = Vec::new();
        let mut main_deps = Vec::new();
        let mut mipmap_passes: BTreeMap<SurfaceId, PassId> = BTreeMap::new();
        let mut unique_sources = BTreeMap::<SurfaceId, ()>::new();
        let mut expanded_damage = initial_damage;
        // Hardly ever more than an operation for each node.
        let mut ops = Vec::with_capacity(paint_list.len() + 4);
        let mut consumed_by_group: HashSet<usize> = HashSet::new();
        let mut xray_blur = paint_list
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
            });

        let mut current_clip: Option<Rect> = None;
        for (node_idx, node) in paint_list.iter().enumerate() {
            if culled[node_idx]
                || overlay_node_indices.contains(&node_idx)
                || consumed_by_group.contains(&node_idx)
                || !node_visible_on_output(node, output_rect)
            {
                continue;
            }
            if node.clip_rect != current_clip {
                current_clip = node.clip_rect;
                ops.push(DrawOp::Clip { rect: current_clip });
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
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        color: *color,
                        opacity: node.opacity,
                        clip: node.clip,
                    });
                }
                SceneNodeKind::Wallpaper => {
                    ops.push(DrawOp::Wallpaper {
                        rect: node.world_bounds,
                        opacity: node.opacity,
                    });
                }
                SceneNodeKind::TabSlot { color, .. } => {
                    if color.a > 0.001 {
                        ops.push(DrawOp::SolidRect {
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
                } => {
                    if !text.is_empty() {
                        ops.push(DrawOp::Text {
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
                } => {
                    let (own, inherited) =
                        split_opacity(node.opacity, scene.get(node.id).map(|n| n.opacity));
                    ops.push(DrawOp::HaloOutline {
                        rect: node.world_bounds,
                        local_rect: node.local_rect,
                        world_transform: node.world_transform,
                        color: LinearRgba {
                            a: color.a * own,
                            ..*color
                        },
                        thickness: *thickness,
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
                    // The real one first: it reads the scene, which must not hold the other yet.
                    for (xray, opacity) in [(false, real), (true, xray)] {
                        if opacity > 0.0 {
                            ops.push(DrawOp::BackdropBlurOverlay {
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
                            scene,
                            *surface,
                            paint_list,
                            node_idx,
                            &culled,
                            &overlay_node_indices,
                            &mut consumed_by_group,
                            &mut unique_sources,
                            &mut group_ops,
                        );
                        let pass_id = PassId(passes.len());
                        passes.push(RenderPass {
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
                        main_deps.push(pass_id);
                        ops.push(DrawOp::OffscreenGroup {
                            pass_id,
                            bounds: node.world_bounds,
                            local_rect: node.local_rect,
                            world_transform: node.world_transform,
                            clip,
                            opacity: node.opacity,
                        });
                    } else {
                        ops.push(crossfade_op);
                    }
                }
                SceneNodeKind::SurfaceInstance { surface, .. }
                | SceneNodeKind::LayerSurface { surface, .. } => {
                    if let Some(buffer) = node.buffer {
                        unique_sources.insert(*surface, ());
                        let use_offscreen = node.needs_offscreen_clip && node.clip.is_some();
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
                            fill_key: node.fill_key,
                            srgb_blend: matches!(node.kind, SceneNodeKind::SurfaceInstance { .. }),
                            is_clone: false,
                            mipmapped: false,
                            color_description: node.color_description.clone(),
                            rendering_intent: node.rendering_intent,
                        };
                        if use_offscreen && let Some(clip) = node.clip {
                            let mut group_ops = vec![surf_op];
                            collect_subsurface_group_ops(
                                scene,
                                *surface,
                                paint_list,
                                node_idx,
                                &culled,
                                &overlay_node_indices,
                                &mut consumed_by_group,
                                &mut unique_sources,
                                &mut group_ops,
                            );
                            // The group covers what the surface alone would: its quad, not
                            // the node's bounds, which a buffer a pixel wider than the logical
                            // size makes a fraction larger and which would move the clip's
                            // anti-aliased edge out by a pixel when a subsurface appears.
                            let pass_id = PassId(passes.len());
                            passes.push(RenderPass {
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
                            main_deps.push(pass_id);
                            ops.push(DrawOp::OffscreenGroup {
                                pass_id,
                                bounds: node.surface_bounds,
                                local_rect: node.local_rect,
                                world_transform: node.world_transform,
                                clip,
                                opacity: node.opacity,
                            });
                        } else {
                            ops.push(surf_op);
                        }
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

fn node_visible_on_output(node: &ResolvedNode, output_rect: Rect) -> bool {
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
        let (dst_x, dst_y) = cur.plane_position(output_rect, scale);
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
    if clip_rect_cuts(candidate) {
        return Err(ScanoutDemotionReason::ClipRectCuts);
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

/// Most damage rectangles a frame keeps before they are merged into their bounding box, as
/// `DamageTracker::add_rect` does.
const MAX_EXPANDED_DAMAGE_RECTS: usize = 64;

/// True when the node's scene `clip_rect` hides some of what it draws (half a pixel of slack).
fn clip_rect_cuts(node: &ResolvedNode) -> bool {
    node.clip_rect
        .is_some_and(|c| !rect_covers(c.expand(0.5), node.world_bounds.union(node.surface_bounds)))
}

fn rect_covers(outer: Rect, inner: Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// The opacities at which a `BackdropBlur` draws what really lies under it and, over that, the
/// x-ray blur, so that together they cover as `node.opacity` does and `content_below` of what
/// shows is real. One of them is 0 except while a tile goes from one to the other.
fn backdrop_opacities(node: &ResolvedNode) -> (f32, f32) {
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

/// Grow the damage that meets `region` by `radius`, because a backdrop read there changes as far
/// as it samples. A grown piece that an existing rectangle already covers is dropped, and a list
/// longer than [`MAX_EXPANDED_DAMAGE_RECTS`] collapses to its bounding box, so many overlapping
/// blur regions cannot multiply the list once per node.
fn expand_damage_for_region(damage: &mut Vec<Rect>, region: Rect, radius: f32, output_rect: Rect) {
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

/// Subtract `cut` from `rect`, pushing non-empty residual rectangles into `out`.
fn subtract_rect(rect: Rect, cut: Rect, out: &mut Vec<Rect>) {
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
fn rect_fully_covered_by(target: Rect, occluders: &[Rect]) -> bool {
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

/// Front-to-back opaque occlusion culling over `paint_list`.
///
/// Culls any visible node whose on-output footprint is completely covered by opaque non-rounded
/// untransformed surfaces in front of it, while preserving any node whose pixels are read by an
/// active (non-culled) `BackdropBlur`, `XrayBlur`, or `LiquidGlass` node in front of it.
fn compute_occlusion_culling(
    paint_list: &[ResolvedNode],
    output_rect: Rect,
    scale: f32,
) -> (Vec<bool>, usize) {
    let mut culled = vec![false; paint_list.len()];
    let mut culled_count = 0usize;
    let mut occluders: Vec<Rect> = Vec::new();
    let mut backdrop_reads: Vec<Rect> = Vec::new();
    let mut xray_active = false;
    let inv_scale = 1.0 / scale.clamp(0.25, 8.0);

    for (idx, node) in paint_list.iter().enumerate().rev() {
        if !node_visible_on_output(node, output_rect) {
            continue;
        }
        if matches!(node.kind, SceneNodeKind::Root | SceneNodeKind::Group { .. }) {
            continue;
        }

        let is_window_node = matches!(
            node.kind,
            SceneNodeKind::BackdropBlur { .. }
                | SceneNodeKind::WindowShadow { .. }
                | SceneNodeKind::HaloOutline { .. }
                | SceneNodeKind::SurfaceInstance { .. }
                | SceneNodeKind::CrossfadeSurface { .. }
        );

        let clipped = node
            .world_bounds
            .union(node.surface_bounds)
            .intersection(output_rect);

        if let Some(target) = clipped {
            let needed_for_xray = xray_active && !is_window_node;
            let needed_for_backdrop = backdrop_reads.iter().any(|r| r.intersects(target));
            if !needed_for_xray && !needed_for_backdrop && rect_fully_covered_by(target, &occluders)
            {
                culled[idx] = true;
                culled_count += 1;
                continue;
            }
        }

        // Non-culled node: record any backdrop regions it samples from below.
        if let Some(glass) = &node.glass {
            let reach = glass.material.backdrop_reach();
            for s in &glass.shapes {
                let world_shape = Rect::new(
                    node.world_bounds.x + s.rect.x,
                    node.world_bounds.y + s.rect.y,
                    s.rect.w,
                    s.rect.h,
                );
                if let Some(r) = world_shape.expand(reach).intersection(output_rect) {
                    backdrop_reads.push(r);
                }
            }
        }
        if let SceneNodeKind::BackdropBlur { blur, .. } = node.kind {
            let (real, xray) = backdrop_opacities(node);
            xray_active |= xray > 0.0;
            if real > 0.0 {
                let reach = blur.reach() * inv_scale;
                if let Some(r) = node.world_bounds.expand(reach).intersection(output_rect) {
                    backdrop_reads.push(r);
                }
            }
        }

        // Record opaque occluder footprint for nodes further behind.
        if let Some(occ) = opaque_occluder_rect(node, output_rect) {
            occluders.push(occ);
        }
    }

    (culled, culled_count)
}

/// Promote up to `caps.overlay_planes_available` topmost opaque, untransformed, non-rounded,
/// color-space-compatible `SurfaceInstance` nodes onto dedicated KMS hardware overlay planes.
///
/// Only promotes nodes that have NO visible unculled node intersecting them above in paint order
/// (so glass/HUD/floating overlays above a window are never drawn underneath it) and ensures
/// promoted overlay planes do not overlap one another.
fn plan_overlay_planes(
    paint_list: &[ResolvedNode],
    culled: &[bool],
    output_rect: Rect,
    caps: &KmsCapabilities,
) -> (Vec<OverlayPlanePlan>, HashSet<usize>) {
    if !caps.atomic || caps.session_locked || caps.overlay_planes_available == 0 {
        return (Vec::new(), HashSet::new());
    }
    let scale = caps.scale.clamp(0.25, 8.0);
    let mut promoted = Vec::new();
    let mut promoted_indices = HashSet::new();
    let mut above_bounds: Vec<Rect> = Vec::new();

    for (idx, node) in paint_list.iter().enumerate().rev() {
        if culled[idx] || !node_visible_on_output(node, output_rect) {
            continue;
        }
        if matches!(node.kind, SceneNodeKind::Root | SceneNodeKind::Group { .. }) {
            continue;
        }
        let bounds = node.world_bounds.union(node.surface_bounds);
        let obstructed_above = above_bounds.iter().any(|r| r.intersects(bounds));

        let eligible = !obstructed_above
            && promoted.len() < caps.overlay_planes_available
            && node.opacity >= 0.999
            && node.clip.is_none_or(|c| c.is_sharp())
            && !clip_rect_cuts(node)
            && node.world_transform.is_pure_2d_translation()
            && node.glass.is_none()
            && node.fill_key.is_none()
            && !node.needs_offscreen_clip
            && node
                .color_description
                .scanout_compatible_with(&caps.output_color)
            && node.surface_bounds.x >= output_rect.x - 0.5
            && node.surface_bounds.y >= output_rect.y - 0.5
            && node.surface_bounds.right() <= output_rect.right() + 0.5
            && node.surface_bounds.bottom() <= output_rect.bottom() + 0.5;

        if eligible
            && let SceneNodeKind::SurfaceInstance { surface, .. } = node.kind
            && let Some(buffer) = node.buffer
            && buffer.opaque
            && !node.surface_bounds.is_empty()
        {
            let src_rect = node
                .src_rect
                .unwrap_or_else(|| Rect::new(0.0, 0.0, buffer.width as f32, buffer.height as f32));
            let dst_rect = Rect::new(
                ((node.surface_bounds.x - output_rect.x) * scale).round(),
                ((node.surface_bounds.y - output_rect.y) * scale).round(),
                (node.surface_bounds.w * scale).round().max(1.0),
                (node.surface_bounds.h * scale).round().max(1.0),
            );
            promoted.push(OverlayPlanePlan {
                node_id: node.id,
                surface,
                buffer,
                src_rect,
                dst_rect,
                alpha: 1.0,
            });
            promoted_indices.insert(idx);
        }
        above_bounds.push(bounds);
    }

    // Preserve back-to-front paint order in the returned plan.
    promoted.reverse();
    (promoted, promoted_indices)
}

/// Collect all descendant subsurface IDs of `parent` from `scene.surfaces`.
fn collect_descendant_subsurfaces(
    scene: &SceneGraph,
    parent: SurfaceId,
    out: &mut poise_scene::SurfaceSet,
) {
    let Some(src) = scene.surfaces.get(parent) else {
        return;
    };
    for &child in &src.subsurfaces {
        if out.insert(child) {
            collect_descendant_subsurfaces(scene, child, out);
        }
    }
}

/// Pull matching subsurface `SurfaceInstance` nodes into an `OffscreenGroup` pass so they render
/// into the shared offscreen FBO and clip once through the parent's $C^2$ squircle clip.
#[allow(clippy::too_many_arguments)]
fn collect_subsurface_group_ops(
    scene: &SceneGraph,
    parent_surface: SurfaceId,
    paint_list: &[ResolvedNode],
    parent_idx: usize,
    culled: &[bool],
    overlay_node_indices: &HashSet<usize>,
    consumed_by_group: &mut HashSet<usize>,
    unique_sources: &mut BTreeMap<SurfaceId, ()>,
    group_ops: &mut Vec<DrawOp>,
) {
    let mut sub_ids = poise_scene::SurfaceSet::default();
    collect_descendant_subsurfaces(scene, parent_surface, &mut sub_ids);
    if sub_ids.is_empty() {
        return;
    }
    for (idx, sub_node) in paint_list.iter().enumerate().skip(parent_idx + 1) {
        if culled[idx] || overlay_node_indices.contains(&idx) || consumed_by_group.contains(&idx) {
            continue;
        }
        if let SceneNodeKind::SurfaceInstance { surface, .. } = sub_node.kind
            && sub_ids.contains(&surface)
            && let Some(buffer) = sub_node.buffer
        {
            consumed_by_group.insert(idx);
            unique_sources.insert(surface, ());
            group_ops.push(DrawOp::Surface {
                node_id: sub_node.id,
                surface,
                buffer,
                src_rect: sub_node.src_rect,
                local_rect: sub_node.local_rect,
                world_transform: sub_node.world_transform,
                world_bounds: sub_node.surface_bounds,
                opacity: sub_node.opacity,
                clip: None,
                fill_key: sub_node.fill_key,
                srgb_blend: true,
                is_clone: false,
                mipmapped: false,
                color_description: sub_node.color_description.clone(),
                rendering_intent: sub_node.rendering_intent,
            });
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use poise_look_edge::ReconcilerConfig;
    use poise_testkit::LookRig;
    use poise_wm::WmState;

    /// An outline's own opacity is part of its colour, as it is drawn at rest; only what it
    /// inherits from a fading window is the op's opacity.
    #[test]
    fn an_outline_tells_its_own_opacity_from_the_windows() {
        let output = Rect::new(0.0, 0.0, 640.0, 360.0);
        let mut scene = SceneGraph::new();
        let group = scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            output,
        );
        let outline = scene.add_node(
            group,
            SceneNodeKind::HaloOutline {
                color: LinearRgba::new(0.2, 0.4, 0.6, 1.0),
                thickness: 2.0,
                rim_highlight: 0.0,
            },
            Rect::new(10.0, 10.0, 100.0, 100.0),
        );
        for (own, window) in [(1.0, 1.0), (0.9, 1.0), (1.0, 0.3), (0.9, 0.3)] {
            scene.get_mut(outline).unwrap().opacity = own;
            scene.get_mut(group).unwrap().opacity = window;
            let graph = RenderGraph::compile(&scene, output, vec![output]);
            let drawn = graph
                .passes
                .iter()
                .find_map(|p| match &p.kind {
                    PassKind::MainComposite { ops } => ops.iter().find_map(|op| match op {
                        DrawOp::HaloOutline { color, opacity, .. } => Some((color.a, *opacity)),
                        _ => None,
                    }),
                    _ => None,
                })
                .expect("the outline is drawn");
            assert!(
                (drawn.0 - own).abs() < 1e-5 && (drawn.1 - window).abs() < 1e-5,
                "own {own}, window {window}: {drawn:?}"
            );
        }
    }

    /// A clipped group brackets its nodes' ops with `Clip`; a fullscreen window still scans
    /// out when its space's clip covers the output, and does not when the clip cuts it.
    #[test]
    fn clip_rect_emits_clip_ops_and_gates_direct_scanout() {
        let output = Rect::new(0.0, 0.0, 640.0, 360.0);
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 9,
                width: 640,
                height: 360,
                opaque: true,
                generation: 1,
            }),
            vec![],
        );
        let space = scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            output,
        );
        scene.get_mut(space).unwrap().clip_rect = Some(output);
        scene.add_node(
            space,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );
        let graph = RenderGraph::compile(&scene, output, vec![output]);
        assert!(graph.direct_scanout, "{:?}", graph.kms_plan.primary);

        scene.get_mut(space).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 320.0, 360.0));
        let graph = RenderGraph::compile(&scene, output, vec![output]);
        assert!(!graph.direct_scanout);
        assert_eq!(
            graph.kms_plan.primary,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::ClipRectCuts
            }
        );
        let ops = graph
            .passes
            .iter()
            .find_map(|p| match &p.kind {
                PassKind::MainComposite { ops } => Some(ops),
                _ => None,
            })
            .expect("main composite");
        let kinds: Vec<&str> = ops
            .iter()
            .map(|op| match op {
                DrawOp::Clip { rect: Some(_) } => "clip",
                DrawOp::Clip { rect: None } => "unclip",
                DrawOp::Surface { .. } => "surface",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["clip", "surface", "unclip"]);
        assert_eq!(
            ops[0],
            DrawOp::Clip {
                rect: Some(Rect::new(0.0, 0.0, 320.0, 360.0))
            }
        );
    }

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
        let mut reconciler = LookRig::new(ReconcilerConfig {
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

    #[test]
    fn front_to_back_occlusion_culling_skips_covered_nodes_and_preserves_blur_backdrops() {
        let output = Rect::new(0.0, 0.0, 640.0, 360.0);
        let mut scene = SceneGraph::new();

        // Background solid rect + hidden window completely covered by a sharp opaque top window.
        let bg = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.1, 0.2, 0.3, 1.0),
            },
            output,
        );
        scene.get_mut(bg).unwrap().z_index = 0;

        let hidden_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            hidden_surf,
            Some(BufferHandle {
                id: 10,
                generation: 1,
                width: 300,
                height: 200,
                opaque: true,
            }),
            Vec::new(),
        );
        let hidden_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: hidden_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::new(100.0, 80.0, 300.0, 200.0),
        );
        scene.get_mut(hidden_node).unwrap().z_index = 10;

        let cover_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            cover_surf,
            Some(BufferHandle {
                id: 11,
                generation: 1,
                width: 640,
                height: 360,
                opaque: true,
            }),
            Vec::new(),
        );
        let cover_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: cover_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );
        scene.get_mut(cover_node).unwrap().z_index = 20;

        let graph = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            KmsCapabilities {
                direct_scanout_enabled: false,
                ..KmsCapabilities::default()
            },
            None,
        );
        assert_eq!(
            graph.culled_nodes, 2,
            "both background rect and hidden window must be culled behind sharp opaque cover"
        );
        let main_ops = graph
            .passes
            .iter()
            .find_map(|p| match &p.kind {
                PassKind::MainComposite { ops } => Some(ops),
                _ => None,
            })
            .expect("MainComposite pass");
        assert_eq!(
            main_ops.len(),
            1,
            "only the top cover surface should remain"
        );

        // Rounded cover does NOT occlude behind its rounded corners -> zero nodes culled.
        scene.get_mut(cover_node).unwrap().clip = Some(Squircle::new(12.0, 3.2));
        let graph_rounded = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            KmsCapabilities {
                direct_scanout_enabled: false,
                ..KmsCapabilities::default()
            },
            None,
        );
        assert_eq!(
            graph_rounded.culled_nodes, 0,
            "rounded top surface must not cull nodes behind it"
        );
        scene.get_mut(cover_node).unwrap().clip = None;

        // Active BackdropBlur above preserves intersecting backdrop nodes below it.
        let blur_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            blur_surf,
            Some(BufferHandle {
                id: 12,
                generation: 1,
                width: 300,
                height: 200,
                opaque: false,
            }),
            Vec::new(),
        );
        let blur_node = scene.add_node(
            scene.root,
            SceneNodeKind::BackdropBlur {
                surface: blur_surf,
                blur: poise_wm::WindowBlur::default(),
                xray: false,
            },
            Rect::new(100.0, 80.0, 300.0, 200.0),
        );
        scene.get_mut(blur_node).unwrap().z_index = 30;
        let graph_with_blur = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            KmsCapabilities {
                direct_scanout_enabled: false,
                ..KmsCapabilities::default()
            },
            None,
        );
        assert_eq!(
            graph_with_blur.culled_nodes, 0,
            "active BackdropBlur above must conservatively preserve intersecting backdrop nodes"
        );
    }

    /// An opening window damages its shadow, its lines, its content and the windows it moves,
    /// many rectangles inside a few larger ones. Over 8 they reach the renderer as one
    /// bounding box (`physical_damage_rects`), so a frame draws one slice: dropping the inner
    /// ones would leave a few overlapping slices, each drawing the ops under it again (5982e378
    /// made an open +75 % dearer on GLES that way).
    #[cfg(any(feature = "gles", feature = "vulkan"))]
    #[test]
    fn nested_damage_of_an_opening_window_stays_one_slice() {
        let output = Rect::new(0.0, 0.0, 1280.0, 800.0);
        let mut scene = SceneGraph::new();
        scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            output,
        );
        let mut damage = vec![
            Rect::new(0.0, 0.0, 600.0, 400.0),
            Rect::new(500.0, 0.0, 700.0, 400.0),
            Rect::new(300.0, 300.0, 600.0, 300.0),
        ];
        damage.extend((0..7).map(|i| Rect::new(20.0 + i as f32 * 60.0, 40.0, 50.0, 300.0)));
        let graph = RenderGraph::compile(&scene, output, damage);
        let slices = crate::damage::physical_damage_rects(
            &graph.expanded_damage,
            graph.output_rect,
            1.0,
            1280,
            800,
        );
        assert_eq!(slices.len(), 1, "one slice, got {slices:?}");
    }

    #[test]
    fn many_overlapping_blur_nodes_keep_damage_bounded() {
        // 40 blurred tiled windows (8x5 at 1920x1080), damage in every one: each blur node used to
        // append a grown copy of every rectangle it met, doubling the list once per node.
        let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut scene = SceneGraph::new();
        let blur = poise_wm::WindowBlur {
            enabled: true,
            ..poise_wm::WindowBlur::default()
        };
        let reach = blur.reach();
        assert!(
            reach > 0.0,
            "the test needs a blur that reaches outside its window"
        );
        let (cols, rows) = (8, 5);
        let (w, h) = (output.w / cols as f32, output.h / rows as f32);
        let mut damage = Vec::new();
        for i in 0..cols * rows {
            let rect = Rect::new((i % cols) as f32 * w, (i / cols) as f32 * h, w, h);
            let surface = scene.surfaces.create_surface();
            scene.surfaces.commit_buffer(
                surface,
                Some(BufferHandle {
                    id: 100 + i as u64,
                    generation: 1,
                    width: w as u32,
                    height: h as u32,
                    opaque: false,
                }),
                Vec::new(),
            );
            let node = scene.add_node(
                scene.root,
                SceneNodeKind::BackdropBlur {
                    surface,
                    blur,
                    xray: false,
                },
                rect,
            );
            scene.get_mut(node).unwrap().z_index = 10 + i;
            damage.push(Rect::new(rect.x + 4.0, rect.y + 4.0, 8.0, 8.0));
        }

        let graph = RenderGraph::compile_for_output(
            &scene,
            output,
            damage.clone(),
            KmsCapabilities {
                direct_scanout_enabled: false,
                ..KmsCapabilities::default()
            },
            None,
        );

        assert!(
            graph.expanded_damage.len() <= MAX_EXPANDED_DAMAGE_RECTS,
            "expanded damage must stay bounded, got {} rectangles",
            graph.expanded_damage.len()
        );
        // Still conservative: every original rectangle and its blur reach stays covered.
        for d in &damage {
            let grown = d.expand(reach).intersection(output).unwrap();
            assert!(
                graph.expanded_damage.iter().any(|e| rect_covers(*e, grown)),
                "damage {d:?} grown by the blur reach must stay covered"
            );
        }
    }

    #[test]
    fn expand_damage_for_region_skips_covered_pieces() {
        let output = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let region = Rect::new(100.0, 100.0, 200.0, 200.0);
        let mut damage = vec![Rect::new(150.0, 150.0, 10.0, 10.0)];
        expand_damage_for_region(&mut damage, region, 20.0, output);
        assert_eq!(damage.len(), 2);
        assert!(damage[1].approx_eq(Rect::new(130.0, 130.0, 50.0, 50.0), 1e-3));
        // Stacked blurs over the same region spread the damage until it fills the region and its
        // reach; after that a repeat adds nothing instead of another copy of every rectangle.
        for _ in 0..40 {
            expand_damage_for_region(&mut damage, region, 20.0, output);
        }
        let settled = damage.clone();
        assert!(
            settled.len() <= 12,
            "repeat regions must not pile up copies: {settled:?}"
        );
        assert!(
            settled
                .iter()
                .any(|d| d.approx_eq(region.expand(20.0), 1e-3)),
            "the damage must reach the whole region plus its reach: {settled:?}"
        );
        expand_damage_for_region(&mut damage, region, 20.0, output);
        assert_eq!(damage, settled, "a settled region must add nothing");
    }

    #[test]
    fn overlay_plane_plan_and_tearing_async_flip_negotiation() {
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut scene = SceneGraph::new();

        // Background desktop surface + floating opaque video surface above it.
        let bg_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            bg_surf,
            Some(BufferHandle {
                id: 1,
                generation: 1,
                width: 1280,
                height: 720,
                opaque: true,
            }),
            Vec::new(),
        );
        let bg_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: bg_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );
        scene.get_mut(bg_node).unwrap().z_index = 0;

        let video_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            video_surf,
            Some(BufferHandle {
                id: 2,
                generation: 1,
                width: 640,
                height: 360,
                opaque: true,
            }),
            Vec::new(),
        );
        let video_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: video_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::new(320.0, 180.0, 640.0, 360.0),
        );
        scene.get_mut(video_node).unwrap().z_index = 10;

        let caps = KmsCapabilities {
            direct_scanout_enabled: true,
            overlay_planes_available: 1,
            async_flip_supported: true,
            tearing_requested: true,
            ..KmsCapabilities::default()
        };
        let graph = RenderGraph::compile_for_output(&scene, output, vec![output], caps, None);
        assert!(
            !graph.direct_scanout,
            "two stacked surfaces cannot direct-scanout"
        );
        assert_eq!(
            graph.kms_plan.overlays.len(),
            1,
            "topmost opaque untransformed video surface should be promoted to overlay plane"
        );
        assert_eq!(graph.kms_plan.overlays[0].surface, video_surf);
        assert_eq!(
            graph.kms_plan.overlays[0].dst_rect,
            Rect::new(320.0, 180.0, 640.0, 360.0)
        );
        assert!(
            !graph.kms_plan.async_flip,
            "async flip only activates on fullscreen direct scanout"
        );

        // Fullscreen single-surface scanout + tearing_requested + async_flip_supported => async_flip!
        let mut fs_scene = SceneGraph::new();
        let game_surf = fs_scene.surfaces.create_surface();
        fs_scene.surfaces.commit_buffer(
            game_surf,
            Some(BufferHandle {
                id: 99,
                generation: 1,
                width: 1280,
                height: 720,
                opaque: true,
            }),
            Vec::new(),
        );
        fs_scene.add_node(
            fs_scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: game_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );
        let fs_graph = RenderGraph::compile_for_output(
            &fs_scene,
            output,
            vec![output],
            KmsCapabilities {
                direct_scanout_enabled: true,
                async_flip_supported: true,
                tearing_requested: true,
                ..KmsCapabilities::default()
            },
            None,
        );
        assert!(fs_graph.direct_scanout);
        assert!(
            fs_graph.kms_plan.async_flip,
            "fullscreen tearing game must negotiate async flip"
        );

        // When driver does not support async flip, gracefully fall back to vsync.
        let vsync_graph = RenderGraph::compile_for_output(
            &fs_scene,
            output,
            vec![output],
            KmsCapabilities {
                direct_scanout_enabled: true,
                async_flip_supported: false,
                tearing_requested: true,
                ..KmsCapabilities::default()
            },
            None,
        );
        assert!(vsync_graph.direct_scanout);
        assert!(!vsync_graph.kms_plan.async_flip);
    }

    #[test]
    fn push_custom_pass_appends_dependent_pass() {
        let output = Rect::new(0.0, 0.0, 320.0, 200.0);
        let scene = SceneGraph::new();
        let mut graph = RenderGraph::compile(&scene, output, vec![output]);
        let before_len = graph.passes.len();
        let id = graph.push_custom_pass(CustomPassSpec {
            effect_id: "invert".to_string(),
            region: Some(output),
            reads_scene: true,
            uniforms: vec![("u_strength".into(), CustomUniformValue::Float(1.0))],
        });
        assert_eq!(graph.passes.len(), before_len + 1);
        assert_eq!(graph.passes.last().unwrap().id, id);
        assert!(matches!(
            graph.passes.last().unwrap().kind,
            PassKind::CustomPass(_)
        ));
    }
}
