#![cfg(feature = "gles")]
//! What landing G frees must not come back at a bad moment (docs/history/efficiency.md, landing G):
//! mipmap pyramids over the byte budget are not built again every frame while two outputs draw
//! them, and blur targets made again after an idle spell cost no missed frame.

#[path = "support/buffer.rs"]
mod buffer;
#[path = "support/render_node.rs"]
mod render_node;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use buffer::buffer;
use poise_math::Rect;
use poise_render::copies::PIXELS_PER_FRAME;
use poise_render::gles::OffscreenGlesRenderer;
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{NodeView, SceneGraph, SceneNodeKind, Transition};
use poise_wm::WindowBlur;
use render_node::render_node;

/// The laptop's panel and an external screen to its right, in logical pixels at scale 1.
const LAPTOP: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 2880.0,
    h: 1800.0,
};
const EXTERNAL: Rect = Rect {
    x: 2880.0,
    y: 0.0,
    w: 2560.0,
    h: 1440.0,
};

fn wallpaper(scene: &mut SceneGraph, id: u64, output: Rect) {
    let wall = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        wall,
        Some(buffer(id, output.w as u32, output.h as u32, true)),
        vec![],
    );
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        output,
    );
    scene.get_mut(node).unwrap().z_index = -500;
}

/// An overview on both outputs: every window, drawn at a third of its size from its mipmap
/// pyramid. Six full-screen windows on the laptop and three on the external screen hold about
/// 110 MB of pyramids, well over the 64 MiB budget.
fn overview(gpu: &mut OffscreenGlesRenderer) -> SceneGraph {
    let mut scene = SceneGraph::new();
    wallpaper(&mut scene, 1, LAPTOP);
    wallpaper(&mut scene, 2, EXTERNAL);
    gpu.import_rgba(1, 2880, 1800, &vec![90; 2880 * 1800 * 4])
        .expect("upload");
    gpu.import_rgba(2, 2560, 1440, &vec![90; 2560 * 1440 * 4])
        .expect("upload");
    let windows = (0..6)
        .map(|i| (LAPTOP, i, 2880u32, 1800u32))
        .chain((0..3).map(|i| (EXTERNAL, i, 2560, 1440)));
    for (n, (output, i, w, h)) in windows.enumerate() {
        let id = 10 + n as u64;
        gpu.import_rgba(id, w, h, &vec![60; (w * h * 4) as usize])
            .expect("upload");
        let surface = scene.surfaces.create_surface();
        scene
            .surfaces
            .commit_buffer(surface, Some(buffer(id, w, h, true)), vec![]);
        let thumb = Rect::new(
            output.x + 40.0 + (i % 3) as f32 * (output.w / 3.0),
            output.y + 40.0 + (i / 3) as f32 * (output.h / 3.0),
            output.w / 3.0 - 80.0,
            output.h / 3.0 - 80.0,
        );
        let node = scene.add_node(
            scene.root,
            SceneNodeKind::CloneNode {
                source: surface,
                window: None,
                prefer_mipmapped: true,
            },
            thumb,
        );
        scene.get_mut(node).unwrap().z_index = 10;
    }
    scene
}

fn graph(scene: &SceneGraph, output: Rect) -> RenderGraph {
    RenderGraph::compile_for_output(
        scene,
        output,
        vec![output],
        KmsCapabilities::default(),
        None,
    )
}

