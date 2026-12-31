//! A frame that moves a window patches the paint order where that window's nodes are, instead of
//! walking the whole scene (the drag shortcut). Over random scenes and
//! random changes, two scenes get the same changes: one patches where it can, the other always
//! walks in full. After each change both must give the same paint order, the same damage and the
//! same render graph, which is what every renderer draws from.

use poise_math::{LinearRgba, Mat4, Rect, Squircle, Srgba};
use poise_render::{KeptGraph, KmsCapabilities, RenderGraph};
use poise_scene::{BufferHandle, HeavySides, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::{OutputTransform, SurfaceId};
use poise_types::{WindowBlur, WindowId};

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1280.0,
    h: 720.0,
};

/// A small deterministic generator, so that a failing seed can be run again.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn f(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.below(10_000) as f32 / 10_000.0) * (hi - lo)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// A window as the edge look draws one: a group, with a blur, a shadow, a border and the surface.
#[derive(Clone, Copy)]
struct Win {
    group: SceneNodeId,
    blur: SceneNodeId,
    shadow: SceneNodeId,
    border: SceneNodeId,
    surface_node: SceneNodeId,
    surface: SurfaceId,
    outer: Rect,
}

/// Both scenes, which get every change alike.
struct Pair {
    fast: SceneGraph,
    full: SceneGraph,
    windows: Vec<Win>,
    next_buffer: u64,
    /// The graph the patching scene draws from, kept between frames.
    kept: KeptGraph,
}

impl Pair {
    fn both(&mut self, mut f: impl FnMut(&mut SceneGraph)) {
        f(&mut self.fast);
        f(&mut self.full);
    }

    fn add_window(&mut self, rng: &mut Rng) {
        let outer = Rect::new(
            rng.f(-200.0, 1200.0),
            rng.f(-100.0, 650.0),
            rng.f(80.0, 700.0),
            rng.f(60.0, 500.0),
        );
        let opaque = rng.chance(60);
        let rounded = rng.chance(50);
        let clipped = rng.chance(20);
        let z = rng.below(4) as i32;
        // As the edge look's tiles: a backdrop that shows the windows under it.
        let xray = rng.chance(60);
        let blur = WindowBlur {
            enabled: true,
            passes: 2,
            radius: 5.0,
            noise: 0.0,
            ..WindowBlur::default()
        };
        self.next_buffer += 1;
        let buffer = self.next_buffer;
        let mut ids = None;
        self.both(|scene| {
            let surface = scene.surfaces.create_surface();
            scene.surfaces.commit_buffer(
                surface,
                Some(BufferHandle {
                    id: buffer,
                    width: outer.w as u32,
                    height: outer.h as u32,
                    opaque,
                    generation: 1,
                    turn: OutputTransform::Normal,
                }),
                vec![],
            );
            let local = Rect::new(0.0, 0.0, outer.w, outer.h);
            let group = scene.add_node(
                scene.root,
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                local,
            );
            let blur_node = scene.add_node(
                group,
                SceneNodeKind::BackdropBlur {
                    surface,
                    blur,
                    xray,
                },
                local,
            );
            let shadow = scene.add_node(
                group,
                SceneNodeKind::WindowShadow {
                    color: Srgba {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.4,
                    },
                    blur_radius: 18.0,
                    offset: [0.0, 6.0],
                },
                local,
            );
            let border = scene.add_node(
                group,
                SceneNodeKind::HaloOutline {
                    color: LinearRgba {
                        r: 0.3,
                        g: 0.5,
                        b: 0.9,
                        a: 1.0,
                    },
                    thickness: 2.0,
                    rim_highlight: 0.0,
                    heavy: None,
                },
                local,
            );
            let surface_node = scene.add_node(
                group,
                SceneNodeKind::SurfaceInstance {
                    surface,
                    window: Some(WindowId(buffer)),
                    use_frozen_snapshot: false,
                },
                local,
            );
            let node = scene.get_mut(group).expect("added");
            node.transform = Mat4::translation(outer.x, outer.y, 0.0);
            node.z_index = z;
            if rounded {
                node.clip = Some(Squircle::new(12.0, 2.0));
            }
            if clipped {
                node.clip_rect = Some(Rect::new(10.0, 10.0, outer.w * 0.7, outer.h * 0.7));
            }
            ids = Some(Win {
                group,
                blur: blur_node,
                shadow,
                border,
                surface_node,
                surface,
                outer,
            });
        });
        self.windows.push(ids.expect("added"));
    }

