#![cfg(feature = "gles")]
//! G2 (docs/history/efficiency.md): what the scene target format and a half-resolution frost do to
//! the picture and to GPU memory, on the owner's two outputs: 2880x1800 at scale 2 and 3840x2160 at
//! scale 1.5. Needs a GPU render node; prints a table and writes pictures to `$G2_OUT`
//! (default: the system temp dir). Run as `gpu_reuse.rs` says.

use std::collections::HashMap;
use std::path::PathBuf;

use poise_math::Rect;
use poise_render::gles::{OffscreenGlesRenderer, TargetFormat};
use poise_render::png::RgbaFrame;
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeKind};
use poise_wm::WindowBlur;

struct Output {
    name: &'static str,
    width: u32,
    height: u32,
    scale: f32,
}

const OUTPUTS: [Output; 2] = [
    Output {
        name: "edp-2880x1800-s2",
        width: 2880,
        height: 1800,
        scale: 2.0,
    },
    Output {
        name: "dp3-3840x2160-s1.5",
        width: 3840,
        height: 2160,
        scale: 1.5,
    },
];

const FORMATS: [TargetFormat; 4] = [
    TargetFormat::Rgba16F,
    TargetFormat::Rgb10A2,
    TargetFormat::Srgb8A8,
    TargetFormat::Rgba8,
];

fn render_node(width: u32, height: u32) -> OffscreenGlesRenderer {
    use smithay::backend::allocator::gbm::GbmDevice;
    use smithay::backend::drm::DrmDeviceFd;
    use smithay::backend::egl::EGLDisplay;
    use smithay::utils::DeviceFd;
    use std::os::fd::OwnedFd;

    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .expect("/dev/dri")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(nodes.first().expect("a render node"))
        .expect("open the render node");
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd).expect("GBM");
    // SAFETY: `gbm` is a valid GBM device; the display keeps its own clone of it.
    let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL on GBM");
    OffscreenGlesRenderer::from_egl_display_sized(display, width, height).expect("GLES")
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

/// The exact client colours checked: greys at every 17th level, the darkest levels one by one,
/// white, and a few saturated colours.
fn patch_colours() -> Vec<[u8; 3]> {
    let mut c: Vec<[u8; 3]> = (0..=15).map(|i| [i * 17; 3]).collect();
    c.extend((1..=8).map(|v| [v; 3]));
    c.extend([
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
        [255, 128, 0],
        [12, 34, 56],
        [200, 30, 120],
        [254, 254, 254],
        [1, 2, 3],
    ]);
    c
}

const PATCH: u32 = 24; // physical pixels a side
const COLS: u32 = 8;

/// Wallpaper: a dark horizontal gradient over the left two thirds (banding shows there), fine
/// stripes and checks on the right third (what a blur must smooth).
fn wallpaper_pixels(w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let rgb = if x < w * 2 / 3 {
                let t = x as f32 / (w * 2 / 3) as f32;
                [
                    (6.0 + t * 30.0) as u8,
                    (8.0 + t * 34.0) as u8,
                    (14.0 + t * 46.0) as u8,
                ]
            } else if (x / 6 + y / 6) % 2 == 0 {
                [230, 220, 200]
            } else if (x / 3) % 2 == 0 {
                [30, 60, 140]
            } else {
                [180, 40, 40]
            };
            px[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    px
}

struct Scene {
    scene: SceneGraph,
    /// Physical rects.
    patches: Vec<(Rect, [u8; 3])>,
    gradient_row: (u32, u32, u32), // y, x0, x1
    blur_rect: Rect,
    /// A blurred window wholly over the dark gradient, and a dark window faded to 35 %.
    dark_blur_rect: Rect,
    fade_rect: Rect,
}

/// A window of one colour at `rect` (logical), `z`, `opacity`, optionally with backdrop blur.
#[allow(clippy::too_many_arguments)]
fn plain_window(
    gpu: &mut OffscreenGlesRenderer,
    scene: &mut SceneGraph,
    id: u64,
    rect: Rect,
    s: f32,
    rgba: [u8; 4],
    z: i32,
    opacity: f32,
    blur: bool,
) -> Rect {
    let (w, h) = ((rect.w * s) as u32, (rect.h * s) as u32);
    gpu.import_rgba(id, w, h, &rgba.repeat((w * h) as usize))
        .expect("upload");
    let surface = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(surface, Some(buffer(id, w, h, rgba[3] == 255)), vec![]);
    if blur {
        let b = scene.add_node(
            scene.root,
            SceneNodeKind::BackdropBlur {
                surface,
                blur: WindowBlur {
                    enabled: true,
                    ..WindowBlur::default()
                },
                xray: false,
            },
            rect,
        );
        scene.get_mut(b).unwrap().z_index = z - 1;
    }
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
        rect,
    );
    let n = scene.get_mut(node).unwrap();
    n.z_index = z;
    n.opacity = opacity;
    Rect::new(rect.x * s, rect.y * s, rect.w * s, rect.h * s)
}