#[test]
fn mipmaps_over_the_budget_on_two_outputs_are_built_once() {
    let mut gpu = OffscreenGlesRenderer::new_software().expect("llvmpipe EGL init");
    // What is idle or in use is judged on a fixed clock: a loaded machine can take seconds a
    // frame on llvmpipe, which made pyramids look idle between two frames.
    let t0 = Instant::now();
    gpu.backend.set_fixed_time(Some(t0));
    // Half floats, so that the overview's pyramids are over the budget this test is about.
    gpu.backend
        .set_scene_format(poise_render::gles::TargetFormat::Rgba16F);
    let scene = overview(&mut gpu);
    let laptop = graph(&scene, LAPTOP);
    let external = graph(&scene, EXTERNAL);
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);

    let mut built = 0;
    for frames in 0.. {
        assert!(frames < 9, "a frame builds one at least");
        let mut wait = 0;
        for g in [&laptop, &external] {
            let stats = gpu.render_frame(g, &textures).expect("render");
            let pixels = (g.output_rect.w * g.output_rect.h) as u64;
            let copied = stats.mipmap_builds as u64 * pixels;
            assert!(copied <= PIXELS_PER_FRAME, "{copied} pixels in one frame");
            built += stats.mipmap_builds;
            wait += stats.copies_wait_at.len();
        }
        if wait == 0 {
            break;
        }
    }
    assert_eq!(built, 9, "each is built once");
    let held = gpu.backend().gpu_memory().mipmap;
    assert!(held > 64 << 20, "the overview is over the budget: {held}");

    for frame in 0..6 {
        for g in [&laptop, &external] {
            let stats = gpu.render_frame(g, &textures).expect("render");
            eprintln!(
                "frame {frame}: builds {} passes {} cached {} bytes {}",
                stats.mipmap_builds,
                stats.mipmap_passes,
                gpu.backend().mipmap_cache_count(),
                gpu.backend().gpu_memory().mipmap
            );
            assert_eq!(stats.mipmap_builds, 0, "frame {frame} built pyramids again");
        }
    }

    // Once the overview closes, the next frames bring the pyramids back under the budget.
    let mut closed = SceneGraph::new();
    wallpaper(&mut closed, 1, LAPTOP);
    wallpaper(&mut closed, 2, EXTERNAL);
    gpu.backend
        .set_fixed_time(Some(t0 + Duration::from_millis(1100)));
    for _ in 0..2 {
        for output in [LAPTOP, EXTERNAL] {
            gpu.render_frame(&graph(&closed, output), &textures)
                .expect("render");
        }
    }
    let after = gpu.backend().gpu_memory().mipmap;
    assert!(
        after <= 64 << 20,
        "over the budget after the overview: {after}"
    );
    gpu.textures = textures;
}

#[test]
fn steady_frames_allocate_no_render_targets() {
    use poise_render::gles::target_allocations;

    let mut gpu = OffscreenGlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.backend.set_fixed_time(Some(Instant::now()));
    // Blurred windows on both outputs (scene, frost and band targets), then the overview's
    // mipmapped thumbnails (pyramids): each settles in its first frames and then holds.
    for (name, scene) in [
        ("blur", blurred(&mut gpu)),
        ("overview", overview(&mut gpu)),
    ] {
        let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
        let graphs = [graph(&scene, LAPTOP), graph(&scene, EXTERNAL)];
        for _ in 0..9 {
            for g in &graphs {
                gpu.render_frame(g, &textures).expect("render");
            }
        }
        let targets = target_allocations();
        let pools = gpu.backend().output_pool_allocations();
        let memory = gpu.backend().gpu_memory();
        for frame in 0..3 {
            for g in &graphs {
                let stats = gpu.render_frame(g, &textures).expect("render");
                assert_eq!(
                    stats.mipmap_builds, 0,
                    "{name} frame {frame} built a pyramid"
                );
            }
            assert_eq!(
                target_allocations(),
                targets,
                "{name} frame {frame} allocated render targets"
            );
            assert_eq!(gpu.backend().output_pool_allocations(), pools);
        }
        assert_eq!(
            gpu.backend().gpu_memory(),
            memory,
            "{name}: what the GPU holds moved"
        );
        gpu.textures = textures;
    }
}

