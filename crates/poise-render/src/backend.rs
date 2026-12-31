//! What a renderer does for Poise, which one is chosen, and the numbers it gives for a frame.

use poise_math::{ColorDescription, Rect};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::graph::{PassKind, RenderGraph};
use crate::png::RgbaFrame;

/// User/CLI preference for selecting Poise's GPU renderer backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RendererPreference {
    /// Automatically choose the best available renderer (prefers hardware Vulkan 1.3 when HDR
    /// is active or Vulkan hardware is available, falling back seamlessly to GLES3).
    #[default]
    Auto,
    /// Force the Stage 1 GLES3 linear-`F16` renderer.
    Gles,
    /// Prefer the Stage 2 Vulkan 1.3 linear-`F16`/HDR renderer (falling back to GLES3 if Vulkan
    /// cannot be initialized).
    Vulkan,
}

impl RendererPreference {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "gles" | "gles3" | "gl" => Some(Self::Gles),
            "vulkan" | "vk" => Some(Self::Vulkan),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gles => "gles",
            Self::Vulkan => "vulkan",
        }
    }
}

/// Concrete renderer backend active at runtime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActiveRendererKind {
    #[default]
    Recording,
    Gles,
    Vulkan,
}

impl ActiveRendererKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Gles => "gles",
            Self::Vulkan => "vulkan",
        }
    }
}

/// High-precision floating-point RGBA frame produced by linear/HDR render passes.
///
/// Channel semantics depend on `color_description`:
/// - For `TransferFunction::St2084Pq`: `[0, 1]` PQ-encoded BT.2020 code values (`1.0 = 10000 nits`).
/// - For `TransferFunction::Hlg`: `[0, 1]` HLG-encoded BT.2020 code values.
/// - For `TransferFunction::ExtendedLinear`: scene-referred linear light (may exceed `1.0` or be `< 0.0`).
/// - For `TransferFunction::Srgb` / `Gamma22`: `[0, 1]` SDR electrical code values.
#[derive(Debug, Clone, PartialEq)]
pub struct HdrFrame {
    pub width: u32,
    pub height: u32,
    pub rgba_f32: Vec<f32>,
    pub color_description: ColorDescription,
}

