//! The wallpaper is not drawn where a tiled window's blurred copy of it covers it. The picture must
//! be the same to the bit as with all of it drawn, on SDR and HDR outputs. Glass blurs
//! only a margin around it, which must look as with all of the output blurred.

use std::collections::BTreeMap;
use std::sync::Arc;

use poise_math::{ColorDescription, LinearRgba, Mat4, Rect, Squircle, Srgba};
use poise_render::{
    CaptureLook, KmsCapabilities, RenderGraph, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{
    BufferHandle, EffectShape, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceEffectShapeState,
    SurfaceId,
};
use poise_types::WindowBlur;
use poise_wm::LayerEffects;

const OUT: Rect = Rect::new(0.0, 0.0, 640.0, 400.0);
const BAR: Rect = Rect::new(0.0, 362.0, 640.0, 38.0);
const LEFT: Rect = Rect::new(8.0, 8.0, 308.0, 346.0);
const RIGHT: Rect = Rect::new(324.0, 8.0, 308.0, 346.0);
const FLOATING: Rect = Rect::new(210.0, 110.0, 220.0, 160.0);
const OWNERS: &str = "liquid_glass_surface droplet; liquid_glass_frost_radius 18; \
    liquid_glass_frost 0.35; liquid_glass_bezel 18; liquid_glass_thickness 84; \
    liquid_glass_reflection 0.08; liquid_glass_reflect_blur 0.07";
const SEE_THROUGH: u64 = 1;
const BAR_PIXELS: u64 = 2;
const PICTURE: u64 = 3;

/// Sharp stripes and a ramp, so that a pixel of it that is missing or drawn twice shows.
fn picture(w: u32, h: u32, alpha: u8) -> Vec<u8> {
    let shade = |v: u32| (v * u32::from(alpha) / 255) as u8;
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let stripe = if (x + y) / 5 % 2 == 0 { 230 } else { 40 };
            [shade(x * 255 / w), shade(y * 255 / h), shade(stripe), alpha]
        })
        .collect()
}

fn backend(draws_hidden: bool, layer: bool) -> VulkanRenderBackend {
    let mut gpu = VulkanRenderBackend::new_validated(VulkanDevicePreference::Software).unwrap();
    gpu.set_draws_hidden(draws_hidden);
    for (id, w, h, alpha) in [
        (SEE_THROUGH, 308, 346, 150),
        (BAR_PIXELS, 640, 38, 90),
        (PICTURE, 640, 400, 255),
    ] {
        gpu.import_rgba8(id, w, h, &picture(w, h, alpha), false)
            .unwrap();
    }
    if !layer {
        gpu.set_wallpaper_rgba(Some((640, 400, &picture(640, 400, 255))))
            .unwrap();
    }
    gpu
}

struct Stage {
    scene: SceneGraph,
    scale: f32,
    color: ColorDescription,
    /// Night light, where Poise and not the screen applies it.
    ramp: Option<Arc<[u16]>>,
}

impl Stage {
    /// With `layer`, the wallpaper is a program's layer surface, with a see-through one over it.
    fn new(layer: bool, scale: f32, color: ColorDescription) -> Self {
        let scene = SceneGraph::new();
        let mut stage = Self {
            scene,
            scale,
            color,
            ramp: None,
        };
        if layer {
            for (id, rect, z) in [
                (PICTURE, OUT, -500),
                (SEE_THROUGH, Rect::new(200.0, 60.0, 260.0, 220.0), -400),
            ] {
                let surface = stage.surface(id, rect);
                let kind = SceneNodeKind::LayerSurface {
                    surface,
                    namespace: "wallpaper".into(),
                };
                let node = stage.scene.add_node(stage.scene.root, kind, rect);
                stage.scene.get_mut(node).unwrap().z_index = z;
            }
        }
        stage
    }

    fn surface(&mut self, id: u64, rect: Rect) -> SurfaceId {
        let (width, height) = match id {
            SEE_THROUGH => (308, 346),
            BAR_PIXELS => (640, 38),
            _ => (640, 400),
        };
        let buffer = BufferHandle {
            id,
            width,
            height,
            opaque: id == PICTURE,
            generation: 1,
        };
        let surfaces = &mut self.scene.surfaces;
        let surface = surfaces.create_surface();
        surfaces.commit_buffer(surface, Some(buffer), vec![]);
        surfaces.set_viewport(surface, None, Some((rect.w, rect.h)));
        surface
    }