fn build(gpu: &mut OffscreenGlesRenderer, out: &Output) -> Scene {
    let s = out.scale;
    let logical = Rect::new(0.0, 0.0, out.width as f32 / s, out.height as f32 / s);
    let mut scene = SceneGraph::new();

    let wall = scene.surfaces.create_surface();
    gpu.import_rgba(
        1,
        out.width,
        out.height,
        &wallpaper_pixels(out.width, out.height),
    )
    .expect("upload");
    scene
        .surfaces
        .commit_buffer(wall, Some(buffer(1, out.width, out.height, true)), vec![]);
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        logical,
    );
    scene.get_mut(node).unwrap().z_index = -500;

    // The colour patches, as an opaque client window at a whole logical position.
    let colours = patch_colours();
    let rows = (colours.len() as u32).div_ceil(COLS);
    let (pw, ph) = (COLS * PATCH, rows * PATCH);
    let mut px = vec![255u8; (pw * ph * 4) as usize];
    for (n, c) in colours.iter().enumerate() {
        let (cx, cy) = (n as u32 % COLS, n as u32 / COLS);
        for y in cy * PATCH..(cy + 1) * PATCH {
            for x in cx * PATCH..(cx + 1) * PATCH {
                let i = ((y * pw + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
    }
    gpu.import_rgba(2, pw, ph, &px).expect("upload");
    let surface = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(surface, Some(buffer(2, pw, ph, true)), vec![]);
    // One buffer pixel per output pixel, as a fractional-scale client draws (wp_viewport).
    scene
        .surfaces
        .set_viewport(surface, None, Some((pw as f32 / s, ph as f32 / s)));
    let origin = (40.0, 40.0); // logical
    let win = Rect::new(origin.0, origin.1, pw as f32 / s, ph as f32 / s);
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
        win,
    );
    scene.get_mut(node).unwrap().z_index = 10;
    let patches = colours
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let (cx, cy) = (n as u32 % COLS, n as u32 / COLS);
            let r = Rect::new(
                origin.0 * s + (cx * PATCH) as f32 + 4.0,
                origin.1 * s + (cy * PATCH) as f32 + 4.0,
                (PATCH - 8) as f32,
                (PATCH - 8) as f32,
            );
            (r, *c)
        })
        .collect();

    // A translucent blurred window over the gradient's end and the stripes.
    let bw = logical.w * 0.4;
    let blur_logical = Rect::new(logical.w * 0.5, logical.h * 0.15, bw, logical.h * 0.7);
    let (w, h) = ((bw * s) as u32, (blur_logical.h * s) as u32);
    gpu.import_rgba(3, w, h, &[255, 255, 255, 40].repeat((w * h) as usize))
        .expect("upload");
    let surface = scene.surfaces.create_surface();
    scene
        .surfaces
        .commit_buffer(surface, Some(buffer(3, w, h, false)), vec![]);
    let blur = scene.add_node(
        scene.root,
        SceneNodeKind::BackdropBlur {
            surface,
            blur: WindowBlur {
                enabled: true,
                ..WindowBlur::default()
            },
            xray: false,
        },
        blur_logical,
    );
    scene.get_mut(blur).unwrap().z_index = 19;
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
        blur_logical,
    );
    scene.get_mut(node).unwrap().z_index = 20;

    let blur_rect = Rect::new(
        blur_logical.x * s,
        blur_logical.y * s,
        blur_logical.w * s,
        blur_logical.h * s,
    );
    let gradient_row = (out.height * 9 / 10, 0, out.width / 2 - 8);
    let (lw, lh) = (logical.w, logical.h);
    let dark_blur_rect = plain_window(
        gpu,
        &mut scene,
        4,
        Rect::new(lw * 0.08, lh * 0.45, lw * 0.3, lh * 0.3),
        s,
        [255, 255, 255, 20],
        30,
        1.0,
        true,
    );
    let fade_rect = plain_window(
        gpu,
        &mut scene,
        5,
        Rect::new(lw * 0.16, lh * 0.05, lw * 0.25, lh * 0.25),
        s,
        [40, 40, 48, 255],
        31,
        0.35,
        false,
    );
    Scene {
        scene,
        patches,
        gradient_row,
        blur_rect,
        dark_blur_rect,
        fade_rect,
    }
}

