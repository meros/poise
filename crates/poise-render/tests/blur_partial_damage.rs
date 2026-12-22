#![cfg(feature = "gles")]
//! A blurred or glass surface that commits small damage must look the same as a full redraw.
//!
//! The Helm (swaypplet's settings panel) is a glass layer surface: hovering a menu item commits a
//! small damaged rectangle. A partial frame draws only that rectangle again, but the blur and the
//! glass's refraction read the backdrop well beyond it, where the scene still holds the finished
//! frame (glass included), so the rectangle used to show.

use std::collections::{BTreeMap, HashMap};

use poise_math::Rect;
use poise_render::gles::OffscreenGlesRenderer;
use poise_render::{KmsCapabilities, RenderGraph, RgbaFrame};
use poise_scene::{BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState};
use poise_wm::{LayerEffects, WindowBlur};

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1280.0,
    h: 720.0,
};
/// The settings panel, and its menu down the left.
const PANEL: Rect = Rect {
    x: 260.0,
    y: 80.0,
    w: 760.0,
    h: 560.0,
};
const ITEM_H: f32 = 28.0;
const ITEM_W: f32 = 96.0;

fn item_rect(i: usize) -> Rect {
    Rect::new(
        PANEL.x + 8.0,
        PANEL.y + 12.0 + i as f32 * (ITEM_H + 4.0),
        ITEM_W,
        ITEM_H,
    )
}

/// Diagonal stripes and a hue ramp: any wrong blur source shows against them.
fn wallpaper(w: u32, h: u32) -> Vec<u8> {
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let band = ((x + y) / 9) % 2 == 0;
            let r = (x * 255 / w.max(1)) as u8;
            let g = (y * 255 / h.max(1)) as u8;
            let (r, g, b) = if band { (r, g, 230) } else { (20, 30, 40) };
            px.extend_from_slice(&[r, g, b, 255]);
        }
    }
    px
}

/// A translucent panel in the fill-key colour with a menu of items, `hovered` lit.
fn panel_buffer(w: u32, h: u32, scale: f32, hovered: usize) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let premul = |c: [u8; 3], a: f32| -> [u8; 4] {
        [
            (f32::from(c[0]) * a).round() as u8,
            (f32::from(c[1]) * a).round() as u8,
            (f32::from(c[2]) * a).round() as u8,
            (a * 255.0).round() as u8,
        ]
    };
    for y in 0..h {
        for x in 0..w {
            let lx = x as f32 / scale;
            let ly = y as f32 / scale;
            let mut c = premul([0x32, 0x30, 0x2f], 0.55);
            for i in 0..5 {
                let r = item_rect(i);
                let (ix, iy) = (lx + PANEL.x, ly + PANEL.y);
                if ix >= r.x && ix < r.right() && iy >= r.y && iy < r.bottom() {
                    c = if i == hovered {
                        premul([0xd8, 0xd2, 0xc8], 0.6)
                    } else {
                        premul([0x50, 0x4c, 0x48], 0.5)
                    };
                }
            }
            let o = ((y * w + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&c);
        }
    }
    px
}

#[derive(Clone, Copy, Debug)]
enum Glass {
    /// The owner's `layer_effects "swaypplet"`: liquid glass, droplet, thick bezel.
    OwnerSwaypplet,
    /// `layer_effects "swaypplet" "blur enable"`.
    PlainLayerBlur,
    /// A floating translucent window with the window blur (not xray).
    WindowBlur,
}

fn owner_swaypplet() -> LayerEffects {
    let mut fx = LayerEffects::default();
    fx.apply_directives(
        "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_refraction 1.56; \
         liquid_glass_dispersion 0.012; liquid_glass_samples 8; liquid_glass_reflection 0.08; \
         liquid_glass_lensing 0.05; liquid_glass_frost_radius 18; liquid_glass_photochromic 0.89; \
         liquid_glass_specular 0; liquid_glass_frost 0.35; liquid_glass_shine 4096; \
         liquid_glass_reflect_blur 0.07; liquid_glass_bezel 30; liquid_glass_thickness 150; \
         liquid_glass_fill_key #32302f; liquid_glass_fill_key_alpha 0.5",
    )
    .expect("owner directives parse");
    fx
}

