//! What no golden scene draws, by both renderers: every kind of op and pass by itself, at whole
//! and fractional scales. `support/mirror.rs` has the rule the two pictures are held to.

#[path = "support/mirror.rs"]
mod mirror;

use mirror::Mirror;
use poise_math::{ColorDescription, LinearRgba, Mat4, Rect, RenderingIntent, Squircle, Srgba};
use poise_render::{CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, RenderPass, RgbaFrame};
use poise_scene::{BufferHandle, EffectShape, SceneGraph, SceneNodeId, SurfaceId};
use poise_types::{FontFamily, TextFont, Wallpaper};
use poise_wm::{LayerEffects, WindowBlur};

const OUTPUT: Rect = Rect::new(100.0, 50.0, 400.0, 300.0);
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

fn graph(scale: f32, passes: Vec<PassKind>) -> RenderGraph {
    let mut graph = RenderGraph::compile(&SceneGraph::new(), OUTPUT, vec![OUTPUT]);
    graph.kms_plan.scale = scale;
    graph.kms_plan.cursor = CursorPlanePlan::Hidden;
    graph.direct_scanout = false;
    graph.passes = passes
        .into_iter()
        .enumerate()
        .map(|(id, kind)| RenderPass {
            id: PassId(id),
            depends_on: vec![],
            kind,
        })
        .collect();
    graph
}

fn draw(gpu: &mut Mirror, graph: &RenderGraph) -> RgbaFrame {
    gpu.render_uploaded(graph).expect("render")
}

/// Client pixels: a soft gradient with hard stripes, and an alpha ramp when `translucent`.
fn pixels(w: u32, h: u32, seed: u32, translucent: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let stripe = (x / 7 + y / 5 + seed) % 3 == 0;
            let rgb = if stripe {
                [230, 120 + (seed * 40 % 100) as u8, 60]
            } else {
                [(x * 255 / w) as u8, (y * 255 / h) as u8, 140]
            };
            let a = if translucent {
                40 + (x * 200 / w) as u8
            } else {
                255
            };
            // Clients send premultiplied colours.
            out.extend(rgb.map(|c| (u32::from(c) * u32::from(a) / 255) as u8));
            out.push(a);
        }
    }
    out
}

fn buffer(id: u64, width: u32, height: u32, opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width,
        height,
        opaque,
        generation: id,
    }
}

/// Buffers 1 (opaque, 200x150), 2 (translucent, 200x150) and 3 (opaque, 260x110).
fn gpu() -> Mirror {
    let mut gpu = Mirror::new_software().expect("llvmpipe and Lavapipe");
    gpu.import_rgba(1, 200, 150, &pixels(200, 150, 0, false))
        .unwrap();
    gpu.import_rgba(2, 200, 150, &pixels(200, 150, 1, true))
        .unwrap();
    gpu.import_rgba(3, 260, 110, &pixels(260, 110, 2, false))
        .unwrap();
    gpu
}

fn at(r: Rect) -> Mat4 {
    Mat4::translation(r.x, r.y, 0.0)
}

fn local(r: Rect) -> Rect {
    Rect::new(0.0, 0.0, r.w, r.h)
}

fn solid(rect: Rect, color: LinearRgba, clip: Option<Squircle>) -> DrawOp {
    DrawOp::SolidRect {
        rect,
        local_rect: local(rect),
        world_transform: at(rect),
        color,
        opacity: 1.0,
        clip,
    }
}

fn surface(buffer: BufferHandle, rect: Rect) -> DrawOp {
    DrawOp::Surface {
        node_id: SceneNodeId(1),
        surface: SurfaceId(1),
        buffer,
        src_rect: None,
        local_rect: local(rect),
        world_transform: at(rect),
        world_bounds: rect,
        opacity: 1.0,
        clip: None,
        fill_key: None,
        srgb_blend: true,
        is_clone: false,
        mipmapped: false,
        color_description: ColorDescription::srgb(),
        rendering_intent: RenderingIntent::Perceptual,
    }
}

/// Something with detail under the op in question.
fn backdrop() -> Vec<DrawOp> {
    vec![
        surface(
            buffer(1, 200, 150, true),
            Rect::new(110.0, 60.0, 200.0, 150.0),
        ),
        surface(
            buffer(3, 260, 110, true),
            Rect::new(200.0, 210.0, 260.0, 110.0),
        ),
        solid(
            Rect::new(330.0, 70.0, 130.0, 100.0),
            LinearRgba::new(0.1, 0.5, 0.2, 1.0),
            Some(Squircle::smooth(14.0)),
        ),
    ]
}

