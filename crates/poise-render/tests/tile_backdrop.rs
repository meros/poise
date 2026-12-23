//! A see-through tile shows, blurred, the windows it moves across, as a floating window does. With
//! nothing under it, it keeps the x-ray blur of the desktop, which is cached. It goes from one to
//! the other without a jump, and a partial redraw leaves nothing stale.

#[path = "support/mirror.rs"]
mod mirror;

use std::time::Instant;

use mirror::Mirror;
use poise_math::{LinearRgba, Rect, Squircle};
use poise_render::{DrawOp, FrameStats, PassKind, RenderGraph, RgbaFrame};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::WindowBlur;

const OUT: Rect = Rect::new(0.0, 0.0, 640.0, 360.0);
const WALLPAPER: u64 = 1;
const PATTERN: u64 = 2;
const BLACK_80: u64 = 3;
const TILE: (f32, f32) = (260.0, 280.0);
const GAP: f32 = 20.0;
/// Where two tiles rest, side by side.
const LEFT: Rect = Rect::new(40.0, 40.0, TILE.0, TILE.1);
const RIGHT: Rect = Rect::new(40.0 + TILE.0 + GAP, 40.0, TILE.0, TILE.1);

type Pixels = Vec<[u8; 4]>;

/// Whose backdrop: `Tile` is what a tiled window gets, `Floating` a floating one, and `Wallpaper`
/// never shows a window (`blur_xray`, and every tile before this was fixed).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Backdrop {
    Tile,
    Floating,
    Wallpaper,
}

fn blur(backdrop: Backdrop) -> WindowBlur {
    WindowBlur {
        enabled: true,
        noise: 0.0,
        xray: backdrop == Backdrop::Wallpaper,
        ..WindowBlur::default()
    }
}

struct Window {
    nodes: Vec<SceneNodeId>,
}

struct Stage {
    scene: SceneGraph,
}

impl Stage {
    fn new() -> Self {
        let mut scene = SceneGraph::new();
        let wall = scene.surfaces.create_surface();
        scene
            .surfaces
            .commit_buffer(wall, Some(buffer(WALLPAPER, OUT.w, OUT.h, true)), vec![]);
        let kind = SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        };
        scene.add_node(scene.root, kind, OUT);
        Self { scene }
    }

    /// A window as the look draws it: shadow, blurred backdrop, content, ring.
    fn window(&mut self, id: u64, rect: Rect, backdrop: Backdrop, opaque: bool) -> Window {
        let scene = &mut self.scene;
        let surface = scene.surfaces.create_surface();
        scene
            .surfaces
            .commit_buffer(surface, Some(buffer(id, TILE.0, TILE.1, opaque)), vec![]);
        let kinds = [
            SceneNodeKind::WindowShadow {
                color: poise_math::Srgba::new(0.0, 0.0, 0.0, 0.5),
                blur_radius: 24.0,
                offset: [0.0, 6.0],
            },
            SceneNodeKind::BackdropBlur {
                surface,
                blur: blur(backdrop),
                xray: backdrop != Backdrop::Floating,
            },
            SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            },
            SceneNodeKind::HaloOutline {
                color: LinearRgba::new(0.05, 0.3, 0.9, 1.0),
                thickness: 2.0,
                rim_highlight: 0.0,
            },
        ];
        let nodes = kinds
            .into_iter()
            .map(|kind| {
                let id = scene.add_node(scene.root, kind, rect);
                scene.get_mut(id).unwrap().clip = Some(Squircle::smooth(12.0));
                id
            })
            .collect();
        let window = Window { nodes };
        self.place(&window, rect);
        window
    }

    fn place(&mut self, w: &Window, rect: Rect) {
        for (i, id) in w.nodes.iter().enumerate() {
            let node = self.scene.get_mut(*id).unwrap();
            node.local_rect = if i == 0 {
                let r = rect.expand(24.0);
                Rect::new(r.x, r.y + 6.0, r.w, r.h)
            } else {
                rect
            };
        }
    }

    fn graph(&self) -> RenderGraph {
        RenderGraph::compile(&self.scene, OUT, vec![OUT])
    }
}

