//! Draws a frame into the screen's next buffer, with GLES or Vulkan.

use std::time::Instant;

use poise_math::LinearRgba;
use poise_render::gles::DEFAULT_CLEAR_LINEAR;
use poise_render::{CursorPlanePlan, RenderGraph};
use smithay::backend::renderer::Bind;
use smithay::utils::{Physical, Size, Transform};

use super::KmsOutputPresenter;
use super::cursor::software_pointer;
use super::mode::is_10bit;
use crate::nested::{collect_graph_buffers, ensure_graph_dmabufs_imported};
use crate::renderer::{ScreenFrame, ScreenRenderer, VulkanScene};
use crate::state::PoiseState;

impl KmsOutputPresenter {
    /// Lazily import graph DMA-BUFs, render `graph` into `dmabuf` with software cursor texture
    /// when needed, and retain sampled `RendererBuffer`s until the GLES finish fence signals.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_graph_into_swapchain(
        &mut self,
        state: &mut PoiseState,
        screen: &mut ScreenRenderer<'_>,
        dmabuf: &mut smithay::backend::allocator::dmabuf::Dmabuf,
        graph: &RenderGraph,
        physical_size: Size<i32, Physical>,
        buffer_age: u8,
    ) -> Result<Option<std::os::fd::OwnedFd>, String> {
        let (renderer, gles_backend) = match screen {
            ScreenRenderer::Gles { renderer, backend } => (&mut **renderer, &mut **backend),
            ScreenRenderer::Vulkan(scene) => {
                return self.render_graph_with_vulkan(state, scene, dmabuf, graph, buffer_age);
            }
        };
        let started = Instant::now();
        ensure_graph_dmabufs_imported(renderer, state, graph);
        let imported = Instant::now();
        self.frame_steps.import += imported - started;
        let sampled_buffers = collect_graph_buffers(graph, state);

        let cursor_started = Instant::now();
        let sw_cursor_tex = if matches!(
            graph.kms_plan.cursor,
            CursorPlanePlan::SoftwareComposite { .. }
        ) {
            self.ensure_software_cursor_texture(renderer, state)
        } else {
            None
        };
        self.frame_steps.cursor += cursor_started.elapsed();

        let mut target = renderer
            .bind(dmabuf)
            .map_err(|e| format!("gles bind swapchain dmabuf failed: {e}"))?;

        let clear_color = clear_color(state);

        // A new picture is decoded off this thread; this only uploads one that is ready.
        let wallpaper_started = Instant::now();
        let wallpaper = state.wallpaper.clone();
        gles_backend.ensure_wallpaper_in_background(
            renderer,
            wallpaper.as_ref(),
            state.wallpaper_output_sizes(),
        );
        self.frame_steps.wallpaper += wallpaper_started.elapsed();

        let is_10bit_target = is_10bit(self.swapchain_format.0);

        let (frame_stats, sync_point) = gles_backend
            .render_output_frame_with_options(
                renderer,
                &mut target,
                graph,
                &state.gles_textures,
                physical_size,
                self.scale,
                Transform::Normal,
                clear_color,
                sw_cursor_tex.as_ref(),
                buffer_age,
                is_10bit_target,
            )
            .map_err(|e| e.to_string())?;
        self.frame_steps.draw += imported.elapsed();
        self.frame_steps.gl = frame_stats.cpu;
        self.stats.missing_textures += frame_stats.missing_textures as u64;
        self.copies_wait_at = frame_stats.copies_wait_at;
        drop(target);

        // Export explicit GLES render finish fence and retain sampled client `RendererBuffer`s
        // until GPU sampling finishes (preventing premature syncobj release signaling).
        let render_fence = sync_point.export();
        self.last_render_fence = render_fence.as_ref().and_then(|f| f.try_clone().ok());
        if render_fence.is_some() {
            let _retained = state.retain_buffers_until_fence(sampled_buffers, &sync_point);
        } else {
            let _ = sync_point.wait();
            drop(sampled_buffers);
        }
        Ok(render_fence)
    }

    /// The same with Vulkan.
    fn render_graph_with_vulkan(
        &mut self,
        state: &mut PoiseState,
        scene: &mut VulkanScene,
        buffer: &smithay::backend::allocator::dmabuf::Dmabuf,
        graph: &RenderGraph,
        age: u8,
    ) -> Result<Option<std::os::fd::OwnedFd>, String> {
        let started = Instant::now();
        self.frame_steps.slowest_import = scene.import_and_time(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let imported = Instant::now();
        self.frame_steps.import += imported - started;

        if let CursorPlanePlan::SoftwareComposite { .. } = graph.kms_plan.cursor
            && let Some(pointer) = software_pointer(state)
        {
            let size = self
                .cursor_theme
                .target_size_for_scale(self.scale, self.cursor_size);
            scene.set_cursor(pointer.signature(size), || {
                let pictures = state.theme_pictures();
                let image = self.cursor_theme.load(pointer, size, pictures);
                (image.width, image.height, image.to_rgba8())
            });
        }
        let cursor_done = Instant::now();
        self.frame_steps.cursor += cursor_done - imported;
        scene.ensure_wallpaper(state, false);
        self.frame_steps.wallpaper += cursor_done.elapsed();

        let frame = ScreenFrame {
            buffer,
            age,
            clear: clear_color(state),
        };
        let (stats, done) = scene.draw_screen(graph, &frame)?;
        self.frame_steps.draw += imported.elapsed();
        self.stats.missing_textures += stats.missing_textures as u64;
        self.copies_wait_at = stats.copies_wait_at;
        self.unfinished_buffers = stats.unfinished_buffers;

        // The clients get their buffers back when Vulkan has read them. No fence means that it has.
        let fence = done.export();
        self.last_render_fence = fence.as_ref().and_then(|f| f.try_clone().ok());
        if fence.is_some() {
            let _retained = state.retain_buffers_until_fence(sampled, &done);
        }
        Ok(fence)
    }
}

/// What a screen shows where nothing is.
fn clear_color(state: &PoiseState) -> LinearRgba {
    if state.is_session_locked() && state.lock_hides_desktop() {
        LinearRgba::BLACK
    } else {
        DEFAULT_CLEAR_LINEAR
    }
}