fn graph(scene: &SceneGraph, out: &Output) -> RenderGraph {
    let logical = Rect::new(
        0.0,
        0.0,
        out.width as f32 / out.scale,
        out.height as f32 / out.scale,
    );
    RenderGraph::compile_for_output(
        scene,
        logical,
        vec![logical],
        KmsCapabilities {
            scale: out.scale,
            ..KmsCapabilities::default()
        },
        None,
    )
}

/// Largest and mean absolute channel difference over `rect`.
fn diff(a: &RgbaFrame, b: &RgbaFrame, rect: Rect) -> (u8, f64) {
    let (mut max, mut sum, mut n) = (0u8, 0u64, 0u64);
    for y in rect.y as u32..(rect.bottom() as u32).min(a.height) {
        for x in rect.x as u32..(rect.right() as u32).min(a.width) {
            let (p, q) = (a.pixel(x, y), b.pixel(x, y));
            for c in 0..3 {
                let d = p[c].abs_diff(q[c]);
                max = max.max(d);
                sum += u64::from(d);
                n += 1;
            }
        }
    }
    (max, sum as f64 / n.max(1) as f64)
}

/// Along a row of the smooth gradient: the distinct green levels and the longest run of one
/// level, in pixels (long flat runs are bands).
fn banding(f: &RgbaFrame, (y, x0, x1): (u32, u32, u32)) -> (usize, u32) {
    let mut levels = std::collections::BTreeSet::new();
    let (mut run, mut longest, mut last) = (0u32, 0u32, None);
    for x in x0..x1 {
        let g = f.pixel(x, y)[1];
        levels.insert(g);
        if Some(g) == last {
            run += 1;
        } else {
            run = 1;
            last = Some(g);
        }
        longest = longest.max(run);
    }
    (levels.len(), longest)
}

fn crop(f: &RgbaFrame, r: Rect) -> RgbaFrame {
    let (w, h) = (r.w as u32, r.h as u32);
    let mut out = RgbaFrame::new(w, h);
    for y in 0..h {
        for x in 0..w {
            out.set_pixel(x, y, f.pixel(r.x as u32 + x, r.y as u32 + y));
        }
    }
    out
}