fn buffer(id: u64, w: f32, h: f32, opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width: w as u32,
        height: h as u32,
        opaque,
        generation: id,
    }
}

fn import(gpu: &mut Mirror) {
    let paint = |w: f32, h: f32, px: &dyn Fn(u32, u32) -> [u8; 4]| -> Vec<u8> {
        (0..h as u32)
            .flat_map(|y| (0..w as u32).map(move |x| (x, y)))
            .flat_map(|(x, y)| px(x, y))
            .collect()
    };
    let wall = paint(OUT.w, OUT.h, &|x, y| {
        [90 + (x / 8) as u8, 140, 200 - (y / 4) as u8, 255]
    });
    // Wide bars: they are still there after the blur.
    let pattern = paint(TILE.0, TILE.1, &|x, y| match (x / 60 + y / 70) % 3 {
        0 => [250, 60, 30, 255],
        1 => [255, 240, 120, 255],
        _ => [20, 120, 40, 255],
    });
    let black = paint(TILE.0, TILE.1, &|_, _| [0, 0, 0, 204]);
    for (id, w, h, px) in [
        (WALLPAPER, OUT.w, OUT.h, wall),
        (PATTERN, TILE.0, TILE.1, pattern),
        (BLACK_80, TILE.0, TILE.1, black),
    ] {
        gpu.import_rgba(id, w as u32, h as u32, &px).unwrap();
    }
}

fn gpu() -> Mirror {
    let mut gpu = Mirror::new_software().expect("llvmpipe and Lavapipe");
    import(&mut gpu);
    gpu
}

/// The patterned tile at rest on the right, and the see-through one moved right by `dx` over it.
fn crossing(gpu: &mut Mirror, backdrop: Backdrop, dx: f32) -> RgbaFrame {
    let mut stage = Stage::new();
    stage.window(PATTERN, RIGHT, Backdrop::Tile, true);
    stage.window(
        BLACK_80,
        Rect::new(LEFT.x + dx, LEFT.y, LEFT.w, LEFT.h),
        backdrop,
        false,
    );
    gpu.render_uploaded(&stage.graph()).expect("render")
}

fn largest_step(a: &RgbaFrame, b: &RgbaFrame) -> u8 {
    a.data
        .iter()
        .zip(&b.data)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap()
}

fn overlays(graph: &RenderGraph) -> (usize, usize) {
    let mut count = (0, 0);
    for pass in &graph.passes {
        if let PassKind::MainComposite { ops } = &pass.kind {
            for op in ops {
                match op {
                    DrawOp::BackdropBlurOverlay { xray: false, .. } => count.0 += 1,
                    DrawOp::BackdropBlurOverlay { xray: true, .. } => count.1 += 1,
                    _ => {}
                }
            }
        }
    }
    count
}

#[test]
fn a_tile_over_another_window_looks_like_a_floating_one() {
    let mut gpu = gpu();
    for dx in [90.0, 150.0, 200.5, TILE.0 + GAP] {
        let tile = crossing(&mut gpu, Backdrop::Tile, dx);
        let floating = crossing(&mut gpu, Backdrop::Floating, dx);
        let wallpaper = crossing(&mut gpu, Backdrop::Wallpaper, dx);
        assert!(
            largest_step(&wallpaper, &floating) > 15,
            "the window below must matter for this test"
        );
        let off = largest_step(&tile, &floating);
        assert!(off <= 1, "moved by {dx}: off by {off} from a floating one");
    }
}

#[test]
fn tiles_at_rest_keep_the_cached_blur_of_the_desktop() {
    let mut gpu = gpu();
    for gap in [GAP, 0.0, -0.5] {
        let mut stage = Stage::new();
        let right = Rect::new(LEFT.right() + gap, LEFT.y, LEFT.w, LEFT.h);
        stage.window(PATTERN, right, Backdrop::Tile, true);
        stage.window(BLACK_80, LEFT, Backdrop::Tile, false);
        let graph = stage.graph();
        assert_eq!(overlays(&graph), (0, 1), "gap {gap}");
        gpu.render_uploaded(&graph).expect("render");
    }
    let rest = crossing(&mut gpu, Backdrop::Tile, 0.0);
    let wallpaper = crossing(&mut gpu, Backdrop::Wallpaper, 0.0);
    assert_eq!(largest_step(&rest, &wallpaper), 0);
}

