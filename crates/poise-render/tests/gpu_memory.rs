#![cfg(feature = "gles")]
//! What the GLES renderer holds on the GPU (docs/history/efficiency.md, landing G): blur and glass
//! targets are made when a frame first needs them, a plain blur makes no wide frost, and targets no
//! frame needs any more are freed again.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use poise_math::Rect;
use poise_render::gles::{GpuMemory, OffscreenGlesRenderer};
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState};
use poise_wm::{LayerEffects, WindowBlur};

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 640.0,
    h: 400.0,
};
const WINDOW: Rect = Rect {
    x: 100.0,
    y: 80.0,
    w: 300.0,
    h: 200.0,
};
/// One RGBA8 target at output size.
const RGBA8: u64 = 640 * 400 * 4;
/// One RGBA8 frost copy: half the width and height (the default, `set_half_frost`).
const FROST: u64 = 320 * 200 * 4;

#[derive(Clone, Copy, PartialEq)]
enum Effect {
    None,
    Blur,
    Glass,
}

fn buffer(id: u64, w: u32, h: u32, opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width: w,
        height: h,
        opaque,
        generation: 1,
    }
}

/// A wallpaper and one translucent window over it, with `effect` behind the window.
fn scene(effect: Effect) -> SceneGraph {
    let mut scene = SceneGraph::new();
    let wall = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(wall, Some(buffer(1, 640, 400, true)), vec![]);
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        OUTPUT,
    );
    scene.get_mut(node).unwrap().z_index = -500;

    let window = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(window, Some(buffer(2, 300, 200, false)), vec![]);
    match effect {
        Effect::None => {}
        Effect::Blur => {
            let blur = WindowBlur {
                enabled: true,
                passes: 2,
                radius: 5.0,
                ..WindowBlur::default()
            };
            let blur_node = scene.add_node(
                scene.root,
                SceneNodeKind::BackdropBlur {
                    surface: window,
                    blur,
                    xray: false,
                },
                WINDOW,
            );
            scene.get_mut(blur_node).unwrap().z_index = 9;
        }
        Effect::Glass => {
            let mut fx = LayerEffects::default();
            fx.apply_directives("liquid_glass enable; liquid_glass_frost 0.35")
                .expect("directives");
            scene.set_layer_effects(BTreeMap::from([("panel".to_string(), fx)]));
            scene
                .surfaces
                .set_layer_namespace(window, Some("panel".to_string()));
            scene.surfaces.set_effect_shape(
                window,
                SurfaceEffectShapeState::Explicit(vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, WINDOW.w, WINDOW.h),
                    radii: [16.0; 4],
                    feather: 1.0,
                }]),
            );
        }
    }
    let kind = if effect == Effect::Glass {
        SceneNodeKind::LayerSurface {
            surface: window,
            namespace: "panel".into(),
        }
    } else {
        SceneNodeKind::SurfaceInstance {
            surface: window,
            window: None,
            use_frozen_snapshot: false,
        }
    };
    let node = scene.add_node(scene.root, kind, WINDOW);
    scene.get_mut(node).unwrap().z_index = 10;
    scene
}

fn renderer() -> OffscreenGlesRenderer {
    let mut gpu = OffscreenGlesRenderer::new_software().expect("llvmpipe EGL init");
    gpu.import_rgba(1, 640, 400, &vec![90; 640 * 400 * 4])
        .expect("upload");
    gpu.import_rgba(2, 300, 200, &vec![60; 300 * 200 * 4])
        .expect("upload");
    gpu
}

/// Draw `scene` in full and return what the renderer holds afterwards.
fn draw(gpu: &mut OffscreenGlesRenderer, scene: &SceneGraph) -> GpuMemory {
    let graph = RenderGraph::compile_for_output(
        scene,
        OUTPUT,
        vec![OUTPUT],
        KmsCapabilities::default(),
        None,
    );
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
    let result = gpu.render_rgba_with_age(&graph, &textures, 0);
    gpu.textures = textures;
    result.expect("render");
    gpu.backend().gpu_memory()
}

#[test]
fn no_effect_makes_no_blur_targets() {
    let mut gpu = renderer();
    let memory = draw(&mut gpu, &scene(Effect::None));
    // An SDR output's scene is sRGB8, four bytes a pixel, unless a test asks for half floats.
    assert_eq!(memory.scene, RGBA8, "{memory:?}");
    assert_eq!(memory.blur_pyramid, 0, "{memory:?}");
    assert_eq!(memory.glass, 0, "{memory:?}");
}

#[test]
fn blur_makes_two_copies_and_the_pyramid_and_trim_frees_them() {
    let mut gpu = renderer();
    let memory = draw(&mut gpu, &scene(Effect::Blur));
    assert!(memory.blur_pyramid > 0, "{memory:?}");
    // sharp and a half-size frost, each holding only the region the blur reads; the wide frost
    // is glass's alone.
    assert!(
        memory.glass > 0 && memory.glass < RGBA8 + FROST,
        "{memory:?}"
    );

    // Still in use: a trim that keeps what was used in the last minute frees nothing.
    gpu.backend
        .trim(&mut gpu.renderer, Duration::from_secs(60))
        .expect("trim");
    assert_eq!(gpu.backend().gpu_memory(), memory);

    std::thread::sleep(Duration::from_millis(5));
    gpu.backend
        .trim(&mut gpu.renderer, Duration::ZERO)
        .expect("trim");
    let trimmed = gpu.backend().gpu_memory();
    assert_eq!(trimmed.blur_pyramid, 0, "{trimmed:?}");
    assert_eq!(trimmed.glass, 0, "{trimmed:?}");
    assert_eq!(trimmed.scene, memory.scene, "the scene target stays");

    // Drawn again, the blur makes what it needs again.
    let again = draw(&mut gpu, &scene(Effect::Blur));
    assert_eq!(again.glass, memory.glass, "{again:?}");
}

#[test]
fn glass_makes_the_wide_frost_too() {
    let mut gpu = renderer();
    let memory = draw(&mut gpu, &scene(Effect::Glass));
    let blur_only = draw(&mut renderer(), &scene(Effect::Blur)).glass;
    assert!(
        memory.glass > blur_only,
        "{memory:?}, a blur alone {blur_only}"
    );
    assert!(memory.glass < RGBA8 + 2 * FROST, "{memory:?}");
    assert!(memory.blur_pyramid > 0, "{memory:?}");
}
