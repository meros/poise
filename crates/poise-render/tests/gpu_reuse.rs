#![cfg(feature = "gles")]
//! GPU memory that was freed does not come back at a bad moment: mipmap pyramids over the byte
//! budget are not built again every frame while two outputs draw them.

use crate::support::buffer;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use buffer::buffer;
use poise_math::Rect;
use poise_render::copies::PIXELS_PER_FRAME;
use poise_render::gles::GlesRenderer;
use poise_render::{KmsCapabilities, PassKind, RenderGraph};
use poise_scene::{BufferHandle, NodeView, SceneGraph, SceneNodeKind, Transition};
use poise_types::WindowBlur;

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

/// `r` at `scale`, for a test that is not about the bytes: each pixel is drawn in software.
fn scaled(r: Rect, scale: f32) -> Rect {
    Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale)
}

fn flat(gpu: &mut GlesRenderer, id: u64, (w, h): (u32, u32), level: u8) {
    gpu.import_rgba(id, w, h, &vec![level; (w * h * 4) as usize])
        .expect("upload");
}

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
/// 110 MB of pyramids at scale 1, well over the 64 MiB budget.
fn overview(gpu: &mut GlesRenderer, scale: f32) -> SceneGraph {
    let [laptop, external] = [LAPTOP, EXTERNAL].map(|o| scaled(o, scale));
    let mut scene = SceneGraph::new();
    for (id, output) in [(1, laptop), (2, external)] {
        wallpaper(&mut scene, id, output);
        flat(gpu, id, (output.w as u32, output.h as u32), 90);
    }
    let windows = (0..6)
        .map(|i| (laptop, i))
        .chain((0..3).map(|i| (external, i)));
    for (n, (output, i)) in windows.enumerate() {
        let id = 10 + n as u64;
        let (w, h) = (output.w as u32, output.h as u32);
        flat(gpu, id, (w, h), 60);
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
                cut: None,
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
    let mut gpu = GlesRenderer::new_software().expect("llvmpipe EGL init");
    // What is idle or in use is judged on a fixed clock: a loaded machine can take seconds a
    // frame on llvmpipe, which made pyramids look idle between two frames.
    let t0 = Instant::now();
    gpu.backend.set_fixed_time(Some(t0));
    // Half floats, so that the overview's pyramids are over the budget this test is about.
    gpu.backend
        .set_scene_format(poise_render::gles::TargetFormat::Rgba16F);
    let scene = overview(&mut gpu, 1.0);
    let laptop = graph(&scene, LAPTOP);
    let external = graph(&scene, EXTERNAL);
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);

    let mut built = 0;
    for frames in 0.. {
        assert!(frames < 9, "each output builds one at least");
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

/// The overview, or the row of recent windows, opens again after every app has drawn: the copies of
/// the last time are of old pictures. They are made again over a few frames, each in textures that
/// the frame before it had, and until then each window shows its new picture.
#[test]
fn old_copies_are_not_all_made_in_one_frame() {
    let mut gpu = GlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.backend.set_fixed_time(Some(Instant::now()));
    let mut scene = overview(&mut gpu, 1.0);
    let mut closed = SceneGraph::new();
    wallpaper(&mut closed, 1, LAPTOP);
    let surfaces: Vec<_> = (graph(&scene, LAPTOP).passes.iter())
        .filter_map(|pass| match &pass.kind {
            PassKind::MipmapDownscale { source, .. } => Some(*source),
            _ => None,
        })
        .collect();
    assert_eq!(surfaces.len(), 6);
    let (w, h) = (LAPTOP.w as u32, LAPTOP.h as u32);

    for (round, light) in [(1u64, 60), (2, 200)] {
        for (i, surface) in surfaces.iter().enumerate() {
            let id = 10 + i as u64;
            flat(&mut gpu, id, (w, h), light);
            let picture = BufferHandle {
                generation: round + 1,
                ..buffer(id, w, h, true)
            };
            (scene.surfaces).commit_buffer(*surface, Some(picture), vec![]);
        }
        let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
        let opened = graph(&scene, LAPTOP);
        let mut built = Vec::new();
        loop {
            assert!(built.len() < 9, "they are never done: {built:?}");
            let made = gpu.backend().copy_textures_made();
            let stats = gpu.render_frame(&opened, &textures).expect("render");
            built.push(stats.mipmap_builds);
            if stats.copies_wait_at.is_empty() {
                assert_eq!(made, gpu.backend().copy_textures_made(), "round {round}");
                break;
            }
        }
        assert_eq!(built, [0, 1, 1, 1, 1, 1, 1], "round {round}");
        gpu.render_frame(&graph(&closed, LAPTOP), &textures)
            .expect("render");
        gpu.textures = textures;
    }
}

/// Three windows of 1200x1200 in small pictures, whose apps draw again as they come into sight. `new`
/// uploads a picture, and `draw` draws a frame. How many copies the frames made: none in the first,
/// which makes textures, and none beside the uploads, but every window has its copy in the end.
fn copies_beside_uploads<G>(
    gpu: &mut G,
    mut new: impl FnMut(&mut G, u64, u32),
    mut draw: impl FnMut(&mut G, &RenderGraph) -> usize,
) -> Vec<usize> {
    const SIDE: u32 = 1200;
    let output = Rect::new(0.0, 0.0, 600.0, 200.0);
    let mut scene = SceneGraph::new();
    let mut windows = Vec::new();
    for i in 0..3u64 {
        let surface = scene.surfaces.create_surface();
        let clone = SceneNodeKind::CloneNode {
            source: surface,
            window: None,
            prefer_mipmapped: true,
            cut: None,
        };
        scene.add_node(
            scene.root,
            clone,
            Rect::new(i as f32 * 200.0, 0.0, 200.0, 200.0),
        );
        new(gpu, 10 + i, SIDE);
        (scene.surfaces).commit_buffer(surface, Some(buffer(10 + i, SIDE, SIDE, true)), vec![]);
        windows.push(surface);
    }
    // The first pictures go with frames that show none of them.
    let closed = graph(&SceneGraph::new(), output);
    for _ in 0..2 {
        draw(gpu, &closed);
    }
    // The apps draw again for the second frame.
    (0..5)
        .map(|frame| {
            if frame == 1 {
                for (i, surface) in windows.iter().enumerate() {
                    let id = 10 + i as u64;
                    new(gpu, id, SIDE);
                    let picture = BufferHandle {
                        generation: 2,
                        ..buffer(id, SIDE, SIDE, true)
                    };
                    (scene.surfaces).commit_buffer(*surface, Some(picture), vec![]);
                }
            }
            draw(gpu, &graph(&scene, output))
        })
        .collect()
}

const BESIDE_UPLOADS: [usize; 5] = [0, 0, 3, 0, 0];

#[test]
fn copies_are_not_made_beside_uploads() {
    let mut gpu = GlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.backend.set_fixed_time(Some(Instant::now()));
    let built = copies_beside_uploads(
        &mut gpu,
        |gpu, id, side| flat(gpu, id, (side, side), 90),
        |gpu, graph| {
            let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
            let stats = gpu.render_frame(graph, &textures).expect("render");
            gpu.textures = textures;
            stats.mipmap_builds
        },
    );
    assert_eq!(built, BESIDE_UPLOADS);
}

#[cfg(feature = "vulkan")]
#[test]
fn vulkan_copies_are_not_made_beside_uploads() {
    use poise_render::{Pixels, VulkanDevicePreference, VulkanRenderBackend};
    let mut gpu = VulkanRenderBackend::new(VulkanDevicePreference::Software).expect("Lavapipe");
    gpu.set_fixed_time(Some(Instant::now()));
    let built = copies_beside_uploads(
        &mut gpu,
        |gpu, id, side| {
            let (row, fourcc) = (side as usize * 4, poise_buffer::Fourcc::Argb8888);
            let pixels = vec![90; row * side as usize];
            let picture = Pixels {
                fourcc,
                size: (side, side),
                stride: row,
                bytes: &pixels,
            };
            gpu.upload_shm(id, &picture, &[], true).expect("upload");
        },
        |gpu, graph| gpu.render_unread(graph).expect("render").mipmap_builds,
    );
    assert_eq!(built, BESIDE_UPLOADS);
}

/// While its copy waits, a window is drawn from its new picture and not from the copy of the old.
#[test]
fn a_window_whose_copy_waits_shows_its_new_picture() {
    let mut gpu = GlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.backend.set_fixed_time(Some(Instant::now()));
    const SIDE: u32 = 1200;
    let output = Rect::new(0.0, 0.0, 400.0, 400.0);
    let mut scene = SceneGraph::new();
    let surface = scene.surfaces.create_surface();
    let clone = SceneNodeKind::CloneNode {
        source: surface,
        window: None,
        prefer_mipmapped: true,
        cut: None,
    };
    scene.add_node(scene.root, clone, output);
    let closed = SceneGraph::new();
    let mut show = |light: u8, generation: u64| {
        flat(&mut gpu, 7, (SIDE, SIDE), light);
        let picture = BufferHandle {
            generation,
            ..buffer(7, SIDE, SIDE, true)
        };
        (scene.surfaces).commit_buffer(surface, Some(picture), vec![]);
        let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
        let opened = graph(&scene, output);
        let first = gpu.render_frame(&opened, &textures).expect("render");
        assert_eq!(first.mipmap_builds, 0);
        assert_eq!(first.copies_wait_at.len(), 1);
        // Nothing is drawn again, only read.
        let caps = KmsCapabilities::default();
        let still = RenderGraph::compile_for_output(&scene, output, vec![], caps, None);
        let (_, seen) = gpu.render_rgba(&still, &textures).expect("read");
        gpu.render_frame(&graph(&closed, output), &textures)
            .expect("render");
        gpu.textures = textures;
        seen
    };
    show(60, 1);
    let seen = show(200, 2);
    let red = seen.data[(200 * 400 + 200) * 4];
    assert!(red > 190, "the new picture, not the old one: {red}");
}

#[test]
fn steady_frames_allocate_no_render_targets() {
    use poise_render::gles::target_allocations;
    const SCALE: f32 = 0.5;

    let mut gpu = GlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.backend.set_fixed_time(Some(Instant::now()));
    // Blurred windows on both outputs (scene, frost and band targets), then the overview's
    // mipmapped thumbnails (pyramids): each settles in its first frames and then holds.
    for (name, scene) in [
        ("blur", blurred(&mut gpu, SCALE)),
        ("overview", overview(&mut gpu, SCALE)),
    ] {
        let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
        let graphs = [LAPTOP, EXTERNAL].map(|o| graph(&scene, scaled(o, SCALE)));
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

/// Both outputs with a wallpaper and blurred windows over it, as a real desk has them: two on the
/// laptop's panel, one on the external screen.
fn blurred(gpu: &mut GlesRenderer, scale: f32) -> SceneGraph {
    let mut scene = SceneGraph::new();
    for (id, output) in [(1, LAPTOP), (2, EXTERNAL)] {
        let output = scaled(output, scale);
        wallpaper(&mut scene, id, output);
        flat(gpu, id, (output.w as u32, output.h as u32), 90);
    }
    for (n, rect) in [
        Rect::new(40.0, 40.0, 1400.0, 1720.0),
        Rect::new(1440.0, 40.0, 1400.0, 1720.0),
        Rect::new(2920.0, 40.0, 2480.0, 1360.0),
    ]
    .map(|r| scaled(r, scale))
    .into_iter()
    .enumerate()
    {
        let id = 10 + n as u64;
        let (w, h) = (rect.w as u32, rect.h as u32);
        flat(gpu, id, (w, h), 60);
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

/// A window in a picture of a quarter of its size is drawn from its small copy, in which fine lines
/// are grey and not some of them black; and the copy follows what the window draws, also where the
/// new picture has the texture of the old one, as shared memory has.
#[test]
fn a_window_in_a_small_picture_is_clear_and_new() {
    const SIDE: u32 = 512;
    let mut gpu = GlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.backend_mut()
        .set_fixed_time(Some(std::time::Instant::now()));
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
        (*high, gpu.backend().copy_textures_made())
    };
    let (bright, first) = show(255, 1);
    let (dark, second) = show(100, 2);
    assert!(first > 0);
    assert_eq!(
        first, second,
        "the new copy is in the textures of the old one"
    );
    assert!((170..210).contains(&bright), "half the light: {bright}");
    assert!(dark < 100, "the new picture: {dark}");
}