/// The see-through tile stands still and the patterned one slides out from under it, so that all
/// that changes in the probe, away from the pattern, is the backdrop's.
#[test]
fn the_backdrop_changes_without_a_jump() {
    let mut gpu = gpu();
    // The far half of the still tile's inside: the pattern never comes there.
    let probe = |f: &RgbaFrame| -> Pixels {
        (60..300)
            .step_by(4)
            .flat_map(|y| (50..150).step_by(4).map(move |x| (x, y)))
            .map(|(x, y)| f.pixel(x, y))
            .collect()
    };
    let near_edge = |f: &RgbaFrame, end: f32| -> Pixels {
        let end = end as u32;
        (60..300)
            .step_by(4)
            .flat_map(|y| (end - 60..end).step_by(2).map(move |x| (x, y)))
            .map(|(x, y)| f.pixel(x, y))
            .collect()
    };
    let step = |a: &[[u8; 4]], b: &[[u8; 4]]| {
        a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap()
    };
    let mut report = Vec::new();
    let mut worst = [(0, 0.0f32); 2];
    let mut switch = 0;
    for backdrop in [Backdrop::Tile, Backdrop::Floating] {
        let mut last: Option<(Pixels, Pixels)> = None;
        // From 80 px of overlap to 20 px of gap, 2 px a frame.
        for i in 0..=50 {
            let x = LEFT.right() - 80.0 + i as f32 * 2.0;
            let mut stage = Stage::new();
            stage.window(
                PATTERN,
                Rect::new(x, LEFT.y, LEFT.w, LEFT.h),
                Backdrop::Tile,
                true,
            );
            stage.window(BLACK_80, LEFT, backdrop, false);
            let frame = gpu.render_uploaded(&stage.graph()).expect("render");
            let now = (probe(&frame), near_edge(&frame, LEFT.right() - 4.0));
            if let Some(last) = &last {
                let d = step(&last.0, &now.0).max(step(&last.1, &now.1));
                let w = &mut worst[usize::from(backdrop == Backdrop::Floating)];
                if d > w.0 {
                    *w = (d, x - LEFT.right());
                }
                report.push(format!("{backdrop:?} {:+.0}: {d}", x - LEFT.right()));
            }
            last = Some(now);
        }
        if backdrop == Backdrop::Floating {
            // What a hard switch at the first touch would jump by.
            let mut stage = Stage::new();
            let at = Rect::new(LEFT.right(), LEFT.y, LEFT.w, LEFT.h);
            stage.window(PATTERN, at, Backdrop::Tile, true);
            let top = stage.window(BLACK_80, LEFT, Backdrop::Floating, false);
            let real = gpu.render_uploaded(&stage.graph()).unwrap();
            for id in &top.nodes {
                stage.scene.remove_node(*id);
            }
            stage.window(BLACK_80, LEFT, Backdrop::Wallpaper, false);
            let xray = gpu.render_uploaded(&stage.graph()).unwrap();
            switch = step(
                &near_edge(&real, LEFT.right() - 4.0),
                &near_edge(&xray, LEFT.right() - 4.0),
            );
        }
    }
    eprintln!(
        "largest step per 2 px: tile {:?}, floating {:?}; a hard switch: {switch}\n{}",
        worst[0],
        worst[1],
        report.join(", ")
    );
    assert!(
        worst[0].0 <= worst[1].0 + 3,
        "the backdrop jumps by {} at {} px, a floating window's by {}",
        worst[0].0,
        worst[0].1,
        worst[1].0
    );
}

