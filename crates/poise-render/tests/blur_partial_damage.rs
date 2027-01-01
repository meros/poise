//! A blurred or glass surface that commits small damage must look the same as a full redraw.
//!
//! The Helm (posture's settings panel) is a glass layer surface: hovering a menu item commits a
//! small damaged rectangle. A partial frame draws only that rectangle again, but the blur and the
//! glass's refraction read the backdrop well beyond it, where the scene still holds the finished
//! frame (glass included), so the rectangle used to show.

use crate::support::mirror;

use std::collections::{BTreeMap, HashMap};

use mirror::Mirror;
use poise_golden::Golden as _;
use poise_math::Rect;
use poise_render::{KmsCapabilities, RenderGraph, RgbaFrame};
use poise_scene::{BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState};
use poise_types::OutputTransform;
use poise_types::{LayerEffects, WindowBlur};

const ITEM_H: f32 = 28.0;
const ITEM_W: f32 = 96.0;

/// Item `i` of the menu down the left of the settings panel, in the panel.
fn item_rect(i: usize) -> Rect {
    Rect::new(8.0, 12.0 + i as f32 * (ITEM_H + 4.0), ITEM_W, ITEM_H)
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
                if lx >= r.x && lx < r.right() && ly >= r.y && ly < r.bottom() {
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
    /// A full `layer_effects "posture"`: liquid glass, droplet, thick bezel.
    FullPosture,
    /// `layer_effects "posture" "blur enable"`.
    PlainLayerBlur,
    /// A floating translucent window with the window blur (not xray).
    WindowBlur,
}

impl Glass {
    /// The output and the settings panel on it. Small where the effect allows it, since each pixel is
    /// drawn in software: that glass reads so far around an item that a partial frame needs a
    /// large output.
    fn place(self) -> (Rect, Rect) {
        let (output, panel) = match self {
            Self::FullPosture => ((880.0, 500.0), (100.0, 50.0, 640.0, 400.0)),
            _ => ((480.0, 300.0), (50.0, 30.0, 380.0, 240.0)),
        };
        let (x, y, w, h) = panel;
        (
            Rect::new(0.0, 0.0, output.0, output.1),
            Rect::new(x, y, w, h),
        )
    }
}

fn owner_posture() -> LayerEffects {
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
    output: Rect,
    panel: Rect,
    panel_surface: poise_types::SurfaceId,
    buffers: Vec<(u64, u32, u32, Vec<u8>)>,
}

fn build(glass: Glass, scale: f32) -> Scene {
    let (output, panel) = glass.place();
    let (ow, oh) = (
        (output.w * scale).round() as u32,
        (output.h * scale).round() as u32,
    );
    let (pw, ph) = (
        (panel.w * scale).round() as u32,
        (panel.h * scale).round() as u32,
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
            turn: OutputTransform::Normal,
        }),
        vec![],
    );
    let wall_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        output,
    );
    scene.get_mut(wall_node).unwrap().z_index = -500;

    let surface = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        surface,
        Some(BufferHandle {
            id: 10,
            width: pw,
            height: ph,
            opaque: false,
            generation: 1,
            turn: OutputTransform::Normal,
        }),
        vec![],
    );
    // A client at a fractional scale draws physical pixels and says how big they are.
    scene
        .surfaces
        .set_viewport(surface, None, Some((panel.w, panel.h)));
    scene
        .surfaces
        .set_viewport(wall, None, Some((output.w, output.h)));
    match glass {
        Glass::FullPosture | Glass::PlainLayerBlur => {
            let fx = match glass {
                Glass::FullPosture => owner_posture(),
                _ => {
                    let mut fx = LayerEffects::default();
                    fx.apply_directives("blur enable").unwrap();
                    fx
                }
            };
            scene.set_layer_effects(BTreeMap::from([("posture".to_string(), fx)]));
            scene
                .surfaces
                .set_layer_namespace(surface, Some("posture".to_string()));
            scene.surfaces.set_effect_shape(
                surface,
                SurfaceEffectShapeState::Explicit(vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, panel.w, panel.h),
                    radii: [16.0; 4],
                    feather: 1.0,
                }]),
            );
            let node = scene.add_node(
                scene.root,
                SceneNodeKind::LayerSurface {
                    surface,
                    namespace: "posture".into(),
                },
                panel,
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
                    surface,
                    blur,
                    xray: false,
                },
                panel,
            );
            scene.get_mut(blur_node).unwrap().z_index = 799;
            let node = scene.add_node(
                scene.root,
                SceneNodeKind::SurfaceInstance {
                    surface,
                    window: None,
                    use_frozen_snapshot: false,
                },
                panel,
            );
            scene.get_mut(node).unwrap().z_index = 800;
        }
    }
    Scene {
        scene,
        output,
        panel,
        panel_surface: surface,
        buffers,
    }
}