/// Both outputs with a wallpaper and blurred windows over it, as the owner runs them: two on the
/// laptop's panel, one on the external screen.
fn blurred(gpu: &mut OffscreenGlesRenderer) -> SceneGraph {
    let mut scene = SceneGraph::new();
    wallpaper(&mut scene, 1, LAPTOP);
    wallpaper(&mut scene, 2, EXTERNAL);
    gpu.import_rgba(1, 2880, 1800, &vec![90; 2880 * 1800 * 4])
        .expect("upload");
    gpu.import_rgba(2, 2560, 1440, &vec![90; 2560 * 1440 * 4])
        .expect("upload");
    for (n, rect) in [
        Rect::new(40.0, 40.0, 1400.0, 1720.0),
        Rect::new(1440.0, 40.0, 1400.0, 1720.0),
        Rect::new(2920.0, 40.0, 2480.0, 1360.0),
    ]
    .into_iter()
    .enumerate()
    {
        let id = 10 + n as u64;
        let (w, h) = (rect.w as u32, rect.h as u32);
        gpu.import_rgba(id, w, h, &vec![60; (w * h * 4) as usize])
            .expect("upload");
        let surface = scene.surfaces.create_surface();
        scene
            .surfaces
            .commit_buffer(surface, Some(buffer(id, w, h, false)), vec![]);
        let blur = scene.add_node(
            scene.root,
            SceneNodeKind::BackdropBlur {
                surface,
                blur: WindowBlur {
                    enabled: true,
                    ..WindowBlur::default()
                },
                xray: false,
            },
            rect,
        );
        scene.get_mut(blur).unwrap().z_index = 9;
        let node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            },
            rect,
        );
        scene.get_mut(node).unwrap().z_index = 10;
    }
    scene
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// How long a full blurred frame on the GPU takes when its blur targets are there, and when they
/// were freed after an idle spell and are made again. Run on the machine whose numbers you want,
/// with the system GL driver:
///
/// `cargo test -p poise-render --features gles --release --test gpu_reuse --no-run`, then run the
/// printed binary with `. nix/system-gl.sh` sourced and `--ignored --nocapture`.
#[test]
#[ignore = "needs a GPU render node; prints timings"]
fn blur_targets_made_again_after_idle_cost_no_missed_frame() {
    let mut gpu = render_node(2880, 1800);
    let scene = blurred(&mut gpu);
    let laptop = graph(&scene, LAPTOP);
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
    let frame = |gpu: &mut OffscreenGlesRenderer| {
        let start = Instant::now();
        let stats = gpu.render_frame(&laptop, &textures).expect("render");
        assert!(stats.blur_passes > 0, "{stats:?}");
        millis(start.elapsed())
    };

    let cold = frame(&mut gpu);
    let mut warm: Vec<f64> = (0..60).map(|_| frame(&mut gpu)).collect();
    let mut again = Vec::new();
    for _ in 0..20 {
        gpu.backend
            .trim(&mut gpu.renderer, Duration::ZERO)
            .expect("trim");
        assert_eq!(gpu.backend().gpu_memory().glass, 0);
        again.push(frame(&mut gpu));
        for _ in 0..5 {
            warm.push(frame(&mut gpu));
        }
    }
    let worst = again.iter().copied().fold(0.0, f64::max);
    let warm_worst = warm.iter().copied().fold(0.0, f64::max);
    let warm = median(warm);
    gpu.render_frame(&graph(&scene, EXTERNAL), &textures)
        .expect("render");
    let memory = gpu.backend().gpu_memory();
    println!(
        "both outputs blurred, GPU memory MiB: total {:.1}, scene {:.1}, blur copies {:.1}, \
         blur pyramids {:.1}, glyph atlas {:.1}",
        memory.total as f64 / 1048576.0,
        memory.scene as f64 / 1048576.0,
        memory.glass as f64 / 1048576.0,
        memory.blur_pyramid as f64 / 1048576.0,
        memory.glyph_atlas as f64 / 1048576.0,
    );
    println!(
        "2880x1800, two blurred windows: cold {cold:.2} ms, warm median {warm:.2} ms, \
         warm worst {warm_worst:.2} ms; made again median {:.2} ms, worst {worst:.2} ms \
         (120 Hz frame: 8.33 ms)",
        median(again.clone())
    );
    gpu.textures = textures;
}