fn over_backdrop(ops: impl IntoIterator<Item = DrawOp>) -> PassKind {
    PassKind::MainComposite {
        ops: backdrop().into_iter().chain(ops).collect(),
    }
}

type Change = Box<dyn Fn(&mut DrawOp)>;

fn tilted(r: Rect) -> Mat4 {
    let (sin, cos) = 0.2f32.sin_cos();
    let mut m = at(r);
    m.cols[0] = [cos, sin, 0.0, 0.0];
    m.cols[1] = [-sin, cos, 0.0, 0.0];
    m
}

#[test]
fn an_opaque_client_at_its_own_size_keeps_its_pixels() {
    let mut gpu = gpu();
    let rect = Rect::new(110.0, 60.0, 200.0, 150.0);
    let ops = vec![surface(buffer(1, 200, 150, true), rect)];
    let g = graph(1.0, vec![PassKind::MainComposite { ops }]);
    draw(&mut gpu, &g);
    let (_, frame) = gpu.vulkan.as_mut().unwrap().render_rgba(&g).unwrap();
    let source = pixels(200, 150, 0, false);
    for y in 0..150 {
        for x in 0..200 {
            let i = ((y * 200 + x) * 4) as usize;
            let got = frame.pixel(x + 10, y + 10);
            // The last pass dithers by 0.75 of a step, on both renderers.
            let close = (0..4).all(|c| got[c].abs_diff(source[i + c]) <= 1);
            assert!(
                close,
                "client pixel {x},{y}: {got:?}, want {:?}",
                &source[i..i + 4]
            );
        }
    }
}

#[test]
fn surfaces_translucent_cropped_scaled_tilted_and_keyed() {
    let mut gpu = gpu();
    for scale in SCALES {
        let translucent = buffer(2, 200, 150, false);
        let rect = Rect::new(150.0, 90.0, 200.0, 150.0);
        let base = surface(translucent, rect);
        let variants: Vec<(&str, Change)> = vec![
            ("srgb blend", Box::new(|_| {})),
            (
                "linear blend",
                Box::new(|op| {
                    if let DrawOp::Surface { srgb_blend, .. } = op {
                        *srgb_blend = false;
                    }
                }),
            ),
            (
                "half faded and rounded",
                Box::new(|op| {
                    if let DrawOp::Surface { opacity, clip, .. } = op {
                        *opacity = 0.5;
                        *clip = Some(Squircle::smooth(18.0));
                    }
                }),
            ),
            (
                "cropped",
                Box::new(|op| {
                    if let DrawOp::Surface { src_rect, .. } = op {
                        *src_rect = Some(Rect::new(20.0, 30.0, 100.0, 75.0));
                    }
                }),
            ),
            (
                "tilted",
                Box::new(move |op| {
                    if let DrawOp::Surface {
                        world_transform,
                        clip,
                        ..
                    } = op
                    {
                        *world_transform = tilted(rect);
                        *clip = Some(Squircle::smooth(12.0));
                    }
                }),
            ),
            (
                "missing buffer",
                Box::new(|op| {
                    if let DrawOp::Surface { buffer, .. } = op {
                        buffer.id = 99;
                    }
                }),
            ),
        ];
        for (name, change) in variants {
            let mut op = base.clone();
            change(&mut op);
            eprintln!("{name} at {scale}");
            draw(&mut gpu, &graph(scale, vec![over_backdrop([op])]));
        }
    }
}

#[test]
fn thumbnails_use_the_same_pyramid() {
    let mut gpu = gpu();
    for scale in SCALES {
        let small = Rect::new(320.0, 200.0, 57.0, 43.0);
        let mut op = surface(buffer(1, 200, 150, true), small);
        if let DrawOp::Surface {
            mipmapped,
            is_clone,
            clip,
            ..
        } = &mut op
        {
            (*mipmapped, *is_clone) = (true, true);
            *clip = Some(Squircle::smooth(6.0));
        }
        let pyramid = PassKind::MipmapDownscale {
            source: SurfaceId(1),
            buffer: buffer(1, 200, 150, true),
        };
        draw(&mut gpu, &graph(scale, vec![pyramid, over_backdrop([op])]));
    }
}