#[test]
#[ignore = "needs a GPU render node; prints a table and writes pictures"]
fn scene_formats_and_half_frost_on_the_owners_outputs() {
    let dir = std::env::var_os("G2_OUT").map_or_else(std::env::temp_dir, PathBuf::from);
    std::fs::create_dir_all(&dir).expect("out dir");
    for out in &OUTPUTS {
        let mut gpu = render_node(out.width, out.height);
        let built = build(&mut gpu, out);
        let g = graph(&built.scene, out);
        let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
        let mut frames: Vec<(String, RgbaFrame)> = Vec::new();
        for half in [false, true] {
            for &format in &FORMATS {
                gpu.backend.set_scene_format(format);
                gpu.backend.set_half_frost(half);
                // Twice: the first frame after a format change makes the new targets.
                gpu.render_rgba_with_age(&g, &textures, 0).expect("render");
                let (_, frame) = gpu.render_rgba_with_age(&g, &textures, 0).expect("render");
                frames.push((
                    format!("{format:?}-{}", if half { "half" } else { "full" }),
                    frame,
                ));
            }
        }
        // One output's targets in one format: what this output costs in it.
        let mut memory = Vec::new();
        for half in [false, true] {
            for &format in &FORMATS {
                let mut fresh = render_node(out.width, out.height);
                let b = build(&mut fresh, out);
                let tex: HashMap<_, _> = std::mem::take(&mut fresh.textures);
                fresh.backend.set_scene_format(format);
                fresh.backend.set_half_frost(half);
                fresh
                    .render_rgba_with_age(&graph(&b.scene, out), &tex, 0)
                    .expect("render");
                let m = fresh.backend().gpu_memory();
                memory.push((format, half, m.scene, m.blur_pyramid, m.glass, m.total));
                fresh.textures = tex;
            }
        }

        let reference = &frames[0].1;
        println!(
            "\n{} ({}x{} scale {}):",
            out.name, out.width, out.height, out.scale
        );
        println!(
            "  config            | exact patches | gradient levels, longest band | blur vs RGBA16F full: max, mean"
        );
        for (name, f) in &frames {
            let wrong: Vec<String> = built
                .patches
                .iter()
                .filter_map(|(r, c)| {
                    let got = f.pixel(r.x as u32 + 4, r.y as u32 + 4);
                    // The present pass dithers 8-bit output by up to one level (IGN,
                    // triangular), so "right" means within one level of the exact value.
                    let off = got[..3]
                        .iter()
                        .zip(c)
                        .map(|(g, w)| (i16::from(*g) - i16::from(*w)).abs())
                        .max()
                        .unwrap_or(0);
                    (off > 1).then(|| format!("{c:?}->{:?}", &got[..3]))
                })
                .collect();
            let (levels, band) = banding(f, built.gradient_row);
            let (max, mean) = diff(f, reference, built.blur_rect);
            let (dmax, dmean) = diff(f, reference, built.dark_blur_rect);
            let (fmax, fmean) = diff(f, reference, built.fade_rect);
            let r = built.dark_blur_rect;
            let (dlevels, dband) = banding(
                f,
                (
                    (r.y + r.h * 0.5) as u32,
                    r.x as u32 + 2,
                    r.right() as u32 - 2,
                ),
            );
            println!(
                "  {name:<17} | {:>2}/{} {}| {levels:>3}, {band:>3} px | {max:>3}, {mean:.3} \
                 | dark blur {dmax}, {dmean:.3}, levels {dlevels}, band {dband} px | fade {fmax}, {fmean:.3}",
                built.patches.len() - wrong.len(),
                built.patches.len(),
                if wrong.is_empty() {
                    String::new()
                } else {
                    format!("(wrong: {}) ", wrong.join(" "))
                }
            );
        }
        println!(
            "  GPU memory MiB, one output: format, frost | scene, blur pyramid, blur copies, total"
        );
        let mib = |b: u64| b as f64 / 1_048_576.0;
        for (format, half, scene, pyr, glass, total) in memory {
            println!(
                "  {format:?} {} | {:.1}, {:.1}, {:.1}, {:.1}",
                if half { "half" } else { "full" },
                mib(scene),
                mib(pyr),
                mib(glass),
                mib(total)
            );
        }

        // Pictures: the blurred window's edge over the stripes, and the gradient, per config.
        let br = built.blur_rect;
        let edge = Rect::new(br.right() - 240.0, br.y + br.h * 0.4, 400.0, 240.0);
        let grad = Rect::new(
            0.0,
            (built.gradient_row.0 - 60) as f32,
            out.width as f32 / 2.0,
            120.0,
        );
        let dark = built.dark_blur_rect;
        let fade = built.fade_rect;
        for (what, r) in [
            ("blur-edge", edge),
            ("gradient", grad),
            ("dark-blur", dark),
            ("fade", fade),
        ] {
            let crops: Vec<RgbaFrame> = frames.iter().map(|(_, f)| crop(f, r)).collect();
            // The difference from RGBA16F with full frost, times 16, under each crop.
            let base = &crops[0];
            let amplified: Vec<RgbaFrame> = crops
                .iter()
                .map(|c| {
                    let mut d = RgbaFrame::new(c.width, c.height);
                    for y in 0..c.height {
                        for x in 0..c.width {
                            let (p, q) = (c.pixel(x, y), base.pixel(x, y));
                            let v = |i: usize| (p[i].abs_diff(q[i]) as u32 * 16).min(255) as u8;
                            d.set_pixel(x, y, [v(0), v(1), v(2), 255]);
                        }
                    }
                    d
                })
                .collect();
            let refs: Vec<&RgbaFrame> = amplified.iter().collect();
            RgbaFrame::horizontal_strip(&refs, 8, [255, 0, 255, 255])
                .save_png(dir.join(format!("{}-{what}-diff16.png", out.name)))
                .expect("png");
            for ((name, _), c) in frames.iter().zip(&crops) {
                c.save_png(dir.join(format!("{}-{what}-{name}.png", out.name)))
                    .expect("png");
            }
            let refs: Vec<&RgbaFrame> = crops.iter().collect();
            RgbaFrame::horizontal_strip(&refs, 8, [255, 0, 255, 255])
                .save_png(dir.join(format!("{}-{what}-all.png", out.name)))
                .expect("png");
        }
        frames[0]
            .1
            .save_png(dir.join(format!("{}-full-Rgba16F.png", out.name)))
            .expect("png");
        gpu.textures = textures;
    }
    println!("\npictures in {}", dir.display());
    g_scene_memory();
}

