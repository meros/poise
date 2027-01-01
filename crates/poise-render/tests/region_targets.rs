//! Blur and glass targets hold only the region that a frame reads (`targets::GridWindow`,
//! `targets::RegionSize`): the picture is the one a renderer that never drew before draws, while
//! glass moves and while a region grows, and moving glass makes no targets. Both renderers draw
//! every frame, and must agree on the picture and on the memory.

use crate::support::buffer;
use crate::support::worst_delta;

use crate::support::mirror;

use std::collections::BTreeMap;
use std::time::Instant;

use buffer::buffer;
use mirror::Mirror;
use poise_math::Rect;
use poise_render::gles::target_allocations;
use poise_render::png::RgbaFrame;
use poise_render::{KmsCapabilities, RenderGraph, TargetFormat};
use poise_scene::{EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState};
use poise_types::{LayerEffects, WindowBlur};
use worst_delta::worst_delta;

const W: u32 = 640;
const H: u32 = 400;
const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: W as f32,
    h: H as f32,
};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Effect {
    Blur,
    Glass,
}

/// A patterned wallpaper, so that a blur that reads the wrong place shows, and one translucent
/// window at `window` with `effect` behind it.
fn scene(effect: Effect, window: Rect) -> SceneGraph {
    let mut scene = SceneGraph::new();
    let wall = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(wall, Some(buffer(1, W, H, true)), vec![]);
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        OUTPUT,
    );
    scene.get_mut(node).unwrap().z_index = -500;

    let surface = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(surface, Some(buffer(2, 64, 64, false)), vec![]);
    let kind = match effect {
        Effect::Blur => {
            let blur = WindowBlur {
                enabled: true,
                passes: 2,
                radius: 5.0,
                // Its hash gives other values on another driver.
                noise: 0.0,
                ..WindowBlur::default()
            };
            let blur_node = scene.add_node(
                scene.root,
                SceneNodeKind::BackdropBlur {
                    surface,
                    blur,
                    xray: false,
                },
                window,
            );
            scene.get_mut(blur_node).unwrap().z_index = 9;
            SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            }
        }
        Effect::Glass => {
            let mut fx = LayerEffects::default();
            fx.apply_directives("liquid_glass enable; liquid_glass_frost 0.35")
                .expect("directives");
            scene.set_layer_effects(BTreeMap::from([("panel".to_string(), fx)]));
            scene
                .surfaces
                .set_layer_namespace(surface, Some("panel".to_string()));
            scene.surfaces.set_effect_shape(
                surface,
                SurfaceEffectShapeState::Explicit(vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, window.w, window.h),
                    radii: [16.0; 4],
                    feather: 1.0,
                }]),
            );
            SceneNodeKind::LayerSurface {
                surface,
                namespace: "panel".into(),
            }
        }
    };
    let node = scene.add_node(scene.root, kind, window);
    scene.get_mut(node).unwrap().z_index = 10;
    scene
}

fn renderer() -> Mirror {
    let mut gpu = Mirror::new_software().expect("llvmpipe and Lavapipe");
    // On a slow machine seconds pass between the two renderers' frames, and only one of them would
    // free what it has not used for a while.
    gpu.set_fixed_time(Some(Instant::now()));
    let mut wall = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            let check = ((x / 24) + (y / 24)) % 2 == 0;
            let v = if check { 220 } else { 30 };
            wall.extend_from_slice(&[v, (x * 255 / W) as u8, (y * 255 / H) as u8, 255]);
        }
    }
    gpu.import_rgba(1, W, H, &wall).expect("upload");
    gpu.import_rgba(2, 64, 64, &vec![60; 64 * 64 * 4])
        .expect("upload");
    gpu
}

/// One frame of `gpu`, by each of its renderers.
struct Drawn {
    gles: RgbaFrame,
    vulkan: RgbaFrame,
}

fn draw(gpu: &mut Mirror, scene: &SceneGraph) -> Drawn {
    let graph = RenderGraph::compile_for_output(
        scene,
        OUTPUT,
        vec![OUTPUT],
        KmsCapabilities::default(),
        None,
    );
    let gles = gpu.render_uploaded(&graph).expect("render");
    let vulkan = gpu.vulkan().render_rgba(&graph).expect("render").1;
    let memory = (gpu.backend().gpu_memory(), gpu.vulkan().gpu_memory());
    assert_eq!(memory.0.glass, memory.1.glass, "{memory:?}");
    assert_eq!(memory.0.blur_pyramid, memory.1.blur_pyramid, "{memory:?}");
    Drawn { gles, vulkan }
}

/// Targets made so far, by GLES and by Vulkan.
fn made(gpu: &mut Mirror) -> [u64; 2] {
    [target_allocations(), gpu.vulkan().target_allocations()]
}