    /// Move window `i` by `(dx, dy)`, as the look does a held one: the group's transform.
    fn move_window(&mut self, i: usize, dx: f32, dy: f32) {
        let w = &mut self.windows[i];
        w.outer.x += dx;
        w.outer.y += dy;
        let (group, x, y) = (w.group, w.outer.x, w.outer.y);
        self.both(|scene| {
            scene.get_mut(group).expect("in the scene").transform = Mat4::translation(x, y, 0.0);
        });
    }

    /// Move window `i` as `move_held_window` does: every node of it gets a rect in its group.
    fn move_parts(&mut self, i: usize, dx: f32, dy: f32) {
        let w = self.windows[i];
        self.both(|scene| {
            for id in [w.blur, w.shadow, w.border, w.surface_node] {
                let node = scene.get_mut(id).expect("in the scene");
                node.local_rect.x += dx;
                node.local_rect.y += dy;
            }
        });
    }

    /// One frame of both: returns how many paint orders and graphs were patched.
    fn frame(&mut self, step: usize, seed: u64) -> (usize, usize) {
        let before = self.fast.paint_order_patches();
        let graphs_before = self.kept.patches();
        self.full.walk_paint_order_in_full();
        let fast_damage = self.fast.commit_damage_diff();
        let full_damage = self.full.commit_damage_diff();
        let fast_paint = self.fast.collect_paint_order();
        let full_paint = self.full.collect_paint_order();
        assert_eq!(
            *fast_paint, *full_paint,
            "seed {seed}, step {step}: paint order"
        );
        assert_eq!(fast_damage, full_damage, "seed {seed}, step {step}: damage");
        let fast_dirty = self.fast.damage.take_clipped(OUTPUT);
        let full_dirty = self.full.damage.take_clipped(OUTPUT);
        assert_eq!(fast_dirty, full_dirty, "seed {seed}, step {step}: dirty");
        let fast_graph = self
            .kept
            .compile(
                &self.fast,
                OUTPUT,
                fast_dirty,
                KmsCapabilities::default(),
                None,
            )
            .clone();
        let full_graph = RenderGraph::compile(&self.full, OUTPUT, full_dirty);
        assert_eq!(
            format!("{fast_graph:?}"),
            format!("{full_graph:?}"),
            "seed {seed}, step {step}: render graph"
        );
        let patched = self.fast.paint_order_patches() - before;
        let graphs = self.kept.patches() - graphs_before;
        (patched as usize, graphs as usize)
    }
}

/// The content below each x-ray tile of the paint order, in order.
fn content_below(scene: &SceneGraph) -> Vec<u32> {
    (scene.collect_paint_order().iter())
        .filter(|n| matches!(n.kind, SceneNodeKind::BackdropBlur { xray: true, .. }))
        .map(|n| n.content_below.to_bits())
        .collect()
}

fn new_pair(rng: &mut Rng, windows: usize) -> Pair {
    let mut pair = Pair {
        fast: SceneGraph::new(),
        full: SceneGraph::new(),
        windows: Vec::new(),
        next_buffer: 0,
        kept: KeptGraph::new(),
    };
    pair.both(|scene| {
        let bg = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba {
                    r: 0.1,
                    g: 0.12,
                    b: 0.15,
                    a: 1.0,
                },
            },
            OUTPUT,
        );
        scene.get_mut(bg).expect("added").z_index = -100;
    });
    for _ in 0..windows {
        pair.add_window(rng);
    }
    pair
}

