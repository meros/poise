//! The memory the Vulkan renderer uploads client pictures through: used again while uploads come,
//! and given back when they stop.

use std::time::{Duration, Instant};

use poise_math::{ColorDescription, Mat4, Rect, RenderingIntent};
use poise_render::{
    CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, RenderPass, VulkanDevicePreference,
    VulkanRenderBackend,
};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId};
use poise_types::{OutputTransform, SurfaceId};

const SIDE: u32 = 1024;
/// What one picture takes.
const PICTURE: u64 = SIDE as u64 * SIDE as u64 * 4;
/// Room for uniforms, vertices and small uploads.
const SMALL: u64 = 1 << 20;
const OUTPUT: Rect = Rect::new(0.0, 0.0, 64.0, 64.0);

struct Uploader {
    vk: VulkanRenderBackend,
    now: Instant,
}

impl Uploader {
    fn new() -> Self {
        let mut this = Self {
            vk: VulkanRenderBackend::new(VulkanDevicePreference::Software).expect("Lavapipe"),
            now: Instant::now(),
        };
        this.wait(Duration::ZERO);
        // The first frame also uploads the glyph atlas.
        this.upload(16, 50);
        this.draw(16, 50);
        this.vk.release_uploads().expect("release");
        this
    }

    fn wait(&mut self, time: Duration) {
        self.now += time;
        self.vk.set_fixed_time(Some(self.now));
    }

    fn upload(&mut self, side: u32, grey: u8) {
        let mut pixels = vec![grey; (side * side * 4) as usize];
        pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        self.vk
            .import_rgba8(1, side, side, &pixels, true)
            .expect("upload");
    }

    /// Draws the picture, which has to be `grey` all over.
    fn draw(&mut self, side: u32, grey: u8) {
        let mut graph = RenderGraph::compile(&SceneGraph::new(), OUTPUT, vec![OUTPUT]);
        graph.kms_plan.cursor = CursorPlanePlan::Hidden;
        graph.direct_scanout = false;
        graph.passes = vec![RenderPass {
            id: PassId(0),
            depends_on: vec![],
            kind: PassKind::MainComposite {
                ops: vec![DrawOp::Surface {
                    node_id: SceneNodeId(1),
                    surface: SurfaceId(1),
                    buffer: BufferHandle {
                        id: 1,
                        width: side,
                        height: side,
                        opaque: true,
                        generation: 1,
                        turn: OutputTransform::Normal,
                    },
                    src_rect: None,
                    local_rect: OUTPUT,
                    world_transform: Mat4::translation(0.0, 0.0, 0.0),
                    world_bounds: OUTPUT,
                    opacity: 1.0,
                    clip: None,
                    rounded: None,
                    fill_key: None,
                    srgb_blend: true,
                    is_clone: false,
                    mipmapped: false,
                    color_description: ColorDescription::srgb(),
                    rendering_intent: RenderingIntent::Perceptual,
                }],
            },
        }];
        let (_, frame) = self.vk.render_rgba(&graph).expect("render");
        let off = frame
            .data
            .chunks_exact(4)
            .filter(|p| p[..3].iter().any(|c| c.abs_diff(grey) > 1))
            .count();
        assert_eq!(off, 0, "pixels that are not {grey}");
    }

    fn held(&self) -> u64 {
        self.vk.gpu_memory().staging
    }
}

#[test]
fn a_client_that_draws_all_the_time_uses_the_same_memory() {
    let mut gpu = Uploader::new();
    for i in 0..20 {
        gpu.wait(Duration::from_millis(16));
        gpu.upload(SIDE, 20 + i * 10);
        gpu.draw(SIDE, 20 + i * 10);
        assert!(gpu.held() >= PICTURE, "it is kept for the next picture");
        assert!(gpu.held() <= PICTURE + SMALL, "{i}: {}", gpu.held());
    }
}

#[test]
fn small_uploads_do_not_keep_the_memory_of_a_large_one() {
    let mut gpu = Uploader::new();
    gpu.upload(SIDE, 80);
    gpu.draw(SIDE, 80);
    assert!(gpu.held() >= PICTURE);
    for _ in 0..8 {
        gpu.wait(Duration::from_millis(500));
        gpu.upload(16, 120);
        gpu.draw(16, 120);
    }
    assert!(gpu.held() <= SMALL, "{}", gpu.held());
}

#[test]
fn a_quiet_session_gives_it_back_without_a_frame() {
    let mut gpu = Uploader::new();
    gpu.upload(SIDE, 80);
    gpu.draw(SIDE, 80);
    assert!(gpu.held() >= PICTURE);
    gpu.vk.release_uploads().expect("release");
    assert!(gpu.held() <= SMALL, "{}", gpu.held());
    // And the next picture is right.
    gpu.upload(SIDE, 200);
    gpu.draw(SIDE, 200);
}

/// A window behind the lock goes on drawing. Its upload is submitted with the release, and all that
/// was freed waits for it: 352 MB stayed that way in a session until the lock's next frame.
#[test]
fn what_waits_for_a_hidden_windows_upload_is_freed_without_a_frame() {
    let mut gpu = Uploader::new();
    gpu.upload(SIDE, 80);
    gpu.draw(SIDE, 80);
    gpu.upload(SIDE, 90);
    gpu.vk.release_rebuildable();
    assert!(gpu.vk.retired_count() > 0);
    gpu.vk.trim(Duration::ZERO).expect("trim");
    let give_up = Instant::now() + Duration::from_secs(20);
    while gpu.vk.retired_count() > 0 || gpu.held() > SMALL {
        assert!(Instant::now() < give_up, "{}", gpu.vk.retired_count());
        std::thread::sleep(Duration::from_millis(20));
        gpu.vk.release_uploads().expect("release");
    }
    gpu.draw(SIDE, 90);
}

/// A window resized step by step gets a new picture of another size at each step. What the steps
/// freed may be kept for the next ones, but once the session is quiet all of it is given back.
#[test]
fn a_resize_leaves_no_memory_behind_once_quiet() {
    let mut gpu = Uploader::new();
    let before = gpu.vk.allocated_bytes();
    // Small enough to be kept: under 1 MB each. Growing and shrinking.
    for (step, side) in [96, 128, 160, 192, 224, 256, 224, 192, 160, 128]
        .into_iter()
        .enumerate()
    {
        gpu.wait(Duration::from_millis(25));
        let grey = 40 + step as u8 * 10;
        gpu.upload(side, grey);
        gpu.draw(side, grey);
    }
    // Back to the picture it had.
    gpu.upload(16, 50);
    gpu.draw(16, 50);
    let give_up = Instant::now() + Duration::from_secs(20);
    loop {
        gpu.vk.release_uploads().expect("release");
        if gpu.vk.retired_count() == 0 {
            break;
        }
        assert!(Instant::now() < give_up, "{}", gpu.vk.retired_count());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        gpu.vk.allocated_bytes(),
        before,
        "all the steps freed is given back"
    );
    assert!(gpu.held() <= SMALL, "{}", gpu.held());
}
