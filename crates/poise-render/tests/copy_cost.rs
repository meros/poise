#![cfg(feature = "vulkan")]
//! What it costs to make small copies again for each frame of a video. By hand only, on a GPU:
//! `cargo test --release -p poise-render --features gles,vulkan --test render copies_of_videos --
//! --ignored --nocapture`.

use std::time::{Duration, Instant};

use crate::support::buffer;
use buffer::buffer;
use poise_math::Rect;
use poise_render::{RenderGraph, VulkanDevicePreference, VulkanRenderBackend};
use poise_scene::{BufferHandle, NodeView, SceneGraph, SceneNodeKind, Transition};

/// Windows of 3840x2160 in small pictures on such a screen, of which some play a video.
#[test]
#[ignore = "measures"]
fn copies_of_videos() {
    let (w, h) = (3840, 2160);
    let output = Rect::new(0.0, 0.0, w as f32, h as f32);
    for playing in [0u64, 1, 2, 4, 8] {
        let mut gpu = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("a GPU");
        let mut scene = SceneGraph::new();
        let mut windows = Vec::new();
        for i in 0..8u64 {
            let kind = SceneNodeKind::Group {
                offscreen_required: false,
            };
            let group = scene.add_node(scene.root, kind, output);
            let view = NodeView {
                scale: 0.24,
                offset: poise_math::Point::new(
                    0.25 * w as f32 * (i % 4) as f32 - 1440.0,
                    0.3 * h as f32 * (i / 4) as f32 - 600.0,
                ),
                ..NodeView::REST
            };
            scene.move_view(group, view, output.center(), Transition::Jump, 0);
            let surface = scene.surfaces.create_surface();
            let kind = SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            };
            scene.add_node(group, kind, output);
            gpu.import_rgba8(10 + i, w, h, &vec![90; (w * h * 4) as usize], true)
                .expect("upload");
            scene
                .surfaces
                .commit_buffer(surface, Some(buffer(10 + i, w, h, true)), vec![]);
            windows.push(surface);
        }
        let mut cpu = Duration::ZERO;
        let mut start = Instant::now();
        let mut built = 0;
        const FRAMES: u32 = 120;
        for frame in 0..FRAMES + 10 {
            if frame == 10 {
                (cpu, start, built) = (Duration::ZERO, Instant::now(), 0);
            }
            for i in 0..playing {
                let picture = BufferHandle {
                    generation: u64::from(frame) + 2,
                    ..buffer(10 + i, w, h, true)
                };
                scene
                    .surfaces
                    .commit_buffer(windows[i as usize], Some(picture), vec![]);
            }
            let graph = RenderGraph::compile(&scene, output, vec![output]);
            let at = Instant::now();
            built += gpu.render_unread(&graph).expect("render").mipmap_builds;
            cpu += at.elapsed();
        }
        println!(
            "{playing} playing: {:.2} ms in the call, {:.2} ms a frame, {:.1} copies a frame",
            cpu.as_secs_f64() * 1e3 / f64::from(FRAMES),
            start.elapsed().as_secs_f64() * 1e3 / f64::from(FRAMES),
            built as f64 / f64::from(FRAMES),
        );
    }
}
