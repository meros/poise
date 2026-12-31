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
use poise_render::{
    DrawOp, KmsCapabilities, PassKind, RenderGraph, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{
    BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState, SurfaceId,
};
use poise_shell_i3::OverviewMode;
use poise_testkit::LookRig;
use poise_types::OutputTransform;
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
        turn: OutputTransform::Normal,
    }
}

/// The bar and the cards, as Posture's.
fn glass_effects(wm: &mut WmState) {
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
    glass_effects(&mut wm);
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

/// A screen, and how long one of its frames is.
struct Screen {
    name: &'static str,
    rect: Rect,
    scale: f32,
    frame: Duration,
    /// The ids of its pictures begin here.
    ids: u64,
    windows: &'static [(u64, usize)],
}

/// A laptop and an external screen with a day's windows: a workspace and how many it has.
const LAPTOP: Screen = Screen {
    name: "eDP-1, 2880x1800",
    rect: Rect {
        x: 2560.0,
        y: 149.0,
        w: 1440.0,
        h: 900.0,
    },
    scale: 2.0,
    frame: FRAME,
    ids: 100,
    windows: &[(33, 1), (34, 1)],
};
const DESK: Screen = Screen {
    name: "DP-4, 3840x2160",
    rect: Rect {
        x: 0.0,
        y: 0.0,
        w: 2560.0,
        h: 1440.0,
    },
    scale: 1.5,
    frame: Duration::from_micros(16_667),
    ids: 200,
    windows: &[(1, 2), (38, 1)],
};

/// `screen` with its windows, `progress` of the way into the overview. Gives the surface that shows
/// a video, with its picture.
fn overview(
    vk: &mut VulkanRenderBackend,
    screen: &Screen,
    progress: f32,
    glass: Glass,
) -> (SceneGraph, SurfaceId, BufferHandle) {
    let mut wm = WmState::new();
    wm.add_output(screen.name, screen.rect, screen.scale);
    wm.set_gaps(4.0, 0.0);
    glass_effects(&mut wm);
    let mut windows = Vec::new();
    for (workspace, count) in screen.windows.iter().rev() {
        wm.apply(WmCommand::FocusWorkspace(workspace.to_string()));
        for _ in 0..*count {
            windows.push(wm.open_window("a", "a").0);
        }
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
        ..ReconcilerConfig::default()
    });
    look.reconcile(&wm, &mut scene, 0);
    if progress > 0.0 {
        let styles = look.presence.styles(&wm);
        let metrics = look.look.output_metrics(wm.outputs.keys().copied()).clone();
        let mut desktop = look.cache.desktop(&wm, &metrics, &styles).clone();
        let world = poise_testkit::world_of(&wm);
        let mut overview = OverviewMode::default();
        overview.progress = progress;
        overview.read(&wm, &poise_config::default_keymap("foot"));
        let _ = overview.arrange(
            &mut desktop,
            &wm,
            &world,
            poise_shell_i3::overview::Texts {
                measure: &poise_render::font::RendererTextMeasure::new(),
                label: &poise_desktop::Look::style(
                    &look.look,
                    poise_types::StyledPart::OverviewLabel,
                ),
            },
        );
        let held = std::collections::BTreeSet::new();
        let around = poise_look_edge::Surroundings {
            held: &held,
            layer_effects: &wm.layer_effects,
            put_away: &wm.put_away_marks,
        };
        (look.look).reconcile(&desktop, &world, &around, &mut scene, 0);
    }
    let mut video = None;
    for (i, &window) in windows.iter().enumerate() {
        let r = wm.window_rect(window).unwrap();
        let pixels = screen.scale / SCALE;
        // The last is a browser, the others see-through terminals.
        let opaque = i + 1 == windows.len();
        let shown = buffer(
            vk,
            screen.ids + 10 + i as u64,
            r.w * pixels,
            r.h * pixels,
            opaque,
        );
        let surface = look.surface_for_window(window).unwrap();
        scene.surfaces.commit_buffer(surface, Some(shown), vec![]);
        video = Some((surface, shown));
    }
    let mut layer = |id, z, name: &str, at: Rect, card: Option<Rect>| {
        let pixels = screen.scale / SCALE;
        let shown = buffer(
            vk,
            screen.ids + id,
            at.w * pixels,
            at.h * pixels,
            card.is_none(),
        );
        let surface = scene.surfaces.create_surface();
        let namespace = name.to_string();
        (scene.surfaces).set_layer_namespace(surface, Some(namespace.clone()));
        if let Some(rect) = card {
            let shape = EffectShape {
                rect,
                radii: [18.0; 4],
                feather: 1.5,
            };
            let shapes = SurfaceEffectShapeState::Explicit(vec![shape]);
            scene.surfaces.set_effect_shape(surface, shapes);
        }
        (scene.surfaces).commit_buffer(surface, Some(shown), vec![]);
        let kind = SceneNodeKind::LayerSurface { surface, namespace };
        let node = scene.add_node(scene.root, kind, at);
        scene.get_mut(node).unwrap().z_index = z;
    };
    let all = screen.rect;
    layer(1, -500, "wallpaper", all, None);
    let bar = Rect::new(all.x, all.bottom() - BAR.h, all.w, BAR.h);
    let shape = Rect::new(8.0, 2.0, bar.w - 16.0, bar.h - 4.0);
    layer(2, 600, "bar", bar, Some(shape));
    if glass == Glass::Panel {
        let card = Rect::new(all.w - 400.0, 60.0, 380.0, 500.0);
        layer(3, 700, "panel", all, Some(card));
    }
    let (surface, shown) = video.unwrap();
    (scene, surface, shown)
}