fn renderer(s: &Scene) -> Mirror {
    let mut gpu = Mirror::new_software().expect("llvmpipe EGL init");
    for (id, w, h, rgba) in &s.buffers {
        gpu.import_rgba(*id, *w, *h, rgba).expect("upload");
    }
    gpu
}

fn graph(s: &Scene, scale: f32, damage: Vec<Rect>) -> RenderGraph {
    RenderGraph::compile_for_output(
        &s.scene,
        s.output,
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
        (s.panel.w * scale).round() as u32,
        (s.panel.h * scale).round() as u32,
    );
    s.scene.surfaces.commit_buffer(
        s.panel_surface,
        Some(BufferHandle {
            id: 10 + item as u64,
            width: pw,
            height: ph,
            opaque: false,
            generation: 2 + item as u64,
            turn: OutputTransform::Normal,
        }),
        vec![],
    );
}

/// Render with the renderer's own uploads and an explicit buffer age.
fn render_aged(gpu: &mut Mirror, g: &RenderGraph, age: u8) -> (bool, RgbaFrame) {
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
    let result = gpu.render_rgba_with_age(g, &textures, age);
    gpu.textures = textures;
    let (stats, frame) = result.expect("render");
    (stats.partial_damage_active, frame)
}

fn check(glass: Glass, scale: f32) {
    let mut s = build(glass, scale);
    let mut gpu = renderer(&s);
    let render = |gpu: &mut Mirror, g: &RenderGraph, age: u8| -> RgbaFrame {
        let (partial, frame) = render_aged(gpu, g, age);
        assert_eq!(
            partial,
            age != 0,
            "{glass:?} at {scale}: age {age} must {}draw partially",
            if age == 0 { "not " } else { "" }
        );
        frame
    };
    render(&mut gpu, &graph(&s, scale, vec![s.output]), 0);

    // Hover the second item, then back to the first: each commit damages just those two items,
    // and the second frame starts from a scene that the first partial frame drew.
    let items = item_rect(0).union(item_rect(1));
    let damage = Rect::new(items.x + s.panel.x, items.y + s.panel.y, items.w, items.h);
    let partials = [1, 0, 1].map(|item| {
        hover(&mut s, scale, item);
        let partial = render(&mut gpu, &graph(&s, scale, vec![damage]), 1);

        (item, partial, graph(&s, scale, vec![s.output]))
    });
    // One after the other: at scale 2 each renderer holds some hundred megabytes.
    drop(gpu);
    let mut gpu = renderer(&s);
    for (item, partial, whole) in partials {
        let (_, full) = render_aged(&mut gpu, &whole, 0);
        let (diff, mask) = partial.diff(&full, 2).expect("same size");
        if diff.diff_ratio() >= 0.0005 {
            let name = format!("blur-damage-{glass:?}-{scale}-{item}");
            crate::support::failed::save(&name, &partial, &full, &mask);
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
fn owner_posture_glass_hover_matches_full_redraw() {
    for scale in [1.0, 1.5, 2.0] {
        check(Glass::FullPosture, scale);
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
