//! How long the GPU works on each pass of an animated frame of a 2880x1800 screen at scale 2. By
//! hand only: `cargo nextest run -p poise-render --features gles,vulkan --run-ignored only
//! --no-capture gpu_passes::`.
//!
//! Frames start 120 times a second, so the GPU runs at the clock it picks for a desktop and not at
//! that of a benchmark. `POISE_PASSES_SECS` is the length of each scene.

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

/// Four tiled windows over a wallpaper. `effects`: see-through, with blur and shadows. `glass`: a
/// bar and a card of liquid glass over them, as Posture's.
fn scene(vk: &mut VulkanRenderBackend, effects: bool, glass: bool) -> SceneGraph {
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
    let mut layer = |scene: &mut SceneGraph, id, z, name: &str, shape: Option<Rect>| {
        let shown = buffer(vk, id, OUTPUT.w, OUTPUT.h, shape.is_none());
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
        let node = scene.add_node(scene.root, kind, OUTPUT);
        scene.get_mut(node).unwrap().z_index = z;
    };
    layer(&mut scene, 1, -500, "wallpaper", None);
    if glass {
        let bar = Rect::new(20.0, 8.0, 1400.0, 40.0);
        layer(&mut scene, 2, 600, "panel", Some(bar));
        let card = Rect::new(1040.0, 60.0, 380.0, 500.0);
        layer(&mut scene, 3, 700, "panel", Some(card));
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
    for (name, effects, glass) in [
        ("plain windows", false, false),
        ("blur and shadows", true, false),
        ("plain windows, glass panels", false, true),
        ("blur, shadows, glass panels", true, true),
    ] {
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
        let scene = scene(&mut vk, effects, glass);
        vk.time_passes().unwrap();
        let mut passes: Vec<(String, Vec<f64>)> = Vec::new();
        let (mut totals, mut clocks) = (Vec::new(), Vec::new());
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            let started = Instant::now();
            // A workspace that slides or a window that zooms: everything is drawn again.
            let caps = KmsCapabilities {
                scale: SCALE,
                ..KmsCapabilities::default()
            };
            let graph = RenderGraph::compile_for_output(&scene, OUTPUT, vec![OUTPUT], caps, None);
            vk.render_unread(&graph).unwrap();
            clocks.push(clock());
            let times = vk.pass_times().unwrap();
            totals.push(times.last().map_or(0.0, |t| t.2));
            passes.resize_with(times.len(), Default::default);
            for (pass, (what, from, to)) in passes.iter_mut().zip(times) {
                pass.0 = what;
                pass.1.push(to - from);
            }
            std::thread::sleep(FRAME.saturating_sub(started.elapsed()));
        }
        let over = |us: f64| totals.iter().filter(|t| **t > us).count() * 100 / totals.len();
        let (long, missed) = (over(6_000.0), over(7_800.0));
        let slowest = totals.iter().copied().fold(0.0, f64::max);
        println!(
            "\n{name}: {} frames, GPU {:.2} ms (slowest {:.2}), over 6 ms: {long} %, over 7.8 ms: {missed} %, {} MHz",
            totals.len(),
            middle(&mut totals) / 1e3,
            slowest / 1e3,
            middle(&mut clocks),
        );
        for (what, mut us) in passes {
            println!("  {:6.2} ms  {what}", middle(&mut us) / 1e3);
        }
    }
}