/// Drag steps alone: every frame after the first is a patch, and equal to the full walk.
#[test]
fn a_drag_step_patches_and_draws_as_the_full_walk() {
    let (mut all_graphs, mut all_steps) = (0, 0);
    let mut tiles_changed = 0;
    for seed in 1..=24_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let count = [1, 10, 40][(seed % 3) as usize];
        let mut pair = new_pair(&mut rng, count);
        pair.frame(0, seed);
        let held = rng.below(count as u64) as usize;
        let mut graphs = 0;
        let mut below = content_below(&pair.fast);
        for step in 1..=30 {
            let (dx, dy) = (rng.f(-40.0, 40.0), rng.f(-30.0, 30.0));
            if rng.chance(50) {
                pair.move_window(held, dx, dy);
            } else {
                pair.move_parts(held, dx, dy);
            }
            let (patched, graph) = pair.frame(step, seed);
            assert_eq!(patched, 1, "seed {seed}, step {step}: a drag step patches");
            graphs += graph;
            let now = content_below(&pair.fast);
            if now != below {
                tiles_changed += 1;
            }
            below = now;
        }
        // A single window compiles in full: that is faster than a patch.
        if count > 1 {
            all_graphs += graphs;
            all_steps += 30;
        }
    }
    // The held window crossed x-ray tiles, whose content below the patch redid.
    assert!(
        tiles_changed >= 10,
        "the content below x-ray tiles changed on {tiles_changed} drag steps"
    );
    // A blur that starts or stops showing behind the window is compiled in full.
    assert!(
        all_graphs > all_steps * 8 / 10,
        "{all_graphs} of {all_steps} drag steps patched the render graph"
    );
}

/// A ring that fades (its colour, frame by frame) and a window that fades (its group's opacity)
/// change nodes in place: the paint order and the render graph are patched, and equal to the
/// full walk.
#[test]
fn a_ring_or_window_fade_patches_and_draws_as_the_full_walk() {
    let (mut graphs, mut steps) = (0, 0);
    for seed in 1..=12_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x51_7cc1_b727_220a) | 1);
        let count = [10, 40][(seed % 2) as usize];
        let mut pair = new_pair(&mut rng, count);
        pair.frame(0, seed);
        let w = pair.windows[rng.below(count as u64) as usize];
        let ring = rng.chance(50);
        // Half the rings fade their heavier sides in as well (the mark of the next window).
        let heavy = rng.chance(50);
        for step in 1..=30 {
            let t = step as f32 / 30.0;
            let sides = heavy.then(|| {
                Box::new(HeavySides {
                    by: [0.0, 6.0 * t, 0.0, 2.0 * t],
                    color: LinearRgba {
                        r: 0.9,
                        g: 0.6,
                        b: 0.2,
                        a: t,
                    },
                })
            });
            if ring {
                pair.both(|s| {
                    s.get_mut(w.border).expect("in").kind = SceneNodeKind::HaloOutline {
                        color: LinearRgba {
                            r: 0.3 + 0.5 * t,
                            g: 0.5,
                            b: 0.9 - 0.5 * t,
                            a: 1.0,
                        },
                        thickness: 2.0,
                        rim_highlight: 0.0,
                        heavy: sides.clone(),
                    };
                });
            } else {
                // Not to 0: a window that stops showing changes the paint order's length.
                pair.both(|s| s.get_mut(w.group).expect("in").opacity = 1.0 - 0.8 * t);
            }
            let (patched, graph) = pair.frame(step, seed);
            assert_eq!(patched, 1, "seed {seed}, step {step}: a fade step patches");
            graphs += graph;
            steps += 1;
        }
    }
    // A fade that lets what is behind show through can change the culling and the blur: that is
    // patched as well, unless the overlay planes or the x-ray pass change with it.
    assert!(
        graphs > steps * 8 / 10,
        "{graphs} of {steps} fade steps patched the render graph"
    );
}

