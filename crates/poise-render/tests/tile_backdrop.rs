//! A see-through tile shows, blurred, the windows it moves across, as a floating window does. With
//! nothing under it, it keeps the x-ray blur of the desktop, which is cached. It goes from one to
//! the other without a jump, and a partial redraw leaves nothing stale.

use crate::support::worst_delta;

use crate::support::mirror;

use mirror::Mirror;
use poise_math::{LinearRgba, Rect, Squircle};
use poise_render::{DrawOp, PassKind, RenderGraph, RgbaFrame};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::OutputTransform;
use poise_types::WindowBlur;
use worst_delta::worst_delta;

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
                heavy: None,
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
        turn: OutputTransform::Normal,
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
            worst_delta(&wallpaper, &floating) > 15,
            "the window below must matter for this test"
        );
        let off = worst_delta(&tile, &floating);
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
    assert_eq!(worst_delta(&rest, &wallpaper), 0);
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
        let mut stage = Stage::new();
        let under = stage.window(PATTERN, RIGHT, Backdrop::Tile, true);
        let over = stage.window(BLACK_80, LEFT, Backdrop::Tile, false);
        stage.scene.commit_damage_diff();
        gpu.render_uploaded(&stage.graph()).unwrap();
        let (mut partial_frames, mut frames) = (0, Vec::new());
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
            frames.push((i, d, partial, stage.graph()));
        }
        drop(gpu);
        let mut fresh = self::gpu();
        for (i, d, partial, whole) in frames {
            let full = fresh.render_uploaded(&whole).unwrap();
            let off = worst_delta(&partial, &full);
            assert!(
                off <= 2,
                "frame {i}, {d} px, top moves {top_moves}: off by {off}"
            );
        }
        assert!(partial_frames > 4, "only {partial_frames} partial frames");
    }
}