/// A full blurred frame at 2880x1800 in each scene target format, warm, CPU plus GPU (the frame
/// waits for the GPU as DRM does without a fence). Run as the test above.
#[test]
#[ignore = "needs a GPU render node; prints timings"]
fn full_redraw_with_blur_by_scene_target_format() {
    use poise_render::gles::TargetFormat;

    let mut gpu = render_node(2880, 1800);
    let scene = blurred(&mut gpu);
    let laptop = graph(&scene, LAPTOP);
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
    let formats = [
        TargetFormat::Rgba16F,
        TargetFormat::Rgb10A2,
        TargetFormat::Srgb8A8,
        TargetFormat::Rgba8,
    ];
    // Interleaved rounds, so a clock or thermal change hits every format alike.
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); formats.len()];
    for _round in 0..6 {
        for (i, &format) in formats.iter().enumerate() {
            gpu.backend.set_scene_format(format);
            for n in 0..25 {
                let start = Instant::now();
                let stats = gpu.render_frame(&laptop, &textures).expect("render");
                assert!(stats.blur_passes > 0, "{stats:?}");
                if n >= 5 {
                    times[i].push(millis(start.elapsed()));
                }
            }
        }
    }
    let memory = gpu.backend().gpu_memory();
    println!(
        "GPU memory now (last format) MiB: total {:.1}, scene {:.1}",
        memory.total as f64 / 1048576.0,
        memory.scene as f64 / 1048576.0
    );
    for (format, t) in formats.iter().zip(times) {
        let worst = t.iter().copied().fold(0.0, f64::max);
        let mut sorted = t.clone();
        sorted.sort_by(f64::total_cmp);
        let p90 = sorted[sorted.len() * 9 / 10];
        println!(
            "{format:?}: median {:.2} ms, p90 {p90:.2} ms, worst {worst:.2} ms over {} frames",
            median(t),
            sorted.len()
        );
    }
    gpu.textures = textures;
}

/// A window in a picture of a quarter of its size is drawn from its small copy, in which fine lines
/// are grey and not some of them black; and the copy follows what the window draws, also where the
/// new picture has the texture of the old one, as shared memory has.
#[test]
fn a_window_in_a_small_picture_is_clear_and_new() {
    const SIDE: u32 = 512;
    let mut gpu = OffscreenGlesRenderer::new_software().expect("llvmpipe EGL init");
    let output = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    let mut scene = SceneGraph::new();
    let kind = SceneNodeKind::Group {
        offscreen_required: false,
    };
    let group = scene.add_node(scene.root, kind, output);
    let view = NodeView {
        scale: 0.25,
        ..NodeView::REST
    };
    scene.move_view(group, view, output.center(), Transition::Jump, 0);
    let surface = scene.surfaces.create_surface();
    let window = SceneNodeKind::SurfaceInstance {
        surface,
        window: None,
        use_frozen_snapshot: false,
    };
    scene.add_node(group, window, output);

    // Lines a pixel wide, bright or dark on black.
    let mut show = |light: u8, generation: u64| {
        let lines = |i: u32| {
            let on = (i % SIDE) % 2 == 0;
            [if on { light } else { 0 }, 0, 0, 255]
        };
        let pixels: Vec<u8> = (0..SIDE * SIDE).flat_map(lines).collect();
        gpu.import_rgba(7, SIDE, SIDE, &pixels).expect("upload");
        let picture = poise_scene::BufferHandle {
            generation,
            ..buffer(7, SIDE, SIDE, true)
        };
        (scene.surfaces).commit_buffer(surface, Some(picture), vec![]);
        let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
        let (stats, frame) = (gpu.render_rgba(&graph(&scene, output), &textures)).expect("render");
        gpu.textures = textures;
        assert_eq!(stats.mipmap_builds, 1);
        assert!(stats.copies_wait_at.is_empty());
        let row = SIDE / 2 * SIDE;
        let red = |x: u32| frame.data[((row + x) * 4) as usize];
        let reds: Vec<u8> = (SIDE / 2 - 20..SIDE / 2 + 20).map(red).collect();
        let (low, high) = (reds.iter().min().unwrap(), reds.iter().max().unwrap());
        assert!(high - low < 8, "lines are left: {reds:?}");
        *high
    };
    let bright = show(255, 1);
    let dark = show(100, 2);
    assert!((170..210).contains(&bright), "half the light: {bright}");
    assert!(dark < 100, "the new picture: {dark}");
}