#[test]
fn crossfades_with_and_without_an_edge_colour() {
    let mut gpu = gpu();
    let rect = Rect::new(130.0, 70.0, 230.0, 160.0);
    for scale in SCALES {
        for (old, new, edge, fill, opacity) in [
            (1, 3, None, 1.0, 1.0),
            (1, 3, Some(LinearRgba::new(0.2, 0.1, 0.4, 1.0)), 0.6, 1.0),
            (2, 3, None, 0.0, 0.7),
            (2, 99, None, 1.0, 1.0),
        ] {
            let handle = |id| match id {
                3 => buffer(3, 260, 110, true),
                id => buffer(id, 200, 150, id == 1),
            };
            let size = |b: BufferHandle| (b.width as f32, b.height as f32);
            for blend in [0.0, 0.35, 1.0] {
                let op = DrawOp::CrossfadeSurface {
                    node_id: SceneNodeId(1),
                    surface: SurfaceId(1),
                    old_buffer: handle(old),
                    old_src_rect: None,
                    old_logical_size: size(handle(old)),
                    new_buffer: handle(new),
                    new_src_rect: None,
                    new_logical_size: size(handle(new)),
                    local_rect: local(rect),
                    world_transform: at(rect),
                    world_bounds: rect,
                    blend,
                    edge_fill_color: edge,
                    edge_fill_alpha: fill,
                    opacity,
                    clip: Some(Squircle::smooth(12.0)),
                    srgb_blend: true,
                    color_description: ColorDescription::srgb(),
                    rendering_intent: RenderingIntent::Perceptual,
                };
                draw(&mut gpu, &graph(scale, vec![over_backdrop([op])]));
            }
        }
    }
}

#[test]
fn a_group_is_clipped_once() {
    let mut gpu = gpu();
    // Off the pixel grid on purpose.
    let bounds = Rect::new(140.3, 80.7, 220.0, 170.0);
    for scale in SCALES {
        let group = PassKind::OffscreenGroup {
            node_id: SceneNodeId(1),
            surface: SurfaceId(1),
            clip: Squircle::smooth(20.0),
            bounds,
            ops: vec![
                surface(
                    buffer(1, 200, 150, true),
                    Rect::new(bounds.x, bounds.y, 200.0, 150.0),
                ),
                surface(
                    buffer(2, 200, 150, false),
                    Rect::new(bounds.x + 20.0, bounds.y + 20.0, 200.0, 150.0),
                ),
            ],
        };
        let op = DrawOp::OffscreenGroup {
            pass_id: PassId(0),
            bounds,
            local_rect: local(bounds),
            world_transform: at(bounds),
            clip: Squircle::smooth(20.0),
            opacity: 0.8,
        };
        draw(&mut gpu, &graph(scale, vec![group, over_backdrop([op])]));
    }
}

#[test]
fn blurs_xray_and_clips() {
    draw_blurs(&mut gpu(), 0.0);
}

/// The grain is a hash that multiplies the texture coordinate by 1689 and more. Where the two
/// rasterisers round a coordinate to neighbouring floats, that pixel gets an unrelated grain value
/// (about 0.2 % of the pixels), within the grain's own range: at 0.02 that
/// is 5 of 255, and 1 more for the dither.
#[test]
fn blurs_with_grain() {
    let mut gpu = gpu();
    gpu.max_outliers = 0.004;
    gpu.ceiling = 7;
    draw_blurs(&mut gpu, 0.02);
}

fn draw_blurs(gpu: &mut Mirror, noise: f32) {
    let rect = Rect::new(160.0, 90.0, 240.0, 180.0);
    let clip = Rect::new(180.4, 100.2, 150.0, 140.0);
    for scale in SCALES {
        for (passes, xray, clipped) in [(1, false, false), (3, false, true), (2, true, false)] {
            let blur = WindowBlur {
                enabled: true,
                passes,
                radius: 5.0,
                noise,
                brightness: 0.9,
                contrast: 1.1,
                saturation: 1.3,
                xray,
            };
            let mut ops = backdrop();
            if xray {
                ops.push(DrawOp::XrayBlur { blur });
                ops.push(solid(rect, LinearRgba::new(0.8, 0.1, 0.1, 1.0), None));
            }
            if clipped {
                ops.push(DrawOp::Clip { rect: Some(clip) });
            }
            ops.push(DrawOp::BackdropBlurOverlay {
                node_id: SceneNodeId(1),
                rect,
                local_rect: local(rect),
                world_transform: at(rect),
                blur,
                xray,
                opacity: 0.9,
                clip: Some(Squircle::smooth(16.0)),
            });
            if clipped {
                ops.push(DrawOp::Clip { rect: None });
                ops.push(solid(
                    Rect::new(420.0, 280.0, 60.0, 40.0),
                    LinearRgba::new(0.2, 0.2, 0.9, 1.0),
                    None,
                ));
            }
            let g = graph(
                scale,
                vec![
                    PassKind::BackdropBlur {
                        region: rect,
                        blur,
                        xray,
                    },
                    PassKind::MainComposite { ops },
                ],
            );
            draw(gpu, &g);
        }
    }
}