/// Landing G's set-up (gpu_reuse.rs `blurred`: a wallpaper on each output, two blurred windows on
/// the panel, one on the external screen) at the session's sizes: 2880x1800 at scale 2 and
/// 3840x2160 at scale 1.5, both outputs drawn by one renderer.
fn g_scene_memory() {
    let laptop = (Rect::new(0.0, 0.0, 1440.0, 900.0), 2.0f32);
    let external = (Rect::new(1440.0, 0.0, 2560.0, 1440.0), 1.5f32);
    println!(
        "\nG's scene on both session outputs, GPU memory MiB: total, scene, blur pyramid, blur copies"
    );
    for half in [false, true] {
        for format in FORMATS {
            let mut gpu = render_node(3840, 2160);
            let mut scene = SceneGraph::new();
            for (n, (rect, s)) in [laptop, external].into_iter().enumerate() {
                let id = 1 + n as u64;
                let (w, h) = ((rect.w * s) as u32, (rect.h * s) as u32);
                gpu.import_rgba(id, w, h, &[90, 90, 90, 255].repeat((w * h) as usize))
                    .expect("upload");
                let wall = scene.surfaces.create_surface();
                scene
                    .surfaces
                    .commit_buffer(wall, Some(buffer(id, w, h, true)), vec![]);
                let node = scene.add_node(
                    scene.root,
                    SceneNodeKind::LayerSurface {
                        surface: wall,
                        namespace: "wallpaper".into(),
                    },
                    rect,
                );
                scene.get_mut(node).unwrap().z_index = -500;
            }
            let (l, ls) = laptop;
            let (e, es) = external;
            for (n, (rect, s)) in [
                (Rect::new(20.0, 20.0, 700.0, 860.0), ls),
                (Rect::new(720.0, 20.0, 700.0, 860.0), ls),
                (Rect::new(e.x + 20.0, 20.0, 2520.0, 1400.0), es),
            ]
            .into_iter()
            .enumerate()
            {
                plain_window(
                    &mut gpu,
                    &mut scene,
                    10 + n as u64,
                    rect,
                    s,
                    [60, 60, 60, 200],
                    10,
                    1.0,
                    true,
                );
            }
            let tex: HashMap<_, _> = std::mem::take(&mut gpu.textures);
            gpu.backend.set_scene_format(format);
            gpu.backend.set_half_frost(half);
            for (rect, s) in [(l, ls), (e, es)] {
                let g = RenderGraph::compile_for_output(
                    &scene,
                    rect,
                    vec![rect],
                    KmsCapabilities {
                        scale: s,
                        ..KmsCapabilities::default()
                    },
                    None,
                );
                gpu.render_frame(&g, &tex).expect("render");
            }
            let m = gpu.backend().gpu_memory();
            let mib = |b: u64| b as f64 / 1_048_576.0;
            println!(
                "  {format:?} {} | {:.1}, {:.1}, {:.1}, {:.1}",
                if half { "half" } else { "full" },
                mib(m.total),
                mib(m.scene),
                mib(m.blur_pyramid),
                mib(m.glass)
            );
            gpu.textures = tex;
        }
    }
}

/// Content that needs half floats gets them whatever the SDR format is, and keeps them for
/// `FLOAT_HOLD` after it is gone; everything else uses the SDR format, on HDR outputs too.
#[test]
fn half_float_scene_targets_follow_the_content() {
    use poise_render::gles::{FLOAT_HOLD, scene_format_for};
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let late = Duration::from_millis(1);
    for sdr in FORMATS {
        let float = TargetFormat::Rgba16F;
        assert_eq!(scene_format_for(false, None, t0, sdr), sdr);
        assert_eq!(scene_format_for(true, None, t0, sdr), float);
        let held = t0 + FLOAT_HOLD - late;
        assert_eq!(scene_format_for(false, Some(t0), held, sdr), float);
        let over = t0 + FLOAT_HOLD + late;
        assert_eq!(scene_format_for(false, Some(t0), over, sdr), sdr);
        assert_eq!(scene_format_for(true, Some(t0), over, sdr), float);
    }
}
