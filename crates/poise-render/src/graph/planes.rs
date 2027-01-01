//! What the display hardware shows by itself: a window that covers the screen, the pointer, and
//! planes for single windows.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use poise_math::{ColorDescription, Point, Rect, whole_pixel};
use poise_scene::{BufferHandle, ResolvedNode, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::{OutputTransform, SurfaceId};

use super::DrawOp;
use super::culling::{clip_rect_cuts, node_visible_on_output, opaque_occluder_rect, rect_covers};
use super::emit::{crossfade_op, drawn_small};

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
    /// No app's buffer goes on a plane by itself: all of it is drawn.
    pub apps_are_drawn: bool,
    /// Output target color space / HDR10 description.
    pub output_color: ColorDescription,
    /// The gamma-control ramp (red, green, blue, the same number of entries each) that the last
    /// pass must apply, on an output whose CRTC cannot (HDR). `None` for captures.
    pub sdr_ramp: Option<Arc<[u16]>>,
    /// How many planes this screen has above that of the drawing, for a window each. None of them has to
    /// blend: only what is opaque goes there.
    pub overlay_planes_available: usize,
    /// Whether the underlying DRM driver advertises asynchronous tearing page flips (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP`).
    pub async_flip_supported: bool,
    /// Whether the active fullscreen scanout surface requested `wp_tearing_control_v1` `PresentationHint::Async`.
    pub tearing_requested: bool,
    /// The screen is turned. The one plane that turns is that of the drawing.
    pub rotated: bool,
}

impl Default for KmsCapabilities {
    fn default() -> Self {
        Self {
            atomic: true,
            direct_scanout_enabled: true,
            hardware_cursor_enabled: true,
            cursor_max_size: (64, 64),
            scale: 1.0,
            apps_are_drawn: false,
            output_color: ColorDescription::srgb(),
            sdr_ramp: None,
            overlay_planes_available: 0,
            async_flip_supported: false,
            tearing_requested: false,
            rotated: false,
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
    AppsAreDrawn,
    SoftwareCursorRequired,
    NoFullscreenCandidate,
    MultipleVisibleSurfaces,
    /// The window has subsurfaces (a browser's video) and nothing else shows.
    Subsurfaces,
    /// A layer surface (a notification, an on-screen display, a wallpaper program) shows too.
    LayerSurfaceVisible,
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
    /// The client drew it in shared memory: there is no buffer that KMS could show.
    NotADmabuf,
    /// KMS did not make a framebuffer of the client's buffer (its format or modifier).
    FramebufferRefused,
    /// The plane cannot read YUV with the matrix and range of the client's buffer.
    VideoCoding,
    /// The client hands its picture over turned, which its plane would show as it is stored.
    TurnedBuffer,
    /// The output is rotated.
    OutputRotated,
    /// Poise applies the gamma ramp (night light) itself, on an HDR output.
    RampInHdr,
}

impl ScanoutDemotionReason {
    /// Its name in the health log.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DisabledByConfig => "disabled",
            Self::NonAtomicDevice => "not_atomic",
            Self::AppsAreDrawn => "locked",
            Self::SoftwareCursorRequired => "software_cursor",
            Self::NoFullscreenCandidate => "no_window",
            Self::MultipleVisibleSurfaces => "other_surfaces",
            Self::Subsurfaces => "subsurfaces",
            Self::LayerSurfaceVisible => "layer_surface",
            Self::GlassEffectActive => "glass",
            Self::FractionalOpacity => "opacity",
            Self::RoundedClip => "rounded",
            Self::ClipRectCuts => "clipped",
            Self::NonAxisAlignedTransform => "transform",
            Self::BoundsMismatch => "size",
            Self::NonOpaqueBuffer => "alpha",
            Self::NoBufferAttached => "no_buffer",
            Self::ColorSpaceMismatch => "color",
            Self::AtomicTestRejected => "kms_test",
            Self::NotADmabuf => "shm",
            Self::FramebufferRefused => "framebuffer",
            Self::VideoCoding => "video_coding",
            Self::TurnedBuffer => "turned_buffer",
            Self::OutputRotated => "rotated",
            Self::RampInHdr => "ramp_in_hdr",
        }
    }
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
    pub fn uses_hardware_cursor(&self) -> bool {
        matches!(self.cursor, CursorPlanePlan::HardwarePlane { .. })
    }

    #[must_use]
    pub fn overlay_count(&self) -> usize {
        self.overlays.len()
    }
}