#[test]
fn glass_shadows_and_text() {
    let mut gpu = gpu();
    let origin = Rect::new(150.0, 100.0, 260.0, 150.0);
    for scale in SCALES {
        for directives in ["liquid_glass enable", "blur enable"] {
            let mut material = LayerEffects::default();
            material.apply_directives(directives).unwrap();
            let shapes = vec![EffectShape {
                rect: Rect::new(0.0, 0.0, origin.w, origin.h),
                radii: [24.0, 8.0, 24.0, 8.0],
                feather: 2.0,
            }];
            let card = Rect::new(330.0, 220.0, 120.0, 80.0);
            let ops = [
                DrawOp::WindowShadow {
                    window: card,
                    clip: Some(Squircle::smooth(12.0)),
                    color: Srgba::new(0.0, 0.0, 0.0, 0.6),
                    blur_radius: 24.0,
                    offset: [3.0, 8.0],
                    opacity: 0.8,
                },
                solid(
                    card,
                    LinearRgba::new(0.05, 0.05, 0.08, 0.9),
                    Some(Squircle::smooth(12.0)),
                ),
                DrawOp::LiquidGlassOverlay {
                    node_id: SceneNodeId(1),
                    origin,
                    shapes: shapes.clone(),
                    material: material.clone(),
                    effective_alpha: 0.95,
                    surface_buffer: None,
                    surface_src_rect: None,
                },
                DrawOp::Text {
                    rect: Rect::new(170.0, 120.0, 220.0, 24.0),
                    local_rect: Rect::new(0.0, 0.0, 220.0, 24.0),
                    world_transform: Mat4::translation(170.0, 120.0, 0.0),
                    text: "Hamburgefonstiv 0123 \u{1f980}".to_string(),
                    color: LinearRgba::new(0.9, 0.9, 1.0, 1.0),
                    font_size: 15.0,
                    font: TextFont {
                        family: FontFamily::default(),
                        ..TextFont::default()
                    },
                    opacity: 0.9,
                },
            ];
            let glass = PassKind::LiquidGlass {
                node_id: SceneNodeId(1),
                shapes,
                effective_alpha: 0.95,
                scaled_frost_radius: material.frost_radius,
                material,
            };
            draw(&mut gpu, &graph(scale, vec![glass, over_backdrop(ops)]));
        }
    }
}

#[test]
fn wallpaper_cursor_and_direct_scanout() {
    let mut gpu = gpu();
    let path = std::env::temp_dir().join(format!("poise-parity-{}.png", std::process::id()));
    RgbaFrame::from_rgba(320, 90, pixels(320, 90, 1, false))
        .unwrap()
        .save_png(&path)
        .unwrap();
    let wallpapers = [
        Wallpaper::Image(path.clone()),
        Wallpaper::Color([40, 90, 160]),
    ];
    for wallpaper in wallpapers {
        gpu.set_wallpaper(&wallpaper);
        for scale in SCALES {
            for cursor in [Some(buffer(2, 200, 150, false)), None] {
                let mut g = graph(
                    scale,
                    vec![over_backdrop([
                        // The desktop's own background gives way to the wallpaper.
                        solid(OUTPUT, LinearRgba::new(0.3, 0.0, 0.0, 1.0), None),
                    ])],
                );
                g.kms_plan.cursor = CursorPlanePlan::SoftwareComposite {
                    surface: None,
                    buffer: cursor,
                    logical_x: 300.5,
                    logical_y: 200.25,
                    width: 32,
                    height: 24,
                };
                draw(&mut gpu, &g);
            }
        }
    }
    let _ = std::fs::remove_file(path);
    let scanout = PassKind::DirectScanout {
        surface: SurfaceId(1),
        buffer: buffer(1, 200, 150, true),
    };
    draw(&mut gpu, &graph(1.0, vec![scanout]));
}

