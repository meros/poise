//! How long the GPU works on each pass of an animated frame of a 2880x1800 screen at scale 2. By
//! hand only: `cargo nextest run -p poise-render --features gles,vulkan --run-ignored only
//! --no-capture gpu_passes::`.
//!
//! Frames start at the refreshes of a pretended 120 Hz screen, so the GPU runs at the clock it picks
//! for a desktop and not at that of a benchmark. "By the screen": a frame that is late for a refresh
//! holds the next one back until the one after, as when each is begun at a flip. "Ahead": the next is
//! begun at once. `POISE_PASSES_SECS` is the length of each part.

use std::time::{Duration, Instant};

use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_math::Rect;
use poise_render::{KmsCapabilities, RenderGraph, VulkanDevicePreference, VulkanRenderBackend};
use poise_scene::{BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState};
use poise_testkit::LookRig;
use poise_types::WindowBlur;
use poise_wm::{LayerEffects, SplitOrientation, WindowShadow, WmCommand, WmState};

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1440.0,
    h: 900.0,
};
const SCALE: f32 = 2.0;
const FRAME: Duration = Duration::from_micros(8_333);
/// A frame must be done this long before its refresh.
const BLANK: Duration = Duration::from_micros(520);
const BAR: Rect = Rect {
    x: 0.0,
    y: 862.0,
    w: 1440.0,
    h: 38.0,
};

#[derive(Clone, Copy, PartialEq)]
enum Glass {
    None,
    /// A picture as large as the bar.
    Bar,
    /// The bar, and a card in a see-through picture as large as the screen, as of a launcher.
    Panel,
}

fn buffer(vk: &mut VulkanRenderBackend, id: u64, w: f32, h: f32, opaque: bool) -> BufferHandle {
    let (width, height) = ((w * SCALE).round() as u32, (h * SCALE).round() as u32);
    let alpha = if opaque { 255 } else { 153 };
    let pixels: Vec<u8> = (0..width * height)
        .flat_map(|i| [(i % 151) as u8, (i / width % 149) as u8, 90, alpha])
        .collect();
    vk.import_rgba8(id, width, height, &pixels, opaque).unwrap();
    BufferHandle {
        id,
        width,
        height,
        opaque,
        generation: 1,
    }
}

/// Four tiled windows over a wallpaper. `effects`: see-through, with blur and shadows. `glass`: liquid
/// glass over them, as Posture's.
fn scene(vk: &mut VulkanRenderBackend, effects: bool, glass: Glass) -> SceneGraph {
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", OUTPUT, SCALE);
    wm.set_gaps(8.0, 4.0);
    let mut windows = vec![wm.open_window("a", "a").0, wm.open_window("b", "b").0];
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    windows.push(wm.open_window("c", "c").0);
    windows.push(wm.open_window("d", "d").0);
    let mut fx = LayerEffects::default();
    fx.apply_directives(
        "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_refraction 1.56; \
         liquid_glass_lensing 0.05; liquid_glass_dispersion 0.012; liquid_glass_samples 8; \
         liquid_glass_frost_radius 18; liquid_glass_frost 0.35; liquid_glass_bezel 18; \
         liquid_glass_thickness 150; liquid_glass_reflection 0.08; \
         liquid_glass_reflect_blur 0.07; liquid_glass_specular 0; liquid_glass_shine 4096",
    )
    .unwrap();
    wm.layer_effects.insert("panel".to_string(), fx);
    let mut scene = SceneGraph::new();
    let mut look = LookRig::new(ReconcilerConfig {
        corner_radius: 14.0,
        animate_layout: false,
        blur: WindowBlur {
            enabled: effects,
            passes: 1,
            ..WindowBlur::default()
        },
        edge: EdgeStyle {
            shadows: effects,
            shadow: effects.then(|| WindowShadow {
                enabled: true,
                ..WindowShadow::default()
            }),
            ..EdgeStyle::default()
        },
        ..ReconcilerConfig::default()
    });
    look.reconcile(&wm, &mut scene, 0);
    for (i, &window) in windows.iter().enumerate() {
        let r = wm.window_rect(window).unwrap();
        let shown = buffer(vk, 10 + i as u64, r.w, r.h, !effects);
        let surface = look.surface_for_window(window).unwrap();
        scene.surfaces.commit_buffer(surface, Some(shown), vec![]);
    }
    let mut layer = |scene: &mut SceneGraph, id, z, name: &str, at: Rect, shape: Option<Rect>| {
        let shown = buffer(vk, id, at.w, at.h, shape.is_none());
        let surface = scene.surfaces.create_surface();
        let namespace = Some(name.to_string());
        scene.surfaces.set_layer_namespace(surface, namespace);
        if let Some(rect) = shape {
            let shape = EffectShape {
                rect,
                radii: [18.0; 4],
                feather: 1.5,
            };
            let shapes = SurfaceEffectShapeState::Explicit(vec![shape]);
            scene.surfaces.set_effect_shape(surface, shapes);
        }
        scene.surfaces.commit_buffer(surface, Some(shown), vec![]);
        let kind = SceneNodeKind::LayerSurface {
            surface,
            namespace: name.to_string(),
        };
        let node = scene.add_node(scene.root, kind, at);
        scene.get_mut(node).unwrap().z_index = z;
    };
    layer(&mut scene, 1, -500, "wallpaper", OUTPUT, None);
    if glass != Glass::None {
        let shape = Rect::new(8.0, 2.0, BAR.w - 16.0, BAR.h - 4.0);
        layer(&mut scene, 2, 600, "panel", BAR, Some(shape));
    }
    if glass == Glass::Panel {
        let card = Rect::new(1040.0, 60.0, 380.0, 500.0);
        layer(&mut scene, 3, 700, "panel", OUTPUT, Some(card));
    }
    scene
}