/// Tiles that pass over, and one that slides from under a still one: only what the damage diff
/// reports is drawn again, and each frame must equal a fresh one, the frames after the last
/// overlap included.
#[test]
fn a_partial_redraw_of_moving_tiles_leaves_nothing_stale() {
    for top_moves in [true, false] {
        let mut gpu = gpu();
        let mut fresh = self::gpu();
        let mut stage = Stage::new();
        let under = stage.window(PATTERN, RIGHT, Backdrop::Tile, true);
        let over = stage.window(BLACK_80, LEFT, Backdrop::Tile, false);
        stage.scene.commit_damage_diff();
        gpu.render_uploaded(&stage.graph()).unwrap();
        let mut partial_frames = 0;
        let there = [30.0, 60.0, 95.0, 130.0, 95.0, 50.0, 24.0, 8.0, 0.0, 0.0];
        for (i, d) in there.into_iter().enumerate() {
            if top_moves {
                stage.place(&over, Rect::new(LEFT.x + d, LEFT.y, LEFT.w, LEFT.h));
            } else {
                stage.place(&under, Rect::new(RIGHT.x - d, RIGHT.y, RIGHT.w, RIGHT.h));
            }
            let damage = stage.scene.commit_damage_diff();
            if damage.is_empty() {
                continue;
            }
            let graph = RenderGraph::compile(&stage.scene, OUT, damage);
            let textures = std::mem::take(&mut gpu.textures);
            let drawn = gpu.render_rgba_with_age(&graph, &textures, 1);
            gpu.textures = textures;
            let (stats, partial) = drawn.expect("render");
            partial_frames += usize::from(stats.partial_damage_active);
            let full = fresh.render_uploaded(&stage.graph()).unwrap();
            let off = largest_step(&partial, &full);
            assert!(
                off <= 2,
                "frame {i}, {d} px, top moves {top_moves}: off by {off}"
            );
        }
        assert!(partial_frames > 4, "only {partial_frames} partial frames");
    }
}

/// What a move costs, for docs and reviews: `cargo nextest run ... --run-ignored only`, on the GPU.
#[test]
#[ignore = "measures"]
fn cost_of_a_move() {
    let mut gpu = Mirror::gles_only().expect("a GPU");
    eprintln!("on {}", gpu.gl_renderer_name());
    import(&mut gpu);
    for windows in [1usize, 10, 40] {
        for backdrop in [Backdrop::Wallpaper, Backdrop::Tile] {
            let (cols, rows) = match windows {
                1 => (1, 1),
                10 => (5, 2),
                _ => (8, 5),
            };
            let cell = (OUT.w / cols as f32, OUT.h / rows as f32);
            let at = |i: usize| {
                Rect::new(
                    (i % cols) as f32 * cell.0 + 4.0,
                    (i / cols) as f32 * cell.1 + 4.0,
                    cell.0 - 8.0,
                    cell.1 - 8.0,
                )
            };
            let mut stage = Stage::new();
            let tiles: Vec<_> = (0..windows)
                .map(|i| stage.window(BLACK_80, at(i), backdrop, false))
                .collect();
            let mover = tiles.last().unwrap();
            let (from, to) = (at(windows - 1), at(0));
            let mut run = |label: &str, ts: &[f32], stage: &mut Stage| {
                let mut passes = 0;
                let mut most = 0;
                let mut total = 0.0;
                for t in ts {
                    let mix = |a: f32, b: f32| a + (b - a) * t;
                    stage.place(
                        mover,
                        Rect::new(mix(from.x, to.x), mix(from.y, to.y), from.w, from.h),
                    );
                    let mut graph = stage.graph();
                    graph.kms_plan.scale = 3.0;
                    let start = Instant::now();
                    let textures = std::mem::take(&mut gpu.textures);
                    let drawn = gpu.render_rgba_with_age(&graph, &textures, 0);
                    gpu.textures = textures;
                    let (stats, _): (FrameStats, RgbaFrame) = drawn.expect("render");
                    total += start.elapsed().as_secs_f64() * 1000.0;
                    passes += stats.blur_passes;
                    most = most.max(stats.blur_passes);
                }
                eprintln!(
                    "{windows:2} windows, {backdrop:?}, {label}: {:.2} blurs a frame, at most \
                     {most}; {:.2} ms a frame with its readback",
                    passes as f64 / ts.len() as f64,
                    total / ts.len() as f64
                );
            };
            run("warm-up", &[0.0; 10], &mut stage);
            run("at rest", &[0.0; 60], &mut stage);
            let moving: Vec<f32> = (1..60).map(|i| i as f32 / 60.0).collect();
            run("moving", &moving, &mut stage);
        }
    }
}