/// What the overview costs on each of the two screens, on its way and open, and with a window that
/// shows a video of 60 pictures a second. `whole` is also what is made before the frame: the small
/// copies of windows.
#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn the_overview_pass_by_pass() {
    let secs = std::env::var("POISE_PASSES_SECS").map_or(3, |s| s.parse().unwrap());
    let hdr = ColorDescription::hdr10_bt2020_pq(500.0, 203.0);
    let sdr = ColorDescription::srgb();
    for (screen, range, color) in [
        (&LAPTOP, "HDR", &hdr),
        (&LAPTOP, "SDR", &sdr),
        (&DESK, "SDR", &sdr),
    ] {
        for (what, progress, video, glass) in [
            ("no overview", 0.0, false, Glass::Bar),
            ("a panel", 0.0, false, Glass::Panel),
            ("half open", 0.5, false, Glass::Bar),
            ("open", 1.0, false, Glass::Bar),
            ("open, with a video", 1.0, true, Glass::Bar),
        ] {
            let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
            let (mut scene, surface, mut shown) = overview(&mut vk, screen, progress, glass);
            vk.time_passes().unwrap();
            let caps = KmsCapabilities {
                scale: screen.scale,
                output_color: color.clone(),
                ..KmsCapabilities::default()
            };
            let (mut whole, mut gpu, mut clocks) = (Vec::new(), Vec::new(), Vec::new());
            let mut passes: Vec<(String, Vec<f64>)> = Vec::new();
            let mut ops = String::new();
            let warm = 30;
            let frames = warm + (Duration::from_secs(secs).as_micros() / screen.frame.as_micros());
            for i in 0..frames {
                let begin = Instant::now();
                if video && (screen.frame > FRAME || i % 2 == 0) {
                    shown.generation += 1;
                    (scene.surfaces).commit_buffer(surface, Some(shown), vec![]);
                }
                let all = vec![screen.rect];
                let caps = caps.clone();
                let graph = RenderGraph::compile_for_output(&scene, screen.rect, all, caps, None);
                vk.render_unread(&graph).unwrap();
                let times = vk.pass_times().unwrap();
                if i >= warm {
                    whole.push(begin.elapsed().as_secs_f64() * 1e6);
                    gpu.push(times.last().map_or(0.0, |t| t.2));
                    clocks.push(clock());
                    passes.resize_with(times.len(), Default::default);
                    for (pass, (what, from, to)) in passes.iter_mut().zip(times) {
                        pass.0 = what;
                        pass.1.push(to - from);
                    }
                } else if ops.is_empty() {
                    ops = blurs(&graph);
                }
                let mut next = begin + screen.frame;
                while Instant::now() > next {
                    next += screen.frame;
                }
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
            println!(
                "\n{}, {range}, {what}: GPU {:.2} ms, whole {:.2} ms, {} MHz; {ops}",
                screen.name,
                middle(&mut gpu) / 1e3,
                middle(&mut whole) / 1e3,
                middle(&mut clocks),
            );
            for (what, us) in &mut passes {
                println!("  {:6.2} ms  {what}", middle(us) / 1e3);
            }
        }
    }
}