/// The GPU's clock in MHz, where Intel's `xe` tells it.
fn clock() -> f64 {
    std::fs::read_to_string("/sys/class/drm/card0/device/tile0/gt0/freq0/act_freq")
        .ok()
        .and_then(|mhz| mhz.trim().parse().ok())
        .unwrap_or(0.0)
}

fn middle(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn an_animated_frame_pass_by_pass() {
    let secs = std::env::var("POISE_PASSES_SECS").map_or(6, |s| s.parse().unwrap());
    for (name, effects, glass, ahead) in [
        ("blur, shadows, bar; by the screen", true, Glass::Bar, false),
        ("blur, shadows, bar; ahead", true, Glass::Bar, true),
        (
            "the same and a panel; by the screen",
            true,
            Glass::Panel,
            false,
        ),
        ("the same and a panel; ahead", true, Glass::Panel, true),
        ("plain windows; by the screen", false, Glass::None, false),
    ] {
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
        let scene = scene(&mut vk, effects, glass);
        vk.time_passes().unwrap();
        let mut passes: Vec<(String, Vec<f64>)> = Vec::new();
        let (mut totals, mut clocks) = (Vec::new(), Vec::new());
        let mut begin = Instant::now() + FRAME * 60;
        let mut warm = 60;
        let until = begin + Duration::from_secs(secs);
        while Instant::now() < until {
            // A workspace that slides or a window that zooms: everything is drawn again.
            let caps = KmsCapabilities {
                scale: SCALE,
                ..KmsCapabilities::default()
            };
            let graph = RenderGraph::compile_for_output(&scene, OUTPUT, vec![OUTPUT], caps, None);
            vk.render_unread(&graph).unwrap();
            let times = vk.pass_times().unwrap();
            if warm > 0 {
                // Pipelines and images are made in the first frames.
                warm -= 1;
                begin = Instant::now();
                std::thread::sleep(FRAME / 2);
                continue;
            }
            clocks.push(clock());
            totals.push(times.last().map_or(0.0, |t| t.2));
            passes.resize_with(times.len(), Default::default);
            for (pass, (what, from, to)) in passes.iter_mut().zip(times) {
                pass.0 = what;
                pass.1.push(to - from);
            }
            // The refresh that shows it.
            let mut next = begin + FRAME;
            if !ahead {
                while Instant::now() + BLANK > next {
                    next += FRAME;
                }
            }
            begin = next.max(Instant::now());
            std::thread::sleep(begin.saturating_duration_since(Instant::now()));
        }
        let over = |us: f64| totals.iter().filter(|t| **t > us).count() * 100 / totals.len();
        let (long, missed) = (over(6_000.0), over(7_800.0));
        let slowest = totals.iter().copied().fold(0.0, f64::max);
        println!(
            "\n{name}: {} frames/s, GPU {:.2} ms (slowest {:.2}), over 6 ms: {long} %, over 7.8 ms: {missed} %, {} MHz",
            totals.len() as u64 / secs,
            middle(&mut totals) / 1e3,
            slowest / 1e3,
            middle(&mut clocks),
        );
        for (what, mut us) in passes {
            println!("  {:6.2} ms  {what}", middle(&mut us) / 1e3);
        }
    }
}

/// An animation of 300 ms that starts on a desktop at rest, ten times: how long each of its frames
/// takes, and the clock the GPU has by then.
#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn an_animation_from_rest_frame_by_frame() {
    for (name, glass, ahead) in [
        ("bar; by the screen", Glass::Bar, false),
        ("bar; ahead", Glass::Bar, true),
        ("bar and panel; by the screen", Glass::Panel, false),
        ("bar and panel; ahead", Glass::Panel, true),
    ] {
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
        let scene = scene(&mut vk, true, glass);
        vk.time_passes().unwrap();
        // For each refresh of the animation: GPU time and clock of the frame begun in it.
        let mut at: Vec<(Vec<f64>, Vec<f64>)> = vec![Default::default(); 36];
        for round in 0..11 {
            std::thread::sleep(Duration::from_millis(700));
            let start = Instant::now();
            let mut begin = start;
            while begin < start + FRAME * 36 {
                let caps = KmsCapabilities {
                    scale: SCALE,
                    ..KmsCapabilities::default()
                };
                let graph =
                    RenderGraph::compile_for_output(&scene, OUTPUT, vec![OUTPUT], caps, None);
                vk.render_unread(&graph).unwrap();
                let us = vk.pass_times().unwrap().last().map_or(0.0, |t| t.2);
                // The first round makes the pipelines.
                if round > 0 {
                    let refresh = (begin - start).as_micros() / FRAME.as_micros();
                    let refresh = &mut at[(refresh as usize).min(35)];
                    refresh.0.push(us);
                    refresh.1.push(clock());
                }
                let mut next = begin + FRAME;
                while !ahead && Instant::now() + BLANK > next {
                    next += FRAME;
                }
                begin = next.max(Instant::now());
                std::thread::sleep(begin.saturating_duration_since(Instant::now()));
            }
        }
        let frames: usize = at.iter().map(|(us, _)| us.len()).sum();
        println!(
            "\n{name}: {:.0} % of the refreshes got a frame",
            frames as f64 / 3.6
        );
        for (i, (us, mhz)) in at.iter_mut().enumerate().filter(|(_, a)| !a.0.is_empty()) {
            println!(
                "  {:4.0} ms: GPU {:5.2} ms, {:4.0} MHz, {} of 10",
                i as f64 * 8.333,
                middle(us) / 1e3,
                middle(mhz),
                us.len()
            );
        }
    }
}