pub(crate) fn plan_cursor_plane(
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
        && !caps.rotated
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

/// What keeps the window from being the only thing on the output, for the health log.
fn why_not_alone(foreground: &[&ResolvedNode]) -> ScanoutDemotionReason {
    let window = |n: &ResolvedNode| match n.kind {
        SceneNodeKind::SurfaceInstance { window, .. } => window,
        _ => None,
    };
    let first = window(foreground[0]);
    if first.is_some() && foreground.iter().all(|n| window(n) == first) {
        ScanoutDemotionReason::Subsurfaces
    } else if foreground
        .iter()
        .any(|n| matches!(n.kind, SceneNodeKind::LayerSurface { .. }))
    {
        ScanoutDemotionReason::LayerSurfaceVisible
    } else {
        ScanoutDemotionReason::MultipleVisibleSurfaces
    }
}

pub(crate) fn analyze_direct_scanout(
    paint_list: &[ResolvedNode],
    output_rect: Rect,
    caps: &KmsCapabilities,
    cursor_plan: CursorPlanePlan,
) -> Result<(SurfaceId, BufferHandle, Rect, Rect), ScanoutDemotionReason> {
    if caps.rotated {
        return Err(ScanoutDemotionReason::OutputRotated);
    }
    // The last pass of a drawing applies it.
    if caps.sdr_ramp.is_some() {
        return Err(ScanoutDemotionReason::RampInHdr);
    }
    if !caps.direct_scanout_enabled {
        return Err(ScanoutDemotionReason::DisabledByConfig);
    }
    if !caps.atomic {
        return Err(ScanoutDemotionReason::NonAtomicDevice);
    }
    if caps.apps_are_drawn {
        return Err(ScanoutDemotionReason::AppsAreDrawn);
    }
    if matches!(cursor_plan, CursorPlanePlan::SoftwareComposite { .. }) {
        return Err(ScanoutDemotionReason::SoftwareCursorRequired);
    }

    // Ignore what lies under the topmost surface and is no surface itself: background solids, and
    // what the shadow or blur of a window on the next output puts there.
    let last_surface = paint_list
        .iter()
        .rposition(|n| n.surface_id().is_some() && node_visible_on_output(n, output_rect));
    let mut foreground: Vec<&ResolvedNode> = paint_list
        .iter()
        .enumerate()
        .filter(|(_, n)| node_visible_on_output(n, output_rect))
        .filter(|(i, n)| match n.kind {
            SceneNodeKind::SolidRect { .. }
            | SceneNodeKind::WindowShadow { .. }
            | SceneNodeKind::BackdropBlur { .. } => last_surface.is_some_and(|last| *i > last),
            _ => true,
        })
        .map(|(_, n)| n)
        .collect();

    // Nor does what an opaque surface over all of the output hides: a window under its own video.
    if foreground.len() > 1 {
        let inv_scale = 1.0 / caps.scale.clamp(0.25, 8.0);
        let hides_all = |n: &&ResolvedNode| {
            opaque_occluder_rect(n, output_rect, inv_scale)
                .is_some_and(|r| rect_covers(r, output_rect))
        };
        let top = foreground.iter().rposition(hides_all).unwrap_or(0);
        foreground.drain(..top);
    }

    if foreground.is_empty() {
        return Err(ScanoutDemotionReason::NoFullscreenCandidate);
    }
    if foreground.len() != 1 {
        return Err(why_not_alone(&foreground));
    }
    let candidate = foreground[0];
    if candidate.glass.is_some() || candidate.fill_key.is_some() {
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
    if buffer.turn != OutputTransform::Normal {
        return Err(ScanoutDemotionReason::TurnedBuffer);
    }
    if !candidate.opaque {
        return Err(ScanoutDemotionReason::NonOpaqueBuffer);
    }
    // A buffer with alpha whose client promises that all of it is opaque (Chrome, mpv): the
    // framebuffer gets the format without alpha, so nothing shows through if that is wrong.
    let buffer = BufferHandle {
        opaque: true,
        ..buffer
    };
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

/// Promote up to `caps.overlay_planes_available` topmost opaque, untransformed, non-rounded,
/// color-space-compatible `SurfaceInstance` nodes onto dedicated KMS hardware overlay planes.
///
/// Only promotes nodes that have NO visible unculled node intersecting them above in paint order
/// (so glass/HUD/floating overlays above a window are never drawn underneath it) and ensures
/// promoted overlay planes do not overlap one another. A pointer that is drawn is above all.
pub(crate) fn plan_overlay_planes(
    paint_list: &[ResolvedNode],
    culled: &[bool],
    output_rect: Rect,
    caps: &KmsCapabilities,
    cursor_plan: CursorPlanePlan,
) -> (Vec<OverlayPlanePlan>, HashSet<usize>) {
    if !caps.atomic
        || caps.apps_are_drawn
        || caps.rotated
        || caps.sdr_ramp.is_some()
        || caps.overlay_planes_available == 0
    {
        return (Vec::new(), HashSet::new());
    }
    let scale = caps.scale.clamp(0.25, 8.0);
    let mut promoted = Vec::new();
    let mut promoted_indices = HashSet::new();
    let mut above_bounds: Vec<Rect> = Vec::new();
    if let CursorPlanePlan::SoftwareComposite {
        logical_x,
        logical_y,
        width,
        height,
        ..
    } = cursor_plan
    {
        let (width, height) = (width as f32 / scale, height as f32 / scale);
        above_bounds.push(Rect::new(logical_x, logical_y, width, height));
    }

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
            && buffer.turn == OutputTransform::Normal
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

/// Whether `node` is a part of a window that lies below the window's own surface.
fn is_below_parent(scene: &SceneGraph, node: &ResolvedNode) -> bool {
    matches!(
        node.kind,
        SceneNodeKind::SurfaceInstance { .. } | SceneNodeKind::CrossfadeSurface { .. }
    ) && scene.get(node.id).is_some_and(|n| n.below_parent)
}

/// The place in `paint_list` of the surface that `paint_list[idx]` lies below as a part of it, when
/// one clip cuts both: then that one's group draws it.
pub(super) fn clipped_with(
    scene: &SceneGraph,
    paint_list: &[ResolvedNode],
    idx: usize,
) -> Option<usize> {
    if !is_below_parent(scene, &paint_list[idx]) {
        return None;
    }
    let parent = scene.get(paint_list[idx].id)?.parent?;
    let above = paint_list[idx..].iter().position(|n| n.id == parent)?;
    let parent = &paint_list[idx + above];
    (parent.needs_offscreen_clip && parent.clip.is_some()).then_some(idx + above)
}

/// Pull matching subsurface `SurfaceInstance` nodes into an `OffscreenGroup` pass so they render
/// into the shared offscreen FBO and clip once through the parent's $C^2$ squircle clip. The
/// parent's own `op` goes between those below it and those above.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_subsurface_group_ops(
    scene: &SceneGraph,
    parent_surface: SurfaceId,
    paint_list: &[ResolvedNode],
    parent_idx: usize,
    op: DrawOp,
    culled: &[bool],
    overlay_node_indices: &HashSet<usize>,
    consumed_by_group: &mut HashSet<usize>,
    unique_sources: &mut BTreeMap<SurfaceId, ()>,
    group_ops: &mut Vec<DrawOp>,
) {
    let mut sub_ids = poise_scene::SurfaceSet::default();
    collect_descendant_subsurfaces(scene, parent_surface, &mut sub_ids);
    if sub_ids.is_empty() {
        group_ops.push(op);
        return;
    }
    let mut own = Some(op);
    for (idx, sub_node) in paint_list.iter().enumerate() {
        if idx == parent_idx {
            group_ops.extend(own.take());
            continue;
        }
        if idx < parent_idx && !is_below_parent(scene, sub_node) {
            continue;
        }
        if culled[idx] || overlay_node_indices.contains(&idx) || consumed_by_group.contains(&idx) {
            continue;
        }
        if let SceneNodeKind::CrossfadeSurface {
            surface,
            ref params,
            ..
        } = sub_node.kind
            && sub_ids.contains(&surface)
        {
            consumed_by_group.insert(idx);
            unique_sources.insert(surface, ());
            group_ops.push(crossfade_op(
                sub_node,
                surface,
                params,
                sub_node.opacity,
                None,
            ));
        } else if let SceneNodeKind::SurfaceInstance { surface, .. } = sub_node.kind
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
                rounded: None,
                fill_key: sub_node.fill_key,
                srgb_blend: true,
                is_clone: false,
                mipmapped: drawn_small(sub_node, buffer),
                color_description: sub_node.color_description.clone(),
                rendering_intent: sub_node.rendering_intent,
            });
        }
    }
}