/// How long the laptop's frame takes from its beginning until the GPU is done, alone and when the
/// other screen's frame was begun just before. Both come from one queue, as in Poise.
#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn two_screens_at_once() {
    let hdr = ColorDescription::hdr10_bt2020_pq(500.0, 203.0);
    let sdr = ColorDescription::srgb();
    for (what, progress, glass) in [
        ("windows", 0.0, Glass::Bar),
        ("overview half open", 0.5, Glass::Bar),
        ("a panel on the other screen", 0.0, Glass::Panel),
    ] {
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
        let (desk, ..) = overview(&mut vk, &DESK, progress, glass);
        let (laptop, ..) = overview(&mut vk, &LAPTOP, progress, Glass::Bar);
        vk.time_passes().unwrap();
        let graph = |scene: &SceneGraph, screen: &Screen, color: &ColorDescription| {
            let caps = KmsCapabilities {
                scale: screen.scale,
                output_color: color.clone(),
                ..KmsCapabilities::default()
            };
            RenderGraph::compile_for_output(scene, screen.rect, vec![screen.rect], caps, None)
        };
        let (mut alone, mut after, mut clocks) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..400 {
            let begin = Instant::now();
            let both = i % 2 == 0;
            if both {
                vk.render_unread(&graph(&desk, &DESK, &sdr)).unwrap();
            }
            vk.render_unread(&graph(&laptop, &LAPTOP, &hdr)).unwrap();
            vk.pass_times().unwrap();
            let took = begin.elapsed().as_secs_f64() * 1e6;
            if i > 40 {
                if both { &mut after } else { &mut alone }.push(took);
                clocks.push(clock());
            }
            std::thread::sleep((begin + FRAME).saturating_duration_since(Instant::now()));
        }
        let late = |v: &[f64]| v.iter().filter(|t| **t > 7_800.0).count() * 100 / v.len();
        println!(
            "\n{what}: alone {:.2} ms, {} % late; after the other screen's {:.2} ms, {} % late; {} MHz",
            middle(&mut alone) / 1e3,
            late(&alone),
            middle(&mut after) / 1e3,
            late(&after),
            middle(&mut clocks),
        );
    }
}