struct Scene {
    scene: SceneGraph,
    panel_surface: poise_scene::SurfaceId,
    buffers: Vec<(u64, u32, u32, Vec<u8>)>,
}

fn build(glass: Glass, scale: f32) -> Scene {
    let (ow, oh) = (
        (OUTPUT.w * scale).round() as u32,
        (OUTPUT.h * scale).round() as u32,
    );
    let (pw, ph) = (
        (PANEL.w * scale).round() as u32,
        (PANEL.h * scale).round() as u32,
    );
    let mut scene = SceneGraph::new();
    let mut buffers = vec![(1, ow, oh, wallpaper(ow, oh))];
    for hovered in 0..2 {
        buffers.push((
            10 + hovered as u64,
            pw,
            ph,
            panel_buffer(pw, ph, scale, hovered),
        ));
    }

    let wall = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        wall,
        Some(BufferHandle {
            id: 1,
            width: ow,
            height: oh,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    let wall_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        OUTPUT,
    );
    scene.get_mut(wall_node).unwrap().z_index = -500;

    let panel = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        panel,
        Some(BufferHandle {
            id: 10,
            width: pw,
            height: ph,
            opaque: false,
            generation: 1,
        }),
        vec![],
    );
    // A client at a fractional scale draws physical pixels and says how big they are.
    scene
        .surfaces
        .set_viewport(panel, None, Some((PANEL.w, PANEL.h)));
    scene
        .surfaces
        .set_viewport(wall, None, Some((OUTPUT.w, OUTPUT.h)));
    match glass {
        Glass::OwnerSwaypplet | Glass::PlainLayerBlur => {
            let fx = match glass {
                Glass::OwnerSwaypplet => owner_swaypplet(),
                _ => {
                    let mut fx = LayerEffects::default();
                    fx.apply_directives("blur enable").unwrap();
                    fx
                }
            };
            scene.set_layer_effects(BTreeMap::from([("swaypplet".to_string(), fx)]));
            scene
                .surfaces
                .set_layer_namespace(panel, Some("swaypplet".to_string()));
            scene.surfaces.set_effect_shape(
                panel,
                SurfaceEffectShapeState::Explicit(vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, PANEL.w, PANEL.h),
                    radii: [16.0; 4],
                    feather: 1.0,
                }]),
            );
            let node = scene.add_node(
                scene.root,
                SceneNodeKind::LayerSurface {
                    surface: panel,
                    namespace: "swaypplet".into(),
                },
                PANEL,
            );
            scene.get_mut(node).unwrap().z_index = 800;
        }
        Glass::WindowBlur => {
            let blur = WindowBlur {
                enabled: true,
                passes: 2,
                radius: 5.0,
                noise: 0.0,
                ..WindowBlur::default()
            };
            let blur_node = scene.add_node(
                scene.root,
                SceneNodeKind::BackdropBlur {
                    surface: panel,
                    blur,
                    xray: false,
                },
                PANEL,
            );
            scene.get_mut(blur_node).unwrap().z_index = 799;
            let node = scene.add_node(
                scene.root,
                SceneNodeKind::SurfaceInstance {
                    surface: panel,
                    window: None,
                    use_frozen_snapshot: false,
                },
                PANEL,
            );
            scene.get_mut(node).unwrap().z_index = 800;
        }
    }
    Scene {
        scene,
        panel_surface: panel,
        buffers,
    }
}