impl HdrFrame {
    pub fn from_f32(
        width: u32,
        height: u32,
        rgba_f32: Vec<f32>,
        color_description: ColorDescription,
    ) -> Result<Self, RenderError> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if rgba_f32.len() != expected {
            return Err(RenderError::Backend(format!(
                "HDR frame buffer length {} != expected {} ({}x{}x4)",
                rgba_f32.len(),
                expected,
                width,
                height
            )));
        }
        Ok(Self {
            width,
            height,
            rgba_f32,
            color_description,
        })
    }

    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        let idx = ((y * self.width + x) * 4) as usize;
        [
            self.rgba_f32[idx],
            self.rgba_f32[idx + 1],
            self.rgba_f32[idx + 2],
            self.rgba_f32[idx + 3],
        ]
    }

    /// Quantize `[0, 1]` encoded channels to an 8-bit `RgbaFrame`.
    #[must_use]
    pub fn to_rgba8(&self) -> RgbaFrame {
        let mut bytes = Vec::with_capacity(self.rgba_f32.len());
        for &c in &self.rgba_f32 {
            bytes.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
        RgbaFrame::from_rgba(self.width, self.height, bytes)
            .expect("HDR frame dimensions match RGBA8 buffer")
    }

    /// Pack `[0, 1]` encoded RGB channels into 10-bit-per-channel `A2B10G10R10` (`u32`) words
    /// (`R` in bits `0..10`, `G` in `10..20`, `B` in `20..30`, `A` in `30..32`), suitable for
    /// 10-bit HDR10 KMS scanout (`DRM_FORMAT_ABGR2101010` / `XBGR2101010`).
    #[must_use]
    pub fn pack_abgr2101010(&self) -> Vec<u32> {
        let count = (self.width as usize).saturating_mul(self.height as usize);
        let mut out = Vec::with_capacity(count);
        for px in self.rgba_f32.chunks_exact(4) {
            let r = (px[0].clamp(0.0, 1.0) * 1023.0).round() as u32;
            let g = (px[1].clamp(0.0, 1.0) * 1023.0).round() as u32;
            let b = (px[2].clamp(0.0, 1.0) * 1023.0).round() as u32;
            let a = (px[3].clamp(0.0, 1.0) * 3.0).round() as u32;
            out.push((r & 0x3FF) | ((g & 0x3FF) << 10) | ((b & 0x3FF) << 20) | ((a & 0x3) << 30));
        }
        out
    }
}

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("render backend error: {0}")]
    Backend(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameStats {
    pub pass_count: usize,
    pub draw_op_count: usize,
    pub direct_scanout: bool,
    pub hardware_cursor_plane: bool,
    pub mipmap_passes: usize,
    /// Mipmap pyramids built (not reused) in this frame.
    pub mipmap_builds: usize,
    /// Where something is drawn that still needs its small copy (`copies.rs`): the next frame has
    /// to draw it again.
    pub copies_wait_at: Vec<Rect>,
    pub offscreen_group_passes: usize,
    pub liquid_glass_passes: usize,
    pub blur_passes: usize,
    pub unique_surface_sources: usize,
    /// Number of scene nodes skipped before GPU submission via front-to-back opaque occlusion culling.
    pub culled_nodes: usize,
    /// Number of surfaces offloaded to dedicated KMS hardware overlay planes.
    pub overlay_planes: usize,
    /// True when partial-damage `GL_SCISSOR_TEST` restricted rendering to damaged regions.
    pub partial_damage_active: bool,
    /// Damage slices drawn grown by a blur's reach, with the pixels around them put back.
    pub blur_band_slices: usize,
    /// Pixels that were not drawn, as something opaque covers them: of each thing that lies there.
    pub hidden_pixels: u64,
    /// Number of GPU draw calls emitted for text runs (batched: 1 per text run).
    pub text_draw_calls: usize,
    /// Visible surfaces drawn as a placeholder because their buffer had no uploaded texture.
    pub missing_textures: usize,
    /// Buffers whose client was still drawing into them: the GPU waits for that before it draws.
    pub unfinished_buffers: Vec<u64>,
    /// True when the output frame was rendered in HDR / wide-gamut mode.
    pub hdr_active: bool,
    /// Which renderer executed this frame.
    pub renderer_kind: ActiveRendererKind,
    /// Where the frame's CPU time went, for the slow frame log.
    pub cpu: FrameCpuTimes,
}

/// CPU time of one frame's steps. GL work is queued, so a long step is one that waited: on a
/// shader compile, a texture allocation, or the driver holding the thread until the GPU catches
/// up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameCpuTimes {
    /// Making the context current and binding the target.
    pub start: std::time::Duration,
    /// Programs, the output's targets and the frost targets, made or reused.
    pub setup: std::time::Duration,
    /// Mipmap pyramids and offscreen groups.
    pub prepasses: std::time::Duration,
    /// The scene's passes into the scene target.
    pub passes: std::time::Duration,
    /// The scene target to the output, with colour transform and dither.
    pub present: std::time::Duration,
    /// Ending the frame: the flush and its fence.
    pub finish: std::time::Duration,
}

/// Two-stage RenderBackend trait (Noop/Recording for Tier 2, GLES3 for Stage 1, Vulkan for Stage 2).
pub trait RenderBackend {
    fn execute(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError>;
}

/// Deterministic noop/recording backend for Tier 2 render-graph verification without a GPU.
#[derive(Debug)]
pub struct RecordingBackend {
    pub history: Vec<RenderGraph>,
    pub stats_history: Vec<FrameStats>,
    /// Most graphs kept in `history`, oldest dropped first; `stats_history` keeps at least the
    /// last frame. `usize::MAX` keeps every frame, which tests read.
    history_limit: usize,
}

impl Default for RecordingBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingBackend {
    /// Keeps every frame's graph and stats, for tests that read them back.
    #[must_use]
    pub fn new() -> Self {
        Self::with_history_limit(usize::MAX)
    }

    /// Keeps only the last `limit` graphs and stats (stats at least the last one), so a long
    /// session does not grow without bound. With 0, frames are not cloned at all.
    #[must_use]
    pub fn with_history_limit(limit: usize) -> Self {
        Self {
            history: Vec::new(),
            stats_history: Vec::new(),
            history_limit: limit,
        }
    }