#[test]
fn the_wallpaper_fades_in_over_the_desktop() {
    let mut gpu = gpu();
    // First the black stand-in, then a wallpaper.
    for wallpaper in [None, Some(Wallpaper::Color([40, 90, 160]))] {
        if let Some(wallpaper) = &wallpaper {
            gpu.set_wallpaper(wallpaper);
        }
        for scale in SCALES {
            for opacity in [0.3, 1.0] {
                let fade = DrawOp::Wallpaper {
                    rect: OUTPUT,
                    opacity,
                };
                draw(&mut gpu, &graph(scale, vec![over_backdrop([fade])]));
            }
        }
    }
}

#[test]
fn an_hdr_output_gets_the_same_signal() {
    let mut gpu = gpu();
    let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    let scrgb = ColorDescription::windows_scrgb();
    for (output, client) in [
        (hdr10.clone(), hdr10.clone()),
        (hdr10.clone(), scrgb.clone()),
        (hdr10.clone(), ColorDescription::srgb()),
        (scrgb.clone(), hdr10),
        (scrgb.clone(), scrgb.clone()),
        (scrgb, ColorDescription::srgb()),
    ] {
        let mut op = surface(
            buffer(2, 200, 150, false),
            Rect::new(150.0, 90.0, 200.0, 150.0),
        );
        if let DrawOp::Surface {
            color_description, ..
        } = &mut op
        {
            *color_description = client;
        }
        let mut g = graph(1.5, vec![over_backdrop([op])]);
        g.output_color = output;
        draw(&mut gpu, &g);
    }
}

/// A gamma-control ramp changes, stays away for an SDR output, and comes back.
#[test]
fn an_hdr_output_applies_the_gamma_ramp() {
    let mut gpu = gpu();
    let ramp = |tops: [f32; 3], size: usize| -> std::sync::Arc<[u16]> {
        tops.iter()
            .flat_map(|top| {
                (0..size)
                    .map(move |i| (top * i as f32 / (size - 1) as f32 * f32::from(u16::MAX)) as u16)
            })
            .collect()
    };
    let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    let night = ramp([1.0, 0.8, 0.5], 1024);
    for (output, ramp) in [
        (hdr10.clone(), Some(night.clone())),
        (ColorDescription::srgb(), Some(night.clone())),
        (hdr10.clone(), Some(night)),
        (hdr10.clone(), Some(ramp([0.6, 1.0, 1.0], 256))),
        (hdr10, None),
    ] {
        let op = surface(
            buffer(2, 200, 150, false),
            Rect::new(150.0, 90.0, 200.0, 150.0),
        );
        let mut g = graph(1.0, vec![over_backdrop([op])]);
        g.output_color = output;
        g.sdr_ramp = ramp;
        draw(&mut gpu, &g);
    }
}

/// The pyramid is decoded as sRGB, so a thumbnail of an HDR client is drawn from its buffer.
#[test]
fn an_hdr_client_has_no_pyramid() {
    let mut gpu = gpu();
    let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    for output in [ColorDescription::srgb(), hdr10.clone()] {
        let mut op = surface(
            buffer(1, 200, 150, true),
            Rect::new(320.0, 200.0, 57.0, 43.0),
        );
        if let DrawOp::Surface {
            mipmapped,
            is_clone,
            color_description,
            ..
        } = &mut op
        {
            (*mipmapped, *is_clone) = (true, true);
            *color_description = hdr10.clone();
        }
        let pyramid = PassKind::MipmapDownscale {
            source: SurfaceId(1),
            buffer: buffer(1, 200, 150, true),
        };
        let mut g = graph(1.0, vec![pyramid, over_backdrop([op])]);
        g.output_color = output;
        draw(&mut gpu, &g);
    }
}

#[test]
fn a_custom_shader_is_an_error_not_a_wrong_picture() {
    let mut gpu = gpu();
    let mut g = graph(1.0, vec![over_backdrop([])]);
    g.push_custom_pass(poise_render::CustomPassSpec {
        effect_id: "warp".to_string(),
        region: None,
        uniforms: vec![],
        reads_scene: false,
    });
    let vulkan = gpu.vulkan.as_mut().unwrap();
    let err = vulkan.render_rgba(&g).unwrap_err().to_string();
    assert!(err.contains("warp"), "{err}");
    // The next frame is fine again.
    g.passes.pop();
    draw(&mut gpu, &g);
}