fn renderer(s: &Scene) -> OffscreenGlesRenderer {
    let mut gpu = OffscreenGlesRenderer::new_software().expect("llvmpipe EGL init");
    for (id, w, h, rgba) in &s.buffers {
        gpu.import_rgba(*id, *w, *h, rgba).expect("upload");
    }
    gpu
}

fn graph(scene: &SceneGraph, scale: f32, damage: Vec<Rect>) -> RenderGraph {
    RenderGraph::compile_for_output(
        scene,
        OUTPUT,
        damage,
        KmsCapabilities {
            scale,
            ..KmsCapabilities::default()
        },
        None,
    )
}

fn hover(s: &mut Scene, scale: f32, item: usize) {
    let (pw, ph) = (
        (PANEL.w * scale).round() as u32,
        (PANEL.h * scale).round() as u32,
    );
    s.scene.surfaces.commit_buffer(
        s.panel_surface,
        Some(BufferHandle {
            id: 10 + item as u64,
            width: pw,
            height: ph,
            opaque: false,
            generation: 2 + item as u64,
        }),
        vec![],
    );
}

/// Render with the renderer's own uploads and an explicit buffer age.
fn render_aged(gpu: &mut OffscreenGlesRenderer, g: &RenderGraph, age: u8) -> (bool, RgbaFrame) {
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
    let result = gpu.render_rgba_with_age(g, &textures, age);
    gpu.textures = textures;
    let (stats, frame) = result.expect("render");
    (stats.partial_damage_active, frame)
}

fn check(glass: Glass, scale: f32) {
    let mut s = build(glass, scale);
    let mut gpu = renderer(&s);
    let render = |gpu: &mut OffscreenGlesRenderer, g: &RenderGraph, age: u8| -> RgbaFrame {
        let (partial, frame) = render_aged(gpu, g, age);
        assert_eq!(
            partial,
            age != 0,
            "{glass:?} at {scale}: age {age} must {}draw partially",
            if age == 0 { "not " } else { "" }
        );
        frame
    };
    render(&mut gpu, &graph(&s.scene, scale, vec![OUTPUT]), 0);

    // Hover the second item, then back to the first: each commit damages just those two items,
    // and the second frame starts from a scene that the first partial frame drew.
    let damage = item_rect(0).union(item_rect(1));
    for item in [1, 0, 1] {
        hover(&mut s, scale, item);
        let partial = render(&mut gpu, &graph(&s.scene, scale, vec![damage]), 1);

        let mut fresh = renderer(&s);
        let (_, full) = render_aged(&mut fresh, &graph(&s.scene, scale, vec![OUTPUT]), 0);
        let (diff, mask) = partial.diff(&full, 2).expect("same size");
        if diff.diff_ratio() >= 0.0005
            && let Some(dir) = std::env::var_os("POISE_BLUR_DAMAGE_DUMP")
        {
            let dir = std::path::PathBuf::from(dir);
            let name = format!("{glass:?}-{scale}-{item}");
            RgbaFrame::horizontal_strip(&[&partial, &full, &mask], 4, [255, 0, 255, 255])
                .save_png(dir.join(format!("{name}.png")))
                .expect("dump");
        }
        assert!(
            diff.diff_ratio() < 0.0005,
            "{glass:?} at scale {scale}, hover {item}: the partial frame differs from a full \
             redraw in {:.3}% of the pixels",
            diff.diff_ratio() * 100.0
        );
    }
}

#[test]
fn owner_swaypplet_glass_hover_matches_full_redraw() {
    for scale in [1.0, 1.5, 2.0] {
        check(Glass::OwnerSwaypplet, scale);
    }
}

#[test]
fn plain_layer_blur_hover_matches_full_redraw() {
    for scale in [1.0, 1.5, 2.0] {
        check(Glass::PlainLayerBlur, scale);
    }
}

#[test]
fn window_blur_hover_matches_full_redraw() {
    for scale in [1.0, 1.5, 2.0] {
        check(Glass::WindowBlur, scale);
    }
}