/// How many windows blur what is really below them, and how many share one blur.
fn blurs(graph: &RenderGraph) -> String {
    let (mut own, mut shared, mut copies) = (0, 0, 0);
    for pass in &graph.passes {
        match &pass.kind {
            PassKind::MainComposite { ops } => {
                for op in ops {
                    match op {
                        DrawOp::BackdropBlurOverlay { xray: false, .. } => own += 1,
                        DrawOp::BackdropBlurOverlay { xray: true, .. } => shared += 1,
                        _ => {}
                    }
                }
            }
            PassKind::MipmapDownscale { .. } => copies += 1,
            _ => {}
        }
    }
    format!("{own} own blurs, {shared} of the shared one, {copies} small copies")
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

/// What it costs to leave the blur out where a panel is clear (`blur_ignore_transparent`): a bar and
/// a surface as large as the screen, with it and without. Without it, the frame is drawn as if there
/// were no such setting.
#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn a_blur_that_leaves_out_what_is_clear() {
    let secs = std::env::var("POISE_PASSES_SECS").map_or(6, |s| s.parse().unwrap());
    for (what, at) in [("a bar", BAR), ("the whole screen", OUTPUT)] {
        let mut parts = ["disable", "enable"].map(|value| {
            let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
            let mut scene = scene(&mut vk, false, Glass::Bar);
            let mut fx = LayerEffects::default();
            fx.apply_directives(&format!("blur enable; blur_ignore_transparent {value}"))
                .unwrap();
            scene.set_layer_effects([("blurred".to_string(), fx)].into());
            let shown = buffer(&mut vk, 900, at.w, at.h, false);
            let surface = scene.surfaces.create_surface();
            (scene.surfaces).commit_buffer(surface, Some(shown), vec![]);
            let namespace = "blurred".to_string();
            let kind = SceneNodeKind::LayerSurface { surface, namespace };
            let node = scene.add_node(scene.root, kind, at);
            scene.get_mut(node).unwrap().z_index = 900;
            vk.time_passes().unwrap();
            let part = Part {
                vk,
                passes: Vec::new(),
                totals: Vec::new(),
                clocks: Vec::new(),
            };
            (part, scene)
        });
        let color = ColorDescription::srgb();
        for i in 0..=secs {
            for (part, scene) in &mut parts {
                part.run(scene, &color, Duration::from_secs(1));
                if i == 0 {
                    // Pipelines and images are made in the first frames.
                    part.totals.clear();
                    part.clocks.clear();
                }
            }
        }
        for ((part, _), value) in parts.iter_mut().zip(["disable", "enable"]) {
            println!(
                "{what}, {value}: {} passes, GPU {:.3} ms, {} MHz",
                part.passes.len(),
                middle(&mut part.totals) / 1e3,
                middle(&mut part.clocks),
            );
        }
    }
}