    #[must_use]
    pub fn last_stats(&self) -> Option<&FrameStats> {
        self.stats_history.last()
    }
}

impl RenderBackend for RecordingBackend {
    fn execute(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        let mut stats = FrameStats {
            pass_count: graph.passes.len(),
            direct_scanout: graph.direct_scanout,
            hardware_cursor_plane: graph.kms_plan.uses_hardware_cursor(),
            unique_surface_sources: graph.unique_surface_sources,
            culled_nodes: graph.culled_nodes,
            overlay_planes: graph.kms_plan.overlays.len(),
            hdr_active: graph.output_color.is_hdr(),
            renderer_kind: ActiveRendererKind::Recording,
            ..FrameStats::default()
        };

        for pass in &graph.passes {
            match &pass.kind {
                PassKind::DirectScanout { .. } => stats.direct_scanout = true,
                PassKind::MipmapDownscale { .. } => {
                    stats.mipmap_passes += 1;
                }
                PassKind::OffscreenGroup { .. } => stats.offscreen_group_passes += 1,
                PassKind::BackdropBlur { .. } => stats.blur_passes += 1,
                PassKind::LiquidGlass { .. } => stats.liquid_glass_passes += 1,
                PassKind::MainComposite { ops } => stats.draw_op_count += ops.len(),
            }
        }

        if self.history_limit > 0 {
            if self.history.len() >= self.history_limit {
                self.history.remove(0);
            }
            self.history.push(graph.clone());
        }
        if self.stats_history.len() >= self.history_limit.max(1) {
            self.stats_history.remove(0);
        }
        self.stats_history.push(stats.clone());
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use poise_math::{Rect, Squircle};
    use poise_scene::{
        BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState,
    };
    use poise_wm::LayerEffects;

    use super::*;

    #[test]
    fn bounded_recording_backend_keeps_only_recent_frames() {
        let output = Rect::new(0.0, 0.0, 640.0, 480.0);
        let scene = SceneGraph::new();
        let graph = RenderGraph::compile(&scene, output, vec![output]);

        let mut none = RecordingBackend::with_history_limit(0);
        let mut two = RecordingBackend::with_history_limit(2);
        for _ in 0..10 {
            none.execute(&graph).unwrap();
            two.execute(&graph).unwrap();
        }
        assert!(none.history.is_empty());
        assert_eq!(none.stats_history.len(), 1);
        assert!(none.last_stats().is_some());
        assert_eq!(two.history.len(), 2);
        assert_eq!(two.stats_history.len(), 2);
    }

    #[test]
    fn direct_scanout_promotes_fullscreen_opaque_and_demotes_when_obstructed() {
        let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 1,
                width: 1920,
                height: 1080,
                opaque: true,
                generation: 1,
                turn: poise_types::OutputTransform::Normal,
            }),
            vec![],
        );
        let win_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );

        let mut backend = RecordingBackend::new();
        let g1 = RenderGraph::compile(&scene, output, vec![output]);
        let s1 = backend.execute(&g1).unwrap();
        assert!(s1.direct_scanout);
        assert_eq!(s1.pass_count, 1);

        // Adding a rounded clip demotes direct scanout to composition.
        scene.get_mut(win_node).unwrap().clip = Some(Squircle::smooth(12.0));
        let g2 = RenderGraph::compile(&scene, output, vec![output]);
        let s2 = backend.execute(&g2).unwrap();
        assert!(!s2.direct_scanout);
        scene.get_mut(win_node).unwrap().clip = None;

        // Adding a posture glass layer surface demotes direct scanout and emits LiquidGlass pass.
        let mut fx = LayerEffects::default();
        fx.apply_directives("liquid_glass enable; liquid_glass_frost_radius 20")
            .unwrap();
        scene.layer_effects.insert("posture-osd".to_string(), fx);
        let osd_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            osd_surf,
            Some(BufferHandle {
                id: 2,
                width: 300,
                height: 80,
                opaque: false,
                generation: 1,
                turn: poise_types::OutputTransform::Normal,
            }),
            vec![],
        );
        scene.surfaces.set_effect_shape(
            osd_surf,
            SurfaceEffectShapeState::Explicit(vec![EffectShape {
                rect: Rect::new(10.0, 10.0, 280.0, 60.0),
                radii: [16.0; 4],
                feather: 4.0,
            }]),
        );
        scene.surfaces.set_alpha_multiplier(osd_surf, 0.5);
        scene.add_node(
            scene.root,
            SceneNodeKind::LayerSurface {
                surface: osd_surf,
                namespace: "posture-osd".to_string(),
            },
            Rect::new(810.0, 900.0, 300.0, 80.0),
        );

        let g3 = RenderGraph::compile(&scene, output, vec![Rect::new(820.0, 910.0, 50.0, 50.0)]);
        let s3 = backend.execute(&g3).unwrap();
        assert!(!s3.direct_scanout);
        assert_eq!(s3.liquid_glass_passes, 1);
        // Damage under the shape grows by as far as the material reads: 1.5 * (30 + 1.5 * 10 + 2 * 20).
        let reached = Rect::new(820.0, 910.0, 50.0, 50.0)
            .expand(127.5)
            .intersection(output)
            .unwrap();
        assert!(
            g3.expanded_damage.iter().any(|r| r.approx_eq(reached, 0.5)),
            "{:?}",
            g3.expanded_damage
        );

        // Setting explicit empty shapes + alpha 0 lets direct scanout promote again!
        scene
            .surfaces
            .set_effect_shape(osd_surf, SurfaceEffectShapeState::Explicit(vec![]));
        scene.surfaces.set_alpha_multiplier(osd_surf, 0.0);
        let g4 = RenderGraph::compile(&scene, output, vec![output]);
        let s4 = backend.execute(&g4).unwrap();
        assert!(s4.direct_scanout);
    }

    #[test]
    fn multiple_clones_deduplicate_mipmap_prepass() {
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 77,
                width: 1280,
                height: 720,
                opaque: true,
                generation: 1,
                turn: poise_types::OutputTransform::Normal,
            }),
            vec![],
        );
        for i in 0..3 {
            scene.add_clone(
                scene.root,
                surf,
                None,
                Rect::new(i as f32 * 300.0, 50.0, 260.0, 160.0),
                true,
            );
        }

        let mut backend = RecordingBackend::new();
        let g = RenderGraph::compile(&scene, output, vec![output]);
        let stats = backend.execute(&g).unwrap();
        assert_eq!(stats.unique_surface_sources, 1);
        assert_eq!(stats.mipmap_passes, 1, "3 clones must share 1 mipmap pass");
        assert_eq!(stats.draw_op_count, 3);
    }

    #[test]
    fn kms_scanout_planner_handles_hw_cursor_fractional_scale_and_session_lock() {
        use poise_math::Point;

        use crate::graph::{
            CursorDescriptor, CursorPlanePlan, KmsCapabilities, PrimaryPlanePlan,
            ScanoutDemotionReason,
        };

        // 2880x1800 @ 1.5x fractional scale => 1920x1200 logical rect placed at x = 1920.
        let output = Rect::new(1920.0, 0.0, 1920.0, 1200.0);
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 99,
                width: 2880,
                height: 1800,
                opaque: true,
                generation: 1,
                turn: poise_types::OutputTransform::Normal,
            }),
            vec![],
        );
        scene
            .surfaces
            .set_viewport(surf, None, Some((1920.0, 1200.0)));
        scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );

        let caps = KmsCapabilities {
            atomic: true,
            direct_scanout_enabled: true,
            hardware_cursor_enabled: true,
            cursor_max_size: (64, 64),
            scale: 1.5,
            session_locked: false,
            output_color: ColorDescription::srgb(),
            ..KmsCapabilities::default()
        };
        let cursor = CursorDescriptor {
            position: Point::new(2020.0, 100.0),
            hotspot: Point::new(4.0, 4.0),
            surface: None,
            buffer: None,
            size: (64, 64),
            visible: true,
        };

        let mut backend = RecordingBackend::new();
        let g_hw = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            caps.clone(),
            Some(cursor),
        );
        let s_hw = backend.execute(&g_hw).unwrap();
        assert!(
            s_hw.direct_scanout,
            "hardware cursor plane must preserve primary Direct Scanout"
        );
        assert!(s_hw.hardware_cursor_plane);
        match &g_hw.kms_plan.primary {
            PrimaryPlanePlan::DirectScanout { dst_rect, .. } => {
                assert!(dst_rect.approx_eq(Rect::new(0.0, 0.0, 2880.0, 1800.0), 0.5));
            }
            other => panic!("expected DirectScanout, got {other:?}"),
        }
        match g_hw.kms_plan.cursor {
            CursorPlanePlan::HardwarePlane { dst_x, dst_y, .. } => {
                // (2020 - 4 - 1920) * 1.5 = 96 * 1.5 = 144; (100 - 4) * 1.5 = 144
                assert_eq!((dst_x, dst_y), (144, 144));
            }
            other => panic!("expected HardwarePlane cursor, got {other:?}"),
        }

        // Oversized cursor (> 64x64) falls back to SoftwareComposite and demotes Direct Scanout.
        let huge_cursor = CursorDescriptor {
            size: (128, 128),
            ..cursor
        };
        let g_sw = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            caps.clone(),
            Some(huge_cursor),
        );
        let s_sw = backend.execute(&g_sw).unwrap();
        assert!(!s_sw.direct_scanout);
        assert!(!s_sw.hardware_cursor_plane);
        assert_eq!(
            g_sw.kms_plan.primary,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::SoftwareCursorRequired
            }
        );

        // Session lock unconditionally blocks direct scanout of regular client surfaces.
        let locked_caps = KmsCapabilities {
            session_locked: true,
            ..caps.clone()
        };
        let g_locked = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            locked_caps,
            Some(cursor),
        );
        assert!(!g_locked.direct_scanout);
        assert_eq!(
            g_locked.kms_plan.primary,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::SessionLocked
            }
        );
    }

    #[test]
    fn window_effects_leave_fullscreen_to_direct_scanout() {
        use poise_look_edge::{EdgeStyle, ReconcilerConfig};
        use poise_testkit::LookRig;
        use poise_wm::{WindowBlur, WmCommand, WmState};

        let left = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let right = Rect::new(1920.0, 0.0, 1920.0, 1080.0);
        let mut wm = WmState::new();
        wm.set_gaps(4.0, 0.0);
        let (left_id, _) = wm.add_output("DP-1", left, 1.0);
        let (right_id, _) = wm.add_output("DP-2", right, 1.0);
        wm.focused_output = Some(right_id);
        let (neighbour, _) = wm.open_window("neighbour", "foot");
        // A tile casts no shadow by itself.
        wm.run_commands("shadows enable");
        wm.focused_output = Some(left_id);
        let (video, _) = wm.open_window("video", "mpv");
        wm.apply(WmCommand::FocusWindow(video));
        for cmd in poise_wm::parse_sway_commands("fullscreen enable").unwrap() {
            wm.apply(cmd);
        }
        assert!(wm.window_rect(neighbour).unwrap().x >= right.x);
        assert!(wm.window_rect(video).unwrap().approx_eq(left, 0.5));

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            blur: WindowBlur {
                enabled: true,
                ..WindowBlur::default()
            },
            edge: EdgeStyle {
                shadows: true,
                ..EdgeStyle::default()
            },
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);
        for (win, opaque) in [(neighbour, false), (video, true)] {
            scene.surfaces.commit_buffer(
                reconciler.surface_for_window(win).unwrap(),
                Some(BufferHandle {
                    id: win.0,
                    width: 1920,
                    height: 1080,
                    opaque,
                    generation: 1,
                    turn: poise_types::OutputTransform::Normal,
                }),
                vec![],
            );
        }

        let shadow_reaches_left = scene.collect_paint_order().iter().any(|n| {
            matches!(n.kind, SceneNodeKind::WindowShadow { .. }) && n.world_bounds.intersects(left)
        });
        assert!(
            shadow_reaches_left,
            "the test needs a shadow across the edge"
        );
        assert!(RenderGraph::compile(&scene, left, vec![left]).direct_scanout);
        assert!(!RenderGraph::compile(&scene, right, vec![right]).direct_scanout);
    }

    #[test]
    fn direct_scanout_demotes_undersized_and_crops_oversized_fullscreen_surface() {
        use crate::graph::{PrimaryPlanePlan, ScanoutDemotionReason};

        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(poise_wm::WindowId(1)),
                use_frozen_snapshot: false,
            },
            output,
        );

        // Smaller buffer must not stretch to the CRTC via direct scanout.
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 1,
                width: 800,
                height: 600,
                opaque: true,
                generation: 1,
                turn: poise_types::OutputTransform::Normal,
            }),
            vec![],
        );
        let small = RenderGraph::compile(&scene, output, vec![output]);
        assert!(!small.direct_scanout);
        assert_eq!(
            small.kms_plan.primary,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::BoundsMismatch,
            }
        );

        // Oversized buffer promotes with src_rect cropped to 1280x720.
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 2,
                width: 1600,
                height: 900,
                opaque: true,
                generation: 2,
                turn: poise_types::OutputTransform::Normal,
            }),
            vec![],
        );
        let large = RenderGraph::compile(&scene, output, vec![output]);
        assert!(large.direct_scanout);
        match large.kms_plan.primary {
            PrimaryPlanePlan::DirectScanout { src_rect, .. } => {
                assert_eq!(src_rect, Rect::new(0.0, 0.0, 1280.0, 720.0));
            }
            other => panic!("expected DirectScanout, got {other:?}"),
        }

        // Its plane would show it as it is stored.
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 3,
                width: 1280,
                height: 720,
                opaque: true,
                generation: 3,
                turn: poise_types::OutputTransform::Rotate90,
            }),
            vec![],
        );
        let turned = RenderGraph::compile(&scene, output, vec![output]);
        assert_eq!(
            turned.kms_plan.primary,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::TurnedBuffer,
            }
        );
    }

    #[test]
    fn per_window_effects_preserve_fullscreen_direct_scanout_and_glass_tab_strip_compiles() {
        use poise_look_edge::{EdgeStyle, ReconcilerConfig};
        use poise_testkit::LookRig;
        use poise_wm::{LayoutMode, WindowBlur, WmCommand, WmState};

        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut wm = WmState::new();
        wm.set_gaps(4.0, 0.0);
        wm.add_output("DP-1", output, 1.0);
        let (w1, _) = wm.open_window("Video", "mpv");
        let (w2, _) = wm.open_window("Docs", "firefox");

        // Explicitly enable blur & shadows per window on mpv, then fullscreen it: direct scanout
        // must still succeed.
        let (_, res) =
            wm.run_commands(r#"[app_id="mpv"] blur enable, shadows enable, fullscreen enable"#);
        assert!(res.iter().all(Result::is_ok));

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            blur: WindowBlur {
                enabled: false,
                ..WindowBlur::default()
            },
            edge: EdgeStyle {
                shadows: true,
                ..EdgeStyle::default()
            },
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);
        for win in [w1, w2] {
            scene.surfaces.commit_buffer(
                reconciler.surface_for_window(win).unwrap(),
                Some(BufferHandle {
                    id: win.0,
                    width: 1280,
                    height: 720,
                    opaque: true,
                    generation: 1,
                    turn: poise_types::OutputTransform::Normal,
                }),
                vec![],
            );
        }
        assert!(
            RenderGraph::compile(&scene, output, vec![output]).direct_scanout,
            "per-window blur/shadow overrides must not block fullscreen direct scanout"
        );

        // Exit fullscreen, switch to tabbed mode with `tab-strip` glass material, and verify a
        // LiquidGlass render pass is compiled for the tab strip.
        let (_, res) = wm.run_commands(
            r#"[app_id="mpv"] fullscreen disable; layer_effects "tab-strip" "liquid_glass enable; liquid_glass_surface squircle; liquid_glass_frost_radius 14""#,
        );
        assert!(res.iter().all(Result::is_ok));
        wm.apply(WmCommand::SetLayout(LayoutMode::Tabbed));
        reconciler.reconcile(&wm, &mut scene, 16);

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        assert!(
            graph
                .passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::LiquidGlass { .. })),
            "expected LiquidGlass pass for frosted glass tab strip"
        );
    }
}