/// Any change, in any order: wherever the scene patches, it gives what the full walk gives, and it
/// walks in full whatever it cannot patch.
#[test]
fn random_changes_patch_or_walk_and_always_match_the_full_walk() {
    let mut patched_frames = 0;
    let mut patched_graphs = 0;
    let mut frames = 0;
    for seed in 1..=60_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
        let count = 1 + rng.below(30) as usize;
        let mut pair = new_pair(&mut rng, count);
        pair.frame(0, seed);
        for step in 1..=40 {
            // One frame may have several changes.
            for _ in 0..1 + rng.below(3) {
                if pair.windows.is_empty() {
                    pair.add_window(&mut rng);
                    continue;
                }
                let i = rng.below(pair.windows.len() as u64) as usize;
                let w = pair.windows[i];
                match rng.below(13) {
                    0..=3 => pair.move_window(i, rng.f(-60.0, 60.0), rng.f(-60.0, 60.0)),
                    4 => pair.move_parts(i, rng.f(-20.0, 20.0), rng.f(-20.0, 20.0)),
                    5 => {
                        let opacity = if rng.chance(20) { 0.0 } else { rng.f(0.2, 1.0) };
                        pair.both(|s| s.get_mut(w.group).expect("in").opacity = opacity);
                    }
                    6 => {
                        let z = rng.below(4) as i32;
                        pair.both(|s| s.get_mut(w.group).expect("in").z_index = z);
                    }
                    7 => {
                        let visible = rng.chance(50);
                        pair.both(|s| s.get_mut(w.border).expect("in").visible = visible);
                    }
                    8 => {
                        let opaque = rng.chance(50);
                        pair.next_buffer += 1;
                        let id = pair.next_buffer;
                        pair.both(|s| {
                            s.surfaces.commit_buffer(
                                w.surface,
                                Some(BufferHandle {
                                    id,
                                    width: w.outer.w as u32,
                                    height: w.outer.h as u32,
                                    opaque,
                                    generation: 1,
                                    turn: OutputTransform::Normal,
                                }),
                                vec![Rect::new(0.0, 0.0, 10.0, 10.0)],
                            );
                        });
                    }
                    9 => pair.add_window(&mut rng),
                    12 => {
                        // Heavier sides on, changed or off: the ring's kind, in place.
                        let heavy = rng.chance(70).then(|| {
                            let mut by = [0.0; 4];
                            for side in &mut by {
                                if rng.chance(50) {
                                    *side = rng.f(1.0, 8.0);
                                }
                            }
                            Box::new(HeavySides {
                                by,
                                color: LinearRgba {
                                    r: rng.f(0.0, 1.0),
                                    g: 0.5,
                                    b: 0.3,
                                    a: rng.f(0.3, 1.0),
                                },
                            })
                        });
                        pair.both(|s| {
                            s.get_mut(w.border).expect("in").kind = SceneNodeKind::HaloOutline {
                                color: LinearRgba {
                                    r: 0.3,
                                    g: 0.5,
                                    b: 0.9,
                                    a: 1.0,
                                },
                                thickness: 2.0,
                                rim_highlight: 0.0,
                                heavy: heavy.clone(),
                            };
                        });
                    }
                    10 => {
                        pair.windows.remove(i);
                        pair.both(|s| s.remove_node(w.group));
                    }
                    _ => {
                        let r = Rect::new(0.0, 0.0, rng.f(10.0, w.outer.w), rng.f(10.0, w.outer.h));
                        let cut = rng.chance(50).then_some(r);
                        pair.both(|s| s.get_mut(w.group).expect("in").clip_rect = cut);
                    }
                }
            }
            let (patched, graphs) = pair.frame(step, seed);
            patched_frames += patched.min(1);
            patched_graphs += graphs;
            frames += 1;
        }
    }
    // The test means something only when both ways were taken often.
    assert!(
        patched_frames > frames / 4 && patched_frames < frames * 9 / 10,
        "{patched_frames} of {frames} frames patched"
    );
    assert!(
        patched_graphs > frames / 5,
        "{patched_graphs} of {frames} render graphs patched"
    );
}

