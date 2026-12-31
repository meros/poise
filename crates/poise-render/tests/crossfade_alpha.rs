//! A resize cross-fade between two frames of the same colour and alpha is invisible: in every kind
//! of area (both frames, the old one only, the new one only, neither) and at every blend, the
//! window looks as it does drawn alone. Two different frames move from one to the other, never
//! through something more or less see-through than both.
//!
//! Checked on every path that draws it: GLES with framebuffer fetch, GLES without, and Vulkan.

use poise_math::{ColorDescription, Rect, RenderingIntent, Squircle};
use poise_render::gles::OffscreenGlesRenderer;
use poise_render::{RenderGraph, RgbaFrame, VulkanDevicePreference, VulkanRenderBackend};
use poise_scene::{
    BufferHandle, CrossfadeParams, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId,
};
use poise_types::OutputTransform;
use poise_types::WindowBlur;

const OUT: Rect = Rect::new(0.0, 0.0, 320.0, 240.0);
const BLENDS: [f32; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];
const TOLERANCE: u8 = 2;

const BACKDROP: u64 = 1;
const NEW: u64 = 2;
const PLAIN_OLD: u64 = 3;
const PLAIN_NEW: u64 = 4;
const FIRST_OLD: u64 = 10;

/// Premultiplied, as clients send them.
const BLACK_80: [u8; 4] = [0, 0, 0, 204];
const BLUE_50: [u8; 4] = [10, 30, 110, 128];
const PALE_30: [u8; 4] = [70, 70, 60, 77];
const CLEAR: [u8; 4] = [0; 4];
const SLATE: [u8; 4] = [24, 28, 36, 255];

/// `(name, old size, new size, the clip on its way between them)`.
type Shape = (&'static str, (u32, u32), (u32, u32), (f32, f32));
const SHAPES: [Shape; 3] = [
    ("grow", (120, 90), (260, 200), (190.0, 145.0)),
    ("shrink", (260, 200), (120, 90), (190.0, 145.0)),
    ("mixed", (260, 90), (120, 200), (190.0, 145.0)),
];

enum Gpu {
    Gles(Box<OffscreenGlesRenderer>),
    Vulkan(Box<VulkanRenderBackend>),
}

impl Gpu {
    /// Every path. The fetch switch is read when a GLES pipeline is made, by its first frame.
    fn all() -> Vec<(&'static str, Self)> {
        let gles = |no_fetch: &str| {
            // SAFETY: nextest runs each test in a process of its own, and no other thread runs yet.
            unsafe { std::env::set_var("POISE_GLES_NO_FETCH", no_fetch) };
            let mut gles = OffscreenGlesRenderer::new_software().expect("llvmpipe");
            eprintln!("GLES on {}", gles.gl_renderer_name());
            let empty = RenderGraph::compile(&SceneGraph::new(), OUT, vec![OUT]);
            gles.render_graph(&empty).expect("first frame");
            Self::Gles(Box::new(gles))
        };
        vec![
            ("gles without fetch", gles("1")),
            ("gles", gles("0")),
            (
                "vulkan",
                Self::Vulkan(Box::new(
                    VulkanRenderBackend::new_validated(VulkanDevicePreference::Software)
                        .expect("Lavapipe"),
                )),
            ),
        ]
    }

    fn import(&mut self, id: u64, (w, h): (u32, u32), rgba: &[u8]) {
        match self {
            Self::Gles(g) => g.import_rgba(id, w, h, rgba).expect("import"),
            Self::Vulkan(v) => v.import_rgba8(id, w, h, rgba, false).expect("import"),
        }
    }

    fn render(&mut self, scene: &SceneGraph, output: &ColorDescription) -> RgbaFrame {
        let mut graph = RenderGraph::compile(scene, OUT, vec![OUT]);
        graph.output_color = output.clone();
        match self {
            Self::Gles(g) => g.render_graph(&graph).expect("render").0,
            Self::Vulkan(v) => v.render_rgba(&graph).expect("render").1,
        }
    }
}

fn buffer(id: u64, (width, height): (u32, u32), opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width,
        height,
        opaque,
        generation: id,
        turn: OutputTransform::Normal,
    }
}