/// One renderer keeps its targets, another gives them up before every frame: the pictures are the
/// same, so nothing that earlier frames left in the targets shows.
///
/// Returns the targets that GLES and Vulkan made after the first frame.
fn same_as_fresh(effect: Effect, windows: &[Rect]) -> [u64; 2] {
    let mut gpu = renderer();
    let mut after_first = [0; 2];
    let mut frames = Vec::new();
    for (i, &window) in windows.iter().enumerate() {
        let s = scene(effect, window);
        let start = made(&mut gpu);
        let kept = draw(&mut gpu, &s);
        if i > 0 {
            let end = made(&mut gpu);
            for k in 0..2 {
                after_first[k] += end[k] - start[k];
            }
        }
        frames.push((s, kept));
    }
    drop(gpu);
    let mut bare = renderer();
    for (i, (s, kept)) in frames.iter().enumerate() {
        let window = windows[i];
        bare.release_rebuildable().expect("release");
        for held in [bare.backend().gpu_memory(), bare.vulkan().gpu_memory()] {
            assert_eq!((held.glass, held.blur_pyramid), (0, 0), "{held:?}");
        }
        let fresh = draw(&mut bare, s);
        for (name, kept, fresh) in [
            ("GLES", &kept.gles, &fresh.gles),
            ("Vulkan", &kept.vulkan, &fresh.vulkan),
        ] {
            let delta = worst_delta(kept, fresh);
            assert!(
                delta <= 1,
                "{name} {effect:?} frame {i} at {window:?}: {delta} off a fresh renderer"
            );
        }
    }
    after_first
}

#[test]
fn moving_glass_and_blur_draw_the_same_and_make_no_targets() {
    for effect in [Effect::Glass, Effect::Blur] {
        // From the middle, where its region is largest (near an edge the output cuts it), all
        // over the output.
        let windows: Vec<Rect> = [(220.0, 140.0), (10.0, 30.0), (420.0, 260.0), (300.0, 20.0)]
            .into_iter()
            .chain((0..6).map(|i| (10.0 + i as f32 * 70.0, 270.0 - i as f32 * 45.0)))
            .map(|(x, y)| Rect::new(x, y, 200.0, 120.0))
            .collect();
        let made = same_as_fresh(effect, &windows);
        assert_eq!(made, [0; 2], "{effect:?}: moving made {made:?} targets");
    }
}

#[test]
fn a_growing_region_draws_the_same_and_makes_few_targets() {
    for effect in [Effect::Glass, Effect::Blur] {
        let windows: Vec<Rect> = (0..10)
            .map(|i| {
                let t = i as f32 / 9.0;
                Rect::new(
                    (1.0 - t) * 260.0,
                    (1.0 - t) * 160.0,
                    120.0 + t * 520.0,
                    80.0 + t * 320.0,
                )
            })
            .collect();
        let made = same_as_fresh(effect, &windows);
        // Each remake makes the three copies and both Kawase chains (five levels each) anew.
        let per_remake = 3 + 2 * 5;
        assert!(
            made.iter().all(|&n| n <= 5 * per_remake),
            "{effect:?}: growing made {made:?} targets"
        );
    }
}

#[test]
fn small_glass_holds_less_than_the_whole_output() {
    let mut gpu = renderer();
    draw(
        &mut gpu,
        &scene(Effect::Glass, Rect::new(200.0, 150.0, 120.0, 60.0)),
    );
    // `draw` checks that Vulkan holds the same.
    let memory = gpu.backend().gpu_memory();
    // Over the whole output: a sharp copy and two half-size frost copies.
    let whole = u64::from(W * H * 4) + 2 * u64::from((W / 2) * (H / 2) * 4);
    assert!(memory.glass > 0, "{memory:?}");
    assert!(memory.glass < whole, "{memory:?}");
}

/// As sessions draw, in 8 bit sRGB, and with full-size frost copies: the grid of a target is not
/// always the output's, and its size is not always even.
#[test]
fn regions_match_in_each_format_and_frost_size() {
    for (format, half_frost) in [
        (TargetFormat::Srgb8A8, true),
        (TargetFormat::Srgb8A8, false),
        (TargetFormat::Rgba16F, false),
    ] {
        let mut gpu = renderer();
        gpu.set_scene_format(format);
        gpu.set_half_frost(half_frost);
        for effect in [Effect::Glass, Effect::Blur] {
            for (x, y) in [(203.0, 151.0), (7.0, 5.0), (431.0, 277.0)] {
                draw(&mut gpu, &scene(effect, Rect::new(x, y, 181.0, 97.0)));
            }
        }
    }
}