/// The same with GLES on llvmpipe: a drag drawn frame by frame from the patched scene, with only
/// its damage drawn again, gives the pixels the full walk gives, and those of a full redraw.
#[cfg(feature = "gles")]
#[test]
fn a_patched_drag_draws_the_pixels_of_the_full_walk_with_gles() {
    use poise_render::gles::OffscreenGlesRenderer;

    let draw = |gpu: &mut OffscreenGlesRenderer, graph: &RenderGraph, age: u8| {
        let textures = std::mem::take(&mut gpu.textures);
        let result = gpu.render_rgba_with_age(graph, &textures, age);
        gpu.textures = textures;
        result.expect("render").1
    };
    for seed in [3_u64, 11, 29] {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut pair = new_pair(&mut rng, 8);
        let gpus: Vec<OffscreenGlesRenderer> = (0..3)
            .map(|_| {
                let mut gpu =
                    OffscreenGlesRenderer::new_software_sized(1280, 720).expect("llvmpipe");
                // Each window in a colour of its own, with stripes that show a wrong place. The
                // windows opened first have the first buffer ids.
                for (i, w) in pair.windows.iter().enumerate() {
                    let (bw, bh) = (w.outer.w as u32, w.outer.h as u32);
                    let mut px = Vec::with_capacity((bw * bh * 4) as usize);
                    for y in 0..bh {
                        for x in 0..bw {
                            let stripe = (x + y) / 7 % 2 == 0;
                            let c = (i as u32 * 37 % 200) as u8 + 40;
                            px.extend_from_slice(&if stripe {
                                [c, 255 - c, 90, 255]
                            } else {
                                [20, 30, c, 255]
                            });
                        }
                    }
                    gpu.import_rgba(i as u64 + 1, bw, bh, &px).expect("upload");
                }
                gpu
            })
            .collect();
        let [mut patched_gpu, mut full_gpu, mut fresh_gpu]: [OffscreenGlesRenderer; 3] =
            gpus.try_into().ok().expect("three");
        let output = vec![OUTPUT];
        pair.frame(0, seed);
        let first = pair
            .kept
            .compile(
                &pair.fast,
                OUTPUT,
                output.clone(),
                KmsCapabilities::default(),
                None,
            )
            .clone();
        let mut graphs = 0;
        let mut last = draw(&mut patched_gpu, &first, 0);
        draw(
            &mut full_gpu,
            &RenderGraph::compile(&pair.full, OUTPUT, output.clone()),
            0,
        );
        let held = rng.below(pair.windows.len() as u64) as usize;
        for step in 1..=12 {
            pair.move_window(held, rng.f(-50.0, 50.0), rng.f(-40.0, 40.0));
            let before = pair.fast.paint_order_patches();
            pair.full.walk_paint_order_in_full();
            let _ = pair.fast.commit_damage_diff();
            let _ = pair.full.commit_damage_diff();
            assert_eq!(
                pair.fast.paint_order_patches(),
                before + 1,
                "seed {seed}, step {step}"
            );
            let fast_dirty = pair.fast.damage.take_clipped(OUTPUT);
            let full_dirty = pair.full.damage.take_clipped(OUTPUT);
            let kept = pair.kept.patches();
            let graph = pair
                .kept
                .compile(
                    &pair.fast,
                    OUTPUT,
                    fast_dirty,
                    KmsCapabilities::default(),
                    None,
                )
                .clone();
            graphs += pair.kept.patches() - kept;
            let patched = draw(&mut patched_gpu, &graph, 1);
            let full = draw(
                &mut full_gpu,
                &RenderGraph::compile(&pair.full, OUTPUT, full_dirty),
                1,
            );
            assert!(
                patched.data == full.data,
                "seed {seed}, step {step}: the full walk draws otherwise"
            );
            // The window moved, so the picture did: the buffers are drawn.
            assert!(
                patched.data != last.data,
                "seed {seed}, step {step}: nothing moved"
            );
            let redraw = draw(
                &mut fresh_gpu,
                &RenderGraph::compile(&pair.full, OUTPUT, output.clone()),
                0,
            );
            let (diff, _) = patched.diff(&redraw, 2).expect("same size");
            assert!(
                diff.diff_ratio() < 0.0005,
                "seed {seed}, step {step}: the drawn damage leaves {:.3}% of the pixels unlike a full redraw",
                diff.diff_ratio() * 100.0
            );
            last = patched;
        }
        assert!(graphs >= 6, "seed {seed}: {graphs} of 12 graphs patched");
    }
}