fn flat(px: [u8; 4], (w, h): (u32, u32)) -> Vec<u8> {
    px.repeat((w * h) as usize)
}

/// Hard stripes and squares, light and dark, so that a wrong alpha shows somewhere.
fn backdrop() -> Vec<u8> {
    let (w, h) = (OUT.w as u32, OUT.h as u32);
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x / 10, y / 10)))
        .flat_map(|(x, y)| match (x + y) % 4 {
            0 => [255, 255, 255, 255],
            1 => [220, 60, 30, 255],
            2 => [40, 160, 90, 255],
            _ => [8, 10, 40, 255],
        })
        .collect()
}

/// The backdrop and a window over it, blurred behind when `blur`.
struct Stage {
    scene: SceneGraph,
    surface: SurfaceId,
    window: SceneNodeId,
    clip_size: (f32, f32),
    output: ColorDescription,
}

impl Stage {
    fn new(clip_size: (f32, f32), opacity: f32, blur: bool) -> Self {
        let mut scene = SceneGraph::new();
        let behind = scene.surfaces.create_surface();
        let size = (OUT.w as u32, OUT.h as u32);
        scene
            .surfaces
            .commit_buffer(behind, Some(buffer(BACKDROP, size, true)), vec![]);
        let instance = |surface| SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        };
        scene.add_node(scene.root, instance(behind), OUT);
        let surface = scene.surfaces.create_surface();
        let rect = Rect::new(30.0, 20.0, clip_size.0, clip_size.1);
        let clip = Some(Squircle::smooth(14.0));
        if blur {
            let kind = SceneNodeKind::BackdropBlur {
                surface,
                blur: WindowBlur {
                    enabled: true,
                    noise: 0.0,
                    ..WindowBlur::default()
                },
                xray: false,
            };
            let node = scene.add_node(scene.root, kind, rect);
            scene.get_mut(node).unwrap().clip = clip;
        }
        let window = scene.add_node(scene.root, instance(surface), rect);
        let node = scene.get_mut(window).unwrap();
        node.clip = clip;
        node.opacity = opacity;
        Self {
            scene,
            surface,
            window,
            clip_size,
            output: ColorDescription::srgb(),
        }
    }

    /// The window's colours, and the output's.
    fn with_colors(mut self, window: Option<&ColorDescription>, output: &ColorDescription) -> Self {
        self.scene.surfaces.set_color_description(
            self.surface,
            window.cloned(),
            RenderingIntent::Perceptual,
        );
        self.output = output.clone();
        self
    }

    /// The window drawn alone, all of it from one buffer.
    fn plain(&mut self, gpu: &mut Gpu, id: u64, px: [u8; 4]) -> RgbaFrame {
        let kind = SceneNodeKind::SurfaceInstance {
            surface: self.surface,
            window: None,
            use_frozen_snapshot: false,
        };
        self.alone(gpu, id, px, 1, kind)
    }

    /// [`Self::plain`], drawn from the small copy of a buffer four times as wide and high.
    fn copied(&mut self, gpu: &mut Gpu, id: u64, px: [u8; 4]) -> RgbaFrame {
        let kind = SceneNodeKind::CloneNode {
            source: self.surface,
            window: None,
            prefer_mipmapped: true,
            cut: None,
        };
        self.alone(gpu, id, px, 4, kind)
    }

    fn alone(
        &mut self,
        gpu: &mut Gpu,
        id: u64,
        px: [u8; 4],
        times: u32,
        kind: SceneNodeKind,
    ) -> RgbaFrame {
        let (w, h) = self.clip_size;
        let size = (w as u32 * times, h as u32 * times);
        gpu.import(id, size, &flat(px, size));
        self.scene.surfaces.commit_buffer(
            self.surface,
            Some(buffer(id, size, px[3] == 255)),
            vec![],
        );
        self.scene.get_mut(self.window).unwrap().kind = kind;
        gpu.render(&self.scene, &self.output)
    }

    fn fade(&mut self, gpu: &mut Gpu, f: &Fade, blend: f32) -> RgbaFrame {
        let new = buffer(NEW, f.new.1, f.new.0[3] == 255);
        self.scene
            .surfaces
            .commit_buffer(self.surface, Some(new), vec![]);
        self.scene.get_mut(self.window).unwrap().kind = SceneNodeKind::CrossfadeSurface {
            surface: self.surface,
            window: None,
            params: Box::new(CrossfadeParams {
                old_buffer: buffer(f.old_id, f.old.1, f.old.0[3] == 255),
                old_src_rect: None,
                old_logical_size: (f.old.1.0 as f32, f.old.1.1 as f32),
                blend,
            }),
        };
        gpu.render(&self.scene, &self.output)
    }
}