    fn window(&mut self, rect: Rect, xray: bool) -> Vec<SceneNodeId> {
        let surface = self.surface(SEE_THROUGH, rect);
        let blur = WindowBlur {
            enabled: true,
            passes: 1,
            ..WindowBlur::default()
        };
        let kinds = [
            SceneNodeKind::WindowShadow {
                color: Srgba::new(0.0, 0.0, 0.0, 0.5),
                blur_radius: 20.0,
                offset: [0.0, 4.0],
            },
            SceneNodeKind::BackdropBlur {
                surface,
                blur,
                xray,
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
        let nodes: Vec<_> = kinds
            .into_iter()
            .map(|kind| {
                let node = self.scene.add_node(self.scene.root, kind, rect);
                self.scene.get_mut(node).unwrap().clip = Some(Squircle::smooth(14.0));
                node
            })
            .collect();
        self.place(&nodes, rect, 1.0);
        nodes
    }

    fn place(&mut self, window: &[SceneNodeId], rect: Rect, opacity: f32) {
        for (i, id) in window.iter().enumerate() {
            let node = self.scene.get_mut(*id).unwrap();
            node.opacity = opacity;
            node.local_rect = if i == 0 {
                let r = rect.expand(20.0);
                Rect::new(r.x, r.y + 4.0, r.w, r.h)
            } else {
                rect
            };
        }
    }

    /// The owner's bar: glass whose edge bends what is behind it.
    fn bar(&mut self) {
        self.glass(BAR, 12.0, OWNERS);
    }

    /// `material`: the directives that differ from one glass to another.
    fn glass(&mut self, at: Rect, radius: f32, material: &str) {
        let mut look = LayerEffects::default();
        look.apply_directives(&format!(
            "liquid_glass enable; liquid_glass_refraction 1.56; liquid_glass_samples 8; {material}"
        ))
        .unwrap();
        self.scene
            .set_layer_effects(BTreeMap::from([("posture".to_string(), look)]));
        let surface = self.surface(BAR_PIXELS, at);
        let surfaces = &mut self.scene.surfaces;
        surfaces.set_layer_namespace(surface, Some("posture".to_string()));
        surfaces.set_effect_shape(
            surface,
            SurfaceEffectShapeState::Explicit(vec![EffectShape {
                rect: Rect::new(0.0, 0.0, at.w, at.h),
                radii: [radius; 4],
                feather: 1.0,
            }]),
        );
        let kind = SceneNodeKind::LayerSurface {
            surface,
            namespace: "posture".into(),
        };
        let node = self.scene.add_node(self.scene.root, kind, at);
        self.scene.get_mut(node).unwrap().z_index = 800;
    }

    fn graph(&self, damage: Vec<Rect>) -> RenderGraph {
        let caps = KmsCapabilities {
            direct_scanout_enabled: false,
            output_color: self.color.clone(),
            scale: self.scale,
            sdr_ramp: self.ramp.clone(),
            ..KmsCapabilities::default()
        };
        RenderGraph::compile_for_output(&self.scene, OUT, damage, caps, None)
    }
}

fn outputs() -> [ColorDescription; 2] {
    [
        ColorDescription::default(),
        ColorDescription::hdr10_bt2020_pq(800.0, 203.0),
    ]
}

/// One that draws all, and one that leaves out what is hidden.
fn backends(layer: bool) -> [VulkanRenderBackend; 2] {
    [true, false].map(|draws_hidden| backend(draws_hidden, layer))
}

/// Draws `stage` whole both ways and returns the share of the wallpaper that was left out.
#[track_caller]
fn same_picture(stage: &Stage, gpus: &mut [VulkanRenderBackend; 2]) -> f32 {
    let graph = stage.graph(vec![OUT]);
    let [(_, all), (stats, some)] = gpus.each_mut().map(|gpu| {
        // The first frame makes the blur that the next ones keep.
        gpu.render_hdr(&graph).unwrap();
        let frame = gpu.render_hdr(&graph).unwrap();
        assert_eq!(gpu.validation_messages(), Some(0));
        frame
    });
    let wrong = all
        .rgba_f32
        .chunks_exact(4)
        .zip(some.rgba_f32.chunks_exact(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| (i as u32 % all.width, i as u32 / all.width))
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "{} pixels differ, the first at {:?}",
        wrong.len(),
        wrong[0]
    );
    stats.hidden_pixels as f32 / (all.width * all.height) as f32
}

#[test]
fn tiled_windows_with_a_glass_bar() {
    for layer in [false, true] {
        let mut gpus = backends(layer);
        for color in outputs() {
            for scale in [1.0, 1.5] {
                let mut stage = Stage::new(layer, scale, color.clone());
                stage.window(LEFT, true);
                stage.window(RIGHT, true);
                stage.bar();
                let share = same_picture(&stage, &mut gpus);
                assert!(share > 0.7, "only {share} left out at {scale}");
            }
        }
    }
}

#[test]
fn a_floating_window_blurs_what_is_really_below() {
    for layer in [false, true] {
        let mut gpus = backends(layer);
        for color in outputs() {
            let mut stage = Stage::new(layer, 1.0, color.clone());
            stage.window(LEFT, true);
            stage.window(RIGHT, true);
            stage.window(FLOATING, false);
            stage.bar();
            assert!(same_picture(&stage, &mut gpus) > 0.7);

            let mut stage = Stage::new(layer, 1.0, color.clone());
            stage.window(FLOATING, false);
            stage.window(RIGHT, true);
            assert_eq!(same_picture(&stage, &mut gpus), 0.0);
        }
    }
}

/// Opening, moving at fractions of a pixel and closing, drawn as a screen does: only the damage.
#[test]
fn every_frame_of_an_animation() {
    for layer in [false, true] {
        let [mut all, mut some] = backends(layer);
        for color in outputs() {
            let mut stage = Stage::new(layer, 1.5, color.clone());
            let still = stage.window(LEFT, true);
            let moving = stage.window(RIGHT, true);
            stage.bar();
            let _ = stage.scene.commit_damage_diff();
            for gpu in [&mut all, &mut some] {
                gpu.render_rgba(&stage.graph(vec![OUT])).unwrap();
            }
            let (mut hidden, mut partial) = (0, 0);
            for i in 0..16 {
                let t = i as f32 / 15.0;
                let grow = |r: Rect| r.expand(-20.0 * (1.0 - t));
                match i {
                    0..8 => stage.place(&moving, grow(RIGHT), t),
                    _ => {
                        let x = RIGHT.x - 7.3 * (i - 7) as f32;
                        stage.place(&moving, Rect::new(x, RIGHT.y, RIGHT.w, RIGHT.h), 1.0);
                        let w = LEFT.w - 7.3 * (i - 7) as f32;
                        stage.place(&still, Rect::new(LEFT.x, LEFT.y, w, LEFT.h), 1.0);
                    }
                }
                let damage = stage.scene.commit_damage_diff();
                let graph = stage.graph(damage);
                let (_, want) = all.render_rgba_with_age(&graph, 1).unwrap();
                let (stats, got) = some.render_rgba_with_age(&graph, 1).unwrap();
                assert!(want.data == got.data, "frame {i} differs, layer {layer}");
                hidden += usize::from(stats.hidden_pixels > 0);
                partial += usize::from(stats.partial_damage_active);
            }
            assert!(hidden > 6, "the wallpaper was cut in {hidden} frames");
            assert!(partial > 6, "only {partial} partial frames");
        }
    }
}

#[test]
fn half_off_the_screen_faded_zoomed_and_at_night() {
    let warm: Vec<u16> = [1.0_f32, 0.8, 0.5]
        .into_iter()
        .flat_map(|c| (0..256).map(move |i| (i as f32 * 257.0 * c) as u16))
        .collect();
    for layer in [false, true] {
        let mut gpus = backends(layer);
        for color in outputs() {
            let mut stage = Stage::new(layer, 1.0, color.clone());
            stage.ramp = color.is_hdr().then(|| warm.clone().into());
            let left = stage.window(LEFT, true);
            let right = stage.window(RIGHT, true);
            stage.bar();
            assert!(same_picture(&stage, &mut gpus) > 0.7);

            // Out over the left edge and the top.
            stage.place(&left, Rect::new(-150.3, 40.7, LEFT.w, LEFT.h), 1.0);
            stage.place(&right, Rect::new(170.2, -90.0, RIGHT.w, RIGHT.h), 1.0);
            assert!(same_picture(&stage, &mut gpus) > 0.3);
            // A tile over another one shows what is really below it.
            stage.place(&right, Rect::new(100.2, -90.0, RIGHT.w, RIGHT.h), 1.0);
            same_picture(&stage, &mut gpus);

            // A window that fades hides nothing. The other one still does.
            stage.place(&left, LEFT, 1.0);
            stage.place(&right, RIGHT, 0.6);
            let share = same_picture(&stage, &mut gpus);
            assert!((0.3..0.5).contains(&share), "{share}");

            // As in the overview.
            stage.place(&right, RIGHT, 1.0);
            for id in left.iter().chain(&right) {
                stage.scene.get_mut(*id).unwrap().transform = Mat4::scale(0.61, 0.61, 1.0);
            }
            same_picture(&stage, &mut gpus);
        }
    }
}

/// A screenshot or a shared screen.
#[test]
fn captures() {
    for layer in [false, true] {
        let mut gpus = backends(layer);
        for color in outputs() {
            let mut stage = Stage::new(layer, 1.0, color);
            stage.window(LEFT, true);
            stage.window(RIGHT, true);
            stage.bar();
            let graph = stage.graph(vec![OUT]);
            for (wallpaper, clear_color) in [
                (true, LinearRgba::BLACK),
                (false, LinearRgba::new(0.0, 0.0, 0.0, 0.0)),
            ] {
                let look = CaptureLook {
                    clear_color,
                    wallpaper,
                    size: (640, 400),
                };
                let [all, some] = gpus.each_mut().map(|gpu| {
                    gpu.render_rgba(&graph).unwrap();
                    gpu.capture_rgba(&graph, look).unwrap();
                    gpu.capture_rgba(&graph, look).unwrap().1
                });
                assert!(all.data == some.data, "wallpaper {wallpaper}, {layer}");
            }
        }
    }
}

/// Glass in the middle of sharp stripes: what it bends, reflects and blurs is all within its margin.
/// The blur of another region rounds a pixel here and there one step of 8 bits differently.
#[test]
fn glass_shows_the_same_with_a_small_margin() {
    let mut gpus = backends(true);
    gpus[0].set_blurs_all(true);
    let card = Rect::new(250.0, 170.0, 120.0, 60.0);
    for material in [
        OWNERS,
        // A strong mirror at a wide rim.
        "liquid_glass_surface convex_squircle; liquid_glass_frost_radius 6; \
         liquid_glass_bezel 40; liquid_glass_thickness 200; liquid_glass_reflection 1; \
         liquid_glass_reflect_blur 0",
        // All frost, and a thin rim.
        "liquid_glass_surface droplet; liquid_glass_frost_radius 12; liquid_glass_frost 1; \
         liquid_glass_bezel 1; liquid_glass_thickness 150; liquid_glass_reflection 1",
        // Hardly any blur: its taps are still some pixels apart.
        "liquid_glass_surface droplet; liquid_glass_frost_radius 1; liquid_glass_frost 1; \
         liquid_glass_bezel 1; liquid_glass_thickness 60; liquid_glass_reflection 1; \
         liquid_glass_reflect_blur 1",
    ] {
        for color in outputs() {
            for (scale, radius) in [(1.0, 0.0), (2.0, 30.0)] {
                let mut stage = Stage::new(true, scale, color.clone());
                stage.glass(card, radius, material);
                let graph = stage.graph(vec![OUT]);
                let [all, some] = gpus.each_mut().map(|gpu| {
                    // The first frame finds out how large the targets must be.
                    gpu.render_hdr(&graph).unwrap();
                    gpu.render_hdr(&graph).unwrap().1.rgba_f32
                });
                let off = all.iter().zip(&some).map(|(a, b)| (a - b).abs());
                let most = off.fold(0.0, f32::max);
                assert!(most <= 1.1 / 255.0, "off by {most} at {scale}: {material}");
            }
        }
    }
}

/// Inside a large panel one tap stands for all colours.
#[test]
fn the_inside_of_a_large_panel_looks_as_with_all_its_colours() {
    let mut gpus = backends(true);
    gpus[0].set_blurs_all(true);
    let panel = Rect::new(40.0, 30.0, 560.0, 340.0);
    let material = "liquid_glass_surface droplet; liquid_glass_dispersion 0.012; \
        liquid_glass_frost_radius 18; liquid_glass_frost 0.35; liquid_glass_bezel 18; \
        liquid_glass_thickness 150; liquid_glass_reflection 0.08; liquid_glass_lensing 0.05; \
        liquid_glass_photochromic 0.89";
    for color in outputs() {
        let mut stage = Stage::new(true, 2.0, color);
        stage.glass(panel, 18.0, material);
        let graph = stage.graph(vec![OUT]);
        let [all, some] = gpus.each_mut().map(|gpu| {
            gpu.render_hdr(&graph).unwrap();
            gpu.render_hdr(&graph).unwrap().1.rgba_f32
        });
        let off = all.iter().zip(&some).map(|(a, b)| (a - b).abs());
        let most = off.fold(0.0, f32::max);
        assert!(most <= 2.1 / 255.0, "off by {most}");
    }
}
