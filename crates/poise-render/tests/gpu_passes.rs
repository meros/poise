//! How long the GPU works on each pass of an animated frame of a 2880x1800 screen at scale 2. By
//! hand only: `cargo nextest run -p poise-render --features gles,vulkan --run-ignored only
//! --no-capture gpu_passes::`.
//!
//! Frames start at the refreshes of a pretended 120 Hz screen, so the GPU runs at the clock it picks
//! for a desktop and not at that of a benchmark. A frame that is late for a refresh holds the next
//! one back until the one after. `POISE_PASSES_SECS` is the length of each part.
//!
//! The parts with and without the wallpaper behind the windows take turns, as the clock of a laptop's
//! GPU depends on what the processor does.

use std::time::{Duration, Instant};

use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_math::{ColorDescription, Rect};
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

/// Four tiled see-through windows with blur over a wallpaper. `floating`: one more, which casts a
/// shadow and blurs what is really below. `glass`: liquid glass over them, as Posture's.
fn scene(vk: &mut VulkanRenderBackend, floating: bool, glass: Glass) -> SceneGraph {
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", OUTPUT, SCALE);
    wm.set_gaps(8.0, 4.0);
    let mut windows = vec![wm.open_window("a", "a").0, wm.open_window("b", "b").0];
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    windows.push(wm.open_window("c", "c").0);
    windows.push(wm.open_window("d", "d").0);
    if floating {
        windows.push(wm.open_window("e", "e").0);
        wm.apply(WmCommand::SetFloating(true));
    }
    // Posture's bar is thinner glass than its cards.
    for (name, thickness) in [("bar", 84), ("panel", 150)] {
        let mut fx = LayerEffects::default();
        fx.apply_directives(&format!(
            "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_refraction 1.56; \
             liquid_glass_lensing 0.05; liquid_glass_dispersion 0.012; liquid_glass_samples 8; \
             liquid_glass_frost_radius 18; liquid_glass_frost 0.35; liquid_glass_bezel 18; \
             liquid_glass_thickness {thickness}; liquid_glass_reflection 0.08; \
             liquid_glass_reflect_blur 0.07; liquid_glass_specular 0; liquid_glass_shine 4096"
        ))
        .unwrap();
        wm.layer_effects.insert(name.to_string(), fx);
    }
    let mut scene = SceneGraph::new();
    let mut look = LookRig::new(ReconcilerConfig {
        corner_radius: 14.0,
        animate_layout: false,
        blur: WindowBlur {
            enabled: true,
            passes: 1,
            ..WindowBlur::default()
        },
        edge: EdgeStyle {
            shadows: true,
            shadow: Some(WindowShadow {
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
        let shown = buffer(vk, 10 + i as u64, r.w, r.h, false);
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
    let shape = Rect::new(8.0, 2.0, BAR.w - 16.0, BAR.h - 4.0);
    layer(&mut scene, 2, 600, "bar", BAR, Some(shape));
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

/// One way to draw, and what its frames took.
struct Part {
    vk: VulkanRenderBackend,
    passes: Vec<(String, Vec<f64>)>,
    totals: Vec<f64>,
    clocks: Vec<f64>,
}

impl Part {
    fn draw(&mut self, scene: &SceneGraph, color: &ColorDescription) -> Vec<(String, f64, f64)> {
        // A workspace that slides or a window that zooms: everything is drawn again.
        let caps = KmsCapabilities {
            scale: SCALE,
            output_color: color.clone(),
            ..KmsCapabilities::default()
        };
        let graph = RenderGraph::compile_for_output(scene, OUTPUT, vec![OUTPUT], caps, None);
        self.vk.render_unread(&graph).unwrap();
        self.vk.pass_times().unwrap()
    }

    fn run(&mut self, scene: &SceneGraph, color: &ColorDescription, time: Duration) {
        let mut begin = Instant::now();
        let until = begin + time;
        while begin < until {
            let times = self.draw(scene, color);
            self.clocks.push(clock());
            self.totals.push(times.last().map_or(0.0, |t| t.2));
            self.passes.resize_with(times.len(), Default::default);
            for (pass, (what, from, to)) in self.passes.iter_mut().zip(times) {
                pass.0 = what;
                pass.1.push(to - from);
            }
            let mut next = begin + FRAME;
            while Instant::now() + BLANK > next {
                next += FRAME;
            }
            begin = next;
            std::thread::sleep(begin.saturating_duration_since(Instant::now()));
        }
    }
}

#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn an_animated_frame_pass_by_pass() {
    let secs = std::env::var("POISE_PASSES_SECS").map_or(6, |s| s.parse().unwrap());
    let colors = [
        ("HDR", ColorDescription::hdr10_bt2020_pq(500.0, 203.0)),
        ("SDR", ColorDescription::srgb()),
    ];
    for (name, floating, glass) in [
        ("four tiles and the bar", false, Glass::Bar),
        ("the same and a floating window", true, Glass::Bar),
        ("four tiles, the bar and a panel", false, Glass::Panel),
    ] {
        for (range, color) in &colors {
            let mut parts = [true, false].map(|draws_hidden| {
                let mut vk =
                    VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
                vk.set_draws_hidden(draws_hidden);
                let scene = scene(&mut vk, floating, glass);
                vk.time_passes().unwrap();
                let mut part = Part {
                    vk,
                    passes: Vec::new(),
                    totals: Vec::new(),
                    clocks: Vec::new(),
                };
                // Pipelines and images are made in the first frames.
                for _ in 0..30 {
                    part.draw(&scene, color);
                    std::thread::sleep(FRAME / 2);
                }
                (part, scene)
            });
            for _ in 0..secs {
                for (part, scene) in &mut parts {
                    part.run(scene, color, Duration::from_secs(1));
                }
            }
            for ((part, _), what) in parts.iter_mut().zip(["all drawn", "hidden left out"]) {
                let n = part.totals.len();
                let missed = part.totals.iter().filter(|t| **t > 7_800.0).count() * 100 / n;
                println!(
                    "\n{range}, {name}; {what}: {} frames/s, GPU {:.2} ms, over 7.8 ms: {missed} %, {} MHz",
                    n as u64 / secs,
                    middle(&mut part.totals) / 1e3,
                    middle(&mut part.clocks),
                );
                for (what, us) in &mut part.passes {
                    println!("  {:6.2} ms  {what}", middle(us) / 1e3);
                }
            }
        }
    }
}