/// Each side's colour and size.
struct Fade {
    old_id: u64,
    old: ([u8; 4], (u32, u32)),
    new: ([u8; 4], (u32, u32)),
}

/// Which frames cover a pixel of the output.
fn area(f: &Fade, x: u32, y: u32) -> &'static str {
    let inside = |(w, h): (u32, u32)| x >= 30 && y >= 20 && x < 30 + w && y < 20 + h;
    match (inside(f.old.1), inside(f.new.1)) {
        (true, true) => "both",
        (true, false) => "old only",
        (false, true) => "new only",
        (false, false) => "neither",
    }
}

/// An area, how far off it is, one pixel that far off, its colour, and the old window's there.
type Off = (&'static str, u8, (u32, u32), [u8; 4], [u8; 4]);

/// The largest step any channel in each area takes beyond the range of `a` and `b`, in the order
/// the areas are met, with one pixel that takes it.
fn beyond(f: &Fade, got: &RgbaFrame, a: &RgbaFrame, b: &RgbaFrame) -> Vec<Off> {
    let mut worst: Vec<Off> = Vec::new();
    for y in 0..got.height {
        for x in 0..got.width {
            let (g, a, b) = (got.pixel(x, y), a.pixel(x, y), b.pixel(x, y));
            let d = (0..4)
                .map(|i| {
                    let (lo, hi) = (a[i].min(b[i]), a[i].max(b[i]));
                    lo.saturating_sub(g[i]).max(g[i].saturating_sub(hi))
                })
                .max()
                .unwrap();
            if d <= TOLERANCE {
                continue;
            }
            let area = area(f, x, y);
            match worst.iter_mut().find(|w| w.0 == area) {
                Some(w) if w.1 >= d => {}
                Some(w) => *w = (area, d, (x, y), g, a),
                None => worst.push((area, d, (x, y), g, a)),
            }
        }
    }
    worst
}

fn check(pairs: &[(&str, [u8; 4], [u8; 4])], opacity: f32, blur: bool) {
    check_colors(pairs, opacity, blur, None, &ColorDescription::srgb());
}

fn check_colors(
    pairs: &[(&str, [u8; 4], [u8; 4])],
    opacity: f32,
    blur: bool,
    window: Option<&ColorDescription>,
    output: &ColorDescription,
) {
    let mut failures = Vec::new();
    for (path, gpu) in &mut Gpu::all() {
        gpu.import(BACKDROP, (OUT.w as u32, OUT.h as u32), &backdrop());
        let mut old_id = FIRST_OLD;
        for (colours, old, new) in pairs {
            for (shape, old_size, new_size, clip) in SHAPES {
                old_id += 1;
                let f = Fade {
                    old_id,
                    old: (*old, old_size),
                    new: (*new, new_size),
                };
                let mut stage = Stage::new(clip, opacity, blur).with_colors(window, output);
                let was = stage.plain(gpu, PLAIN_OLD, *old);
                let will = stage.plain(gpu, PLAIN_NEW, *new);
                gpu.import(old_id, old_size, &flat(*old, old_size));
                gpu.import(NEW, new_size, &flat(*new, new_size));
                for blend in BLENDS {
                    let got = stage.fade(gpu, &f, blend);
                    for (area, d, at, g, want) in beyond(&f, &got, &was, &will) {
                        failures.push(format!(
                            "{path}, {colours}, {shape}, blend {blend}: \
                             {area}: off by {d} at {at:?}: {g:?}, alone {want:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} wrong:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

const SAME: [(&str, [u8; 4], [u8; 4]); 5] = [
    ("black 80 %", BLACK_80, BLACK_80),
    ("blue 50 %", BLUE_50, BLUE_50),
    ("pale 30 %", PALE_30, PALE_30),
    ("clear", CLEAR, CLEAR),
    ("opaque slate", SLATE, SLATE),
];

#[test]
fn a_fade_between_equal_frames_is_invisible() {
    check(&SAME, 1.0, false);
}

#[test]
fn a_fade_between_equal_frames_is_invisible_in_a_faded_window() {
    check(&SAME, 0.7, false);
}

#[test]
fn a_fade_between_equal_frames_is_invisible_over_blur() {
    check(&SAME[..3], 1.0, true);
}

#[test]
fn a_fade_between_different_frames_stays_between_them() {
    check(
        &[
            ("black to blue", BLACK_80, BLUE_50),
            ("blue to black", BLUE_50, BLACK_80),
            ("black to slate", BLACK_80, SLATE),
            ("slate to pale", SLATE, PALE_30),
        ],
        1.0,
        false,
    );
}

/// A client with linear light, on an SDR output or on an HDR one, whose last pass shows SDR light
/// with a curve that such a client's light has to undo. Four tests, so that they run side by side.
fn check_linear_light(output: &ColorDescription, opacity: f32) {
    let scrgb = ColorDescription::windows_scrgb();
    check_colors(&SAME, opacity, false, Some(&scrgb), output);
}

#[test]
fn a_fade_of_linear_light_is_invisible_too() {
    check_linear_light(&ColorDescription::srgb(), 1.0);
}

#[test]
fn a_fade_of_linear_light_is_invisible_in_a_faded_window() {
    check_linear_light(&ColorDescription::srgb(), 0.7);
}

#[test]
fn a_fade_of_linear_light_is_invisible_on_an_hdr_output() {
    check_linear_light(&ColorDescription::hdr10_bt2020_pq(1000.0, 203.0), 1.0);
}

#[test]
fn a_fade_of_linear_light_is_invisible_in_a_faded_window_on_an_hdr_output() {
    check_linear_light(&ColorDescription::hdr10_bt2020_pq(1000.0, 203.0), 0.7);
}

/// In the overview a window is drawn from a small copy of its picture. It is as see-through there
/// as on its workspace.
#[test]
fn a_window_drawn_from_its_small_copy_is_as_see_through() {
    const FULL: u64 = 100;
    const LARGE: u64 = 200;
    let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    let mut failures = Vec::new();
    for (path, gpu) in &mut Gpu::all() {
        gpu.import(BACKDROP, (OUT.w as u32, OUT.h as u32), &backdrop());
        let mut id = 0;
        for output in [ColorDescription::srgb(), hdr10.clone()] {
            for (colour, px, _) in SAME {
                for opacity in [1.0, 0.6] {
                    id += 1;
                    let mut stage =
                        Stage::new((200.0, 150.0), opacity, false).with_colors(None, &output);
                    let want = stage.plain(gpu, FULL + id, px);
                    let got = stage.copied(gpu, LARGE + id, px);
                    let graph = RenderGraph::compile(&stage.scene, OUT, vec![OUT]);
                    assert_eq!(poise_render::copies::wanted(&graph).len(), 1);
                    let off = (0..got.height)
                        .flat_map(|y| (0..got.width).map(move |x| (x, y)))
                        .map(|(x, y)| {
                            let (g, w) = (got.pixel(x, y), want.pixel(x, y));
                            (0..4).map(|i| g[i].abs_diff(w[i])).max().unwrap()
                        })
                        .max()
                        .unwrap();
                    if off > TOLERANCE {
                        failures.push(format!(
                            "{path}, {colour}, opacity {opacity}, HDR {}: off by {off}",
                            output.is_hdr()
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Where a picture does not reach, its last column and row go on, each pixel with its own colour
/// and alpha. What the buffer has past the part that is the window (a shadow) never shows.
#[test]
fn a_picture_repeats_its_last_pixels() {
    const CONTENT: (u32, u32) = (100, 80);
    const MARGIN: u32 = 10;
    let of = |x: u32, y: u32| match (x == CONTENT.0 - 1, y == CONTENT.1 - 1) {
        (true, true) => PALE_30,
        (true, false) if y < 40 => BLUE_50,
        (true, false) => BLACK_80,
        (false, true) if x < 50 => SLATE,
        (false, true) => BLUE_50,
        (false, false) => [200, 200, 200, 255],
    };
    // The same window whole, drawn by its client with those pixels repeated.
    let place = (180, 140);
    let whole: Vec<u8> = (0..place.1)
        .flat_map(|y| (0..place.0).map(move |x| (x, y)))
        .flat_map(|(x, y)| of(x.min(CONTENT.0 - 1), y.min(CONTENT.1 - 1)))
        .collect();
    let size = (CONTENT.0 + 2 * MARGIN, CONTENT.1 + 2 * MARGIN);
    let with_shadow: Vec<u8> = (0..size.1)
        .flat_map(|y| (0..size.0).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let (cx, cy) = (x.wrapping_sub(MARGIN), y.wrapping_sub(MARGIN));
            if cx < CONTENT.0 && cy < CONTENT.1 {
                of(cx, cy)
            } else {
                [255, 0, 0, 255]
            }
        })
        .collect();
    let window = |stage: &Stage| SceneNodeKind::SurfaceInstance {
        surface: stage.surface,
        window: Some(poise_types::WindowId(1)),
        use_frozen_snapshot: false,
    };
    for (path, gpu) in &mut Gpu::all() {
        gpu.import(BACKDROP, (OUT.w as u32, OUT.h as u32), &backdrop());
        gpu.import(PLAIN_NEW, place, &whole);
        gpu.import(NEW, size, &with_shadow);
        let mut stage = Stage::new((place.0 as f32, place.1 as f32), 1.0, false);
        let kind = window(&stage);
        stage.scene.get_mut(stage.window).unwrap().kind = kind;
        let surfaces = &mut stage.scene.surfaces;
        surfaces.commit_buffer(stage.surface, Some(buffer(PLAIN_NEW, place, false)), vec![]);
        let want = gpu.render(&stage.scene, &stage.output);

        let surfaces = &mut stage.scene.surfaces;
        surfaces.commit_buffer(stage.surface, Some(buffer(NEW, size, false)), vec![]);
        let geometry = Rect::new(
            MARGIN as f32,
            MARGIN as f32,
            CONTENT.0 as f32,
            CONTENT.1 as f32,
        );
        surfaces.set_window_geometry(stage.surface, Some(geometry));
        let own_size = gpu.render(&stage.scene, &stage.output);
        stage.scene.surfaces.set_lags(stage.surface, true);
        let got = gpu.render(&stage.scene, &stage.output);
        for y in 0..got.height {
            for x in 0..got.width {
                let (g, w) = (got.pixel(x, y), want.pixel(x, y));
                let off = (0..4).map(|i| g[i].abs_diff(w[i])).max().unwrap();
                assert!(off <= TOLERANCE, "{path} at ({x}, {y}): {g:?}, not {w:?}");
            }
        }
        // A client that wants to be smaller than its place is left as it is.
        assert_ne!(own_size.pixel(170, 60), want.pixel(170, 60), "{path}");
    }
}