/// How long the GPU works on each of the first frames after a window goes fullscreen or comes back:
/// the first ones decide how soon the new picture shows. The clock of the GPU has gone down by then,
/// as nothing was drawn for a while. The picture at the new size is there from the first frame on.
#[test]
#[ignore = "a measurement, for a machine with a GPU"]
// The number of the frame also says how far the change is.
#[allow(clippy::needless_range_loop)]
fn the_first_frames_after_a_resize() {
    const FRAMES: usize = 25;
    let color = ColorDescription::srgb();
    for (what, opaque, blur) in [
        ("opaque", true, false),
        ("see-through, blur on", false, true),
    ] {
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
        let mut wm = WmState::new();
        wm.add_output("eDP-1", OUTPUT, SCALE);
        wm.set_gaps(8.0, 4.0);
        glass_effects(&mut wm);
        let windows = [wm.open_window("a", "a").0, wm.open_window("b", "b").0];
        let mut scene = SceneGraph::new();
        let mut look = LookRig::new(ReconcilerConfig {
            corner_radius: 14.0,
            animation_duration_ms: 300.0,
            blur: WindowBlur {
                enabled: blur,
                passes: 1,
                ..WindowBlur::default()
            },
            ..ReconcilerConfig::default()
        });
        let mut now = 0.0_f64;
        look.reconcile(&wm, &mut scene, 0);
        let pictures =
            |vk: &mut VulkanRenderBackend, scene: &mut SceneGraph, wm: &WmState, look: &LookRig| {
                for (i, &window) in windows.iter().enumerate() {
                    let r = wm.window_rect(window).unwrap();
                    let id = 10 + 2 * i as u64 + u64::from(r.w >= OUTPUT.w);
                    let shown = buffer(vk, id, r.w, r.h, opaque);
                    let surface = look.surface_for_window(window).unwrap();
                    scene.surfaces.commit_buffer(surface, Some(shown), vec![]);
                }
            };
        pictures(&mut vk, &mut scene, &wm, &look);
        for (id, z, name, at, shape) in [
            (1, -500, "wallpaper", OUTPUT, None),
            (
                2,
                40,
                "bar",
                BAR,
                Some(Rect::new(8.0, 2.0, BAR.w - 16.0, BAR.h - 4.0)),
            ),
        ] {
            let shown = buffer(&mut vk, id, at.w, at.h, shape.is_none());
            let surface = scene.surfaces.create_surface();
            let namespace = name.to_string();
            (scene.surfaces).set_layer_namespace(surface, Some(namespace.clone()));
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
            let kind = SceneNodeKind::LayerSurface { surface, namespace };
            let node = scene.add_node(scene.root, kind, at);
            scene.get_mut(node).unwrap().z_index = z;
        }
        vk.time_passes().unwrap();
        // For on and off: of each frame, the GPU's time, the clock and what was drawn again.
        // First with all that is hidden drawn too, then without: they take turns, so the clock is the same.
        let mut seen = [(); 4].map(|()| vec![(Vec::new(), Vec::new(), Vec::new()); FRAMES]);
        let mut passes: [Vec<(String, Vec<f64>)>; 4] = Default::default();
        for turn in 0..28 {
            let on = turn % 2 == 0;
            let hides = turn / 2 % 2 == 1;
            vk.set_draws_hidden(!hides);
            let at = usize::from(!on) + 2 * usize::from(hides);
            wm.apply(WmCommand::SetFullscreen {
                enable: Some(on),
                global: false,
            });
            // The look starts from the old pictures, then the clients answer.
            now += 8.333;
            look.reconcile(&wm, &mut scene, now as u64);
            pictures(&mut vk, &mut scene, &wm, &look);
            for i in 0..FRAMES {
                let begin = Instant::now();
                now += 8.333;
                scene.begin(0.008_333);
                look.reconcile(&wm, &mut scene, now as u64);
                let _ = scene.advance();
                let _ = scene.commit_damage_diff();
                let damage = scene.damage.take_clipped(OUTPUT);
                if !damage.is_empty() {
                    let part: f32 =
                        damage.iter().map(|r| r.w * r.h).sum::<f32>() / (OUTPUT.w * OUTPUT.h);
                    let caps = KmsCapabilities {
                        scale: SCALE,
                        output_color: color.clone(),
                        ..KmsCapabilities::default()
                    };
                    let graph = RenderGraph::compile_for_output(&scene, OUTPUT, damage, caps, None);
                    vk.render_unread(&graph).unwrap();
                    let times = vk.pass_times().unwrap();
                    // Pipelines and images are made in the first turns.
                    if turn >= 4 {
                        let (gpu, clocks, parts) = &mut seen[at][i];
                        gpu.push(times.last().map_or(0.0, |t| t.2));
                        clocks.push(clock());
                        parts.push(f64::from(part));
                        if i == 1 {
                            let passes = &mut passes[at];
                            passes.resize_with(times.len(), Default::default);
                            for (pass, (what, from, to)) in passes.iter_mut().zip(times) {
                                pass.0 = what;
                                pass.1.push(to - from);
                            }
                        }
                    }
                }
                let mut next = begin + FRAME;
                while Instant::now() > next {
                    next += FRAME;
                }
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
            std::thread::sleep(Duration::from_millis(700));
        }
        for ((frames, passes), way) in
            seen.iter_mut()
                .zip(&mut passes)
                .zip(["on, all drawn", "off, all drawn", "on", "off"])
        {
            println!(
                "\n{what}, fullscreen {way}: GPU ms (MHz, share of the screen drawn) by frame"
            );
            for i in [0, 1, 2, 3, 5, 8, 12, 16, 20, 24] {
                let (gpu, clocks, parts) = &mut frames[i];
                if !gpu.is_empty() {
                    print!(
                        "  {i}: {:.1} ({}, {:.1})",
                        middle(gpu) / 1e3,
                        middle(clocks),
                        middle(parts)
                    );
                }
            }
            println!();
            for (what, us) in passes {
                println!("  {:6.2} ms  {what}", middle(us) / 1e3);
            }
        }
    }
}
