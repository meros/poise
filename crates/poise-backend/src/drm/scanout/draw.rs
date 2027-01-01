//! Draws a frame into the screen's next buffer, with whatever renderer draws.

use std::time::Instant;

use poise_buffer::Fence;
use poise_math::LinearRgba;
use poise_render::gles::DEFAULT_CLEAR_LINEAR;
use poise_render::{CursorPlanePlan, RenderGraph};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;

use super::{KmsOutputPresenter, copy_of};
use crate::nested::collect_graph_buffers;
use crate::renderer::{AnyScene, ScreenFrame};
use crate::state::PoiseState;

impl KmsOutputPresenter {
    /// Draws `graph` into `buffer`, one of the swapchain's, which was drawn `age` frames ago. Imports
    /// what it shows of the clients' buffers, and holds those until the GPU has read them.
    pub(super) fn render_graph_into_swapchain(
        &mut self,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        buffer: &poise_buffer::Dmabuf,
        graph: &RenderGraph,
        age: u8,
    ) -> Result<Option<Fence>, String> {
        let started = Instant::now();
        self.frame_steps.slowest_import = scene.import_and_time(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let imported = Instant::now();
        self.frame_steps.import += imported - started;

        if let CursorPlanePlan::SoftwareComposite { .. } = graph.kms_plan.cursor {
            self.give_themed_pointer(state, scene);
        }
        let cursor_done = Instant::now();
        self.frame_steps.cursor += cursor_done - imported;
        // A new picture is decoded off this thread; this only uploads one that is ready.
        scene.ensure_wallpaper(state, false);
        self.frame_steps.wallpaper += cursor_done.elapsed();

        let frame = ScreenFrame {
            buffer,
            age,
            clear: clear_color(state),
        };
        let (stats, done) = scene.draw_screen(graph, &frame)?;
        self.frame_steps.draw += imported.elapsed();
        self.frame_steps.gl = stats.cpu;
        self.stats.missing_textures += stats.missing_textures as u64;
        self.copies_wait_at = stats.copies_wait_at;
        self.unfinished_buffers = stats.unfinished_buffers;

        Ok(self.drawn_until(state, sampled, done))
    }

    /// The frame just drawn is ready when `done` signals. Until then the apps do not get the buffers
    /// in it back. Gives `done` for the screen.
    fn drawn_until(
        &mut self,
        state: &PoiseState,
        sampled: Vec<RendererBuffer>,
        done: Option<Fence>,
    ) -> Option<Fence> {
        self.last_render_fence = copy_of(done.as_ref());
        state.retain_buffers_until_fence(sampled, done.as_ref());
        done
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
