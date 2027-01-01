//! What no golden scene draws, by both renderers: every kind of op and pass by itself, at whole
//! and fractional scales. `support/mirror.rs` has the rule the two pictures are held to.

use crate::support::worst_delta;

use crate::support::mirror;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use mirror::Mirror;
use poise_math::{ColorDescription, LinearRgba, Mat4, Rect, RenderingIntent, Squircle, Srgba};
use poise_render::gles::{DEFAULT_CLEAR_LINEAR, GlesRenderer, target_allocations};
use poise_render::{
    CaptureLook, CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, RenderPass, RgbaFrame,
    TargetFormat, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{BufferHandle, EffectShape, HeavySides, RoundedRect, SceneGraph, SceneNodeId};
use poise_types::{FontFamily, TextFont, Wallpaper};
use poise_types::{LayerEffects, WindowBlur};
use poise_types::{OutputTransform, SurfaceId};
use worst_delta::worst_delta;

const OUTPUT: Rect = Rect::new(100.0, 50.0, 400.0, 300.0);
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

fn graph(scale: f32, passes: Vec<PassKind>) -> RenderGraph {
    graph_of(OUTPUT, scale, passes)
}

fn graph_of(output: Rect, scale: f32, passes: Vec<PassKind>) -> RenderGraph {
    let mut graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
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
        turn: OutputTransform::Normal,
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
        rounded: None,
        fill_key: None,
        srgb_blend: true,
        is_clone: false,
        mipmapped: false,
        color_description: ColorDescription::srgb(),
        rendering_intent: RenderingIntent::Perceptual,
    }
}

fn crossfade(
    (old, new): (BufferHandle, BufferHandle),
    rect: Rect,
    blend: f32,
    opacity: f32,
    clip: Squircle,
) -> DrawOp {
    let size = |b: BufferHandle| (b.width as f32, b.height as f32);
    DrawOp::CrossfadeSurface {
        node_id: SceneNodeId(1),
        surface: SurfaceId(1),
        old_buffer: old,
        old_src_rect: None,
        old_logical_size: size(old),
        new_buffer: new,
        new_src_rect: None,
        new_logical_size: size(new),
        local_rect: local(rect),
        world_transform: at(rect),
        world_bounds: rect,
        blend,
        opacity,
        clip: Some(clip),
        srgb_blend: true,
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
                "a part, cut by a shape larger than it",
                Box::new(move |op| {
                    if let DrawOp::Surface {
                        src_rect, rounded, ..
                    } = op
                    {
                        *src_rect = Some(Rect::new(20.0, 30.0, 100.0, 75.0));
                        *rounded = Some(RoundedRect {
                            rect: Rect::new(-20.0, 0.0, rect.w + 20.0, rect.h),
                            radii: [40.0, 25.0, 0.0, 12.0],
                        });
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
            at: Rect::new(0.0, 0.0, 200.0, 150.0),
        };
        draw(
            &mut gpu,
            &graph(scale, vec![pyramid.clone(), over_backdrop([op])]),
        );

        // A window in a picture of the overview: its own size, in a space that is scaled.
        let window = Rect::new(320.0, 200.0, 200.0, 150.0);
        let mut op = surface(buffer(1, 200, 150, true), window);
        if let DrawOp::Surface {
            mipmapped,
            world_transform,
            world_bounds,
            ..
        } = &mut op
        {
            *mipmapped = true;
            *world_transform = *world_transform * Mat4::scale(0.25, 0.25, 1.0);
            *world_bounds = Rect::new(320.0, 200.0, 50.0, 37.5);
        }
        draw(&mut gpu, &graph(scale, vec![pyramid, over_backdrop([op])]));
    }
}

#[test]
fn crossfades() {
    let mut gpu = gpu();
    let rect = Rect::new(130.0, 70.0, 230.0, 160.0);
    for scale in SCALES {
        for (old, new, opacity) in [(1, 3, 1.0), (2, 3, 0.7), (2, 99, 1.0)] {
            let handle = |id| match id {
                3 => buffer(3, 260, 110, true),
                id => buffer(id, 200, 150, id == 1),
            };
            for blend in [0.0, 0.35, 1.0] {
                let clip = Squircle::smooth(12.0);
                let op = crossfade((handle(old), handle(new)), rect, blend, opacity, clip);
                draw(&mut gpu, &graph(scale, vec![over_backdrop([op])]));
            }
        }
    }
}

/// Where a picture of 200x150 that is stored with `turn` has the pixel that shows at `(x, y)`: the
/// words of `wl_output.transform`, flipped around the vertical axis first, then turned against the
/// clock.
fn stored_at(turn: OutputTransform, x: u32, y: u32) -> (u32, u32) {
    let (w, h) = (200, 150);
    let turn = turn.wl_value();
    let x = if turn >= 4 { w - 1 - x } else { x };
    match turn % 4 {
        0 => (x, y),
        1 => (y, w - 1 - x),
        2 => (w - 1 - x, h - 1 - y),
        _ => (h - 1 - y, x),
    }
}

/// Wherever a client's picture is drawn, and with every way of storing it.
#[test]
fn a_turned_picture_looks_as_one_that_is_not() {
    let mut gpu = gpu();
    let shown = pixels(200, 150, 1, true);
    let turned = |turn: OutputTransform| BufferHandle {
        turn,
        ..buffer(20 + u64::from(turn.wl_value()), 200, 150, false)
    };
    for turn in OutputTransform::ALL {
        let (w, h) = turned(turn).stored_size();
        let mut stored = vec![0; shown.len()];
        for (i, pixel) in shown.chunks_exact(4).enumerate() {
            let (x, y) = stored_at(turn, i as u32 % 200, i as u32 / 200);
            let at = (y * w + x) as usize * 4;
            stored[at..at + 4].copy_from_slice(pixel);
        }
        gpu.import_rgba(turned(turn).id, w, h, &stored).unwrap();
    }
    let rect = Rect::new(150.0, 90.0, 200.0, 150.0);
    let crop = Some(Rect::new(20.0, 30.0, 100.0, 75.0));
    let other = buffer(3, 260, 110, true);
    let fade = |pair| {
        let place = Rect::new(130.0, 70.0, 230.0, 160.0);
        let mut op = crossfade(pair, place, 0.4, 0.9, Squircle::smooth(12.0));
        if let DrawOp::CrossfadeSurface {
            old_buffer,
            old_src_rect,
            new_src_rect,
            ..
        } = &mut op
        {
            let old = old_buffer.id != other.id;
            *(if old { old_src_rect } else { new_src_rect }) = crop;
        }
        vec![over_backdrop([op])]
    };
    let window = |change: &dyn Fn(&mut Option<Rect>, &mut Mat4, &mut bool), buffer| {
        let mut op = surface(buffer, rect);
        if let DrawOp::Surface {
            src_rect,
            world_transform,
            mipmapped,
            ..
        } = &mut op
        {
            change(src_rect, world_transform, mipmapped);
        }
        over_backdrop([op])
    };
    type Passes<'a> = Box<dyn Fn(BufferHandle) -> Vec<PassKind> + 'a>;
    let places: Vec<(&str, Passes)> = vec![
        ("whole", Box::new(|b| vec![window(&|_, _, _| {}, b)])),
        (
            "a part",
            Box::new(|b| vec![window(&|src, _, _| *src = crop, b)]),
        ),
        (
            "tilted",
            Box::new(|b| vec![window(&|_, at, _| *at = tilted(rect), b)]),
        ),
        ("fades out", Box::new(|b| fade((b, other)))),
        ("fades in", Box::new(|b| fade((other, b)))),
        (
            "small",
            Box::new(|b| {
                let copy = PassKind::MipmapDownscale {
                    source: SurfaceId(1),
                    buffer: b,
                    at: rect,
                };
                let small = |_: &mut Option<Rect>, at: &mut Mat4, mipmapped: &mut bool| {
                    *at = *at * Mat4::scale(0.25, 0.2, 1.0);
                    *mipmapped = true;
                };
                vec![copy, window(&small, b)]
            }),
        ),
        (
            "under glass",
            Box::new(|b| {
                let mut material = LayerEffects::default();
                // Only where the client's own picture is not clear.
                let on = "blur enable; blur_ignore_transparent enable";
                material.apply_directives(on).unwrap();
                let shapes = vec![EffectShape {
                    rect: local(rect),
                    radii: [24.0, 8.0, 24.0, 8.0],
                    feather: 2.0,
                }];
                let over = DrawOp::LiquidGlassOverlay {
                    node_id: SceneNodeId(1),
                    origin: rect,
                    shapes: shapes.clone(),
                    material: material.clone(),
                    effective_alpha: 0.95,
                    surface_buffer: Some(b),
                    surface_src_rect: crop,
                };
                let glass = PassKind::LiquidGlass {
                    node_id: SceneNodeId(1),
                    shapes,
                    effective_alpha: 0.95,
                    scaled_frost_radius: material.frost_radius,
                    material,
                };
                vec![glass, over_backdrop([over])]
            }),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, passes) in &places {
        // A small copy is filtered across and then down, as it is stored: one on its side takes them
        // in the other order.
        let most = if *name == "small" { 8 } else { 3 };
        let scales: &[f32] = if *name == "whole" {
            &[1.0, 1.5]
        } else {
            &[1.5]
        };
        for &scale in scales {
            let want = draw(
                &mut gpu,
                &graph(scale, passes(turned(OutputTransform::Normal))),
            );
            for turn in &OutputTransform::ALL[1..] {
                let got = draw(&mut gpu, &graph(scale, passes(turned(*turn))));
                let worst = worst_delta(&got, &want);
                if worst > most {
                    wrong.push(format!("{name} at {scale}, {turn:?}: {worst}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A title bar that comes or goes, and the content below it, are one window: at any height of the
/// bar their corners are those of the window, however each of the two is drawn.
#[test]
fn pieces_of_a_window_have_the_corners_of_the_whole() {
    let mut gpu = gpu();
    gpu.import_rgba(4, 200, 150, &[255; 200 * 150 * 4]).unwrap();
    let white = LinearRgba::new(1.0, 1.0, 1.0, 1.0);
    let whole = Rect::new(150.0, 90.0, 200.0, 150.0);
    let shape = Squircle::smooth(12.0);
    let buffer = buffer(4, 200, 150, true);
    let content = |kind: &str, rect: Rect, clip: Squircle| match kind {
        "solid" => solid(rect, white, Some(clip)),
        "surface" => {
            let mut op = surface(buffer, rect);
            if let DrawOp::Surface { clip: c, .. } = &mut op {
                *c = Some(clip);
            }
            op
        }
        _ => crossfade((buffer, buffer), rect, 0.5, 1.0, clip),
    };
    let mut wrong = Vec::new();
    for scale in SCALES {
        let ops = [solid(whole, white, Some(shape))];
        let want = draw(&mut gpu, &graph(scale, vec![over_backdrop(ops)]));
        for kind in ["solid", "surface", "crossfade"] {
            // On whole pixels at every scale.
            for high in [2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 16.0, 22.0, 26.0, 40.0] {
                let bar = Rect::new(whole.x, whole.y, whole.w, high);
                let below = Rect::new(whole.x, bar.bottom(), whole.w, whole.h - high);
                let ops = [
                    solid(bar, white, Some(shape.going_on([0.0, below.h]))),
                    content(kind, below, shape.going_on([high, 0.0])),
                ];
                let got = draw(&mut gpu, &graph(scale, vec![over_backdrop(ops)]));
                let worst = worst_delta(&got, &want);
                // The edge of a texture is a little softer than that of a colour.
                if worst > 8 {
                    wrong.push(format!("{kind} at {scale}, a bar of {high}: {worst}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn outlines_whole_and_faded() {
    let mut gpu = gpu();
    let rect = Rect::new(150.0, 90.0, 200.0, 150.0);
    for scale in SCALES {
        let heavy = HeavySides {
            by: [0.0, 1.5, 4.0, 0.0],
            color: LinearRgba::new(0.9, 0.3, 0.02, 1.0),
        };
        for (opacity, clip, heavy) in [
            (1.0, None, None),
            (0.35, None, None),
            (0.35, Some(Squircle::smooth(14.0)), None),
            (1.0, None, Some(heavy)),
            (1.0, Some(Squircle::smooth(14.0)), Some(heavy)),
            (0.35, Some(Squircle::smooth(14.0)), Some(heavy)),
        ] {
            let op = DrawOp::HaloOutline {
                rect,
                local_rect: local(rect),
                world_transform: at(rect),
                color: LinearRgba::new(0.14, 0.34, 0.15, 1.0),
                thickness: 3.0,
                heavy,
                opacity,
                clip,
                rim_highlight: 0.06,
            };
            draw(&mut gpu, &graph(scale, vec![over_backdrop([op])]));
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

/// The grain is a hash of the place on the screen that turns the last bit of an interpolated
/// coordinate into another value: half of the pixels get another speckle from another driver, and
/// neighbours may differ together by chance. What must match is what one can see: how strong the
/// grain is, and that it shifts no colour. The blur below it is compared pixel by pixel without
/// grain, also as sessions draw it ([`blurs_in_session_formats`]).
#[test]
fn blurs_with_grain() {
    const BLOCK: usize = 16;
    let mut gpu = gpu();
    session_formats(&mut gpu);
    let mut vulkan = gpu.vulkan.take().unwrap();
    // The GLES and the Vulkan picture of every frame, without grain and with it.
    let mut take = |noise: f32| {
        let mut frames = Vec::new();
        draw_blurs_with(&mut gpu, noise, &mut |gpu, g| {
            let b = vulkan.render_rgba(g).unwrap().1;
            frames.push([draw(gpu, g), b]);
        });
        frames
    };
    let (plain, grainy) = (take(0.0), take(0.02));
    for (i, (plain, grainy)) in plain.iter().zip(&grainy).enumerate() {
        let width = plain[0].width as usize;
        assert!(worst_delta(&grainy[0], &grainy[1]) <= 7, "frame {i}");
        // Of the grain itself: the sum of its squares, and its sum in each block.
        let grain = [0, 1].map(|r| {
            let (mut power, mut blocks) = (0.0, HashMap::new());
            for (at, (p, g)) in plain[r].data.iter().zip(&grainy[r].data).enumerate() {
                let d = f64::from(*g) - f64::from(*p);
                let (x, y) = (at / 4 % width, at / 4 / width);
                power += d * d;
                *blocks.entry((x / BLOCK, y / BLOCK, at % 4)).or_insert(0.0) += d;
            }
            (power, blocks)
        });
        let ratio = (grain[1].0 / grain[0].0).sqrt();
        assert!(grain[0].0 > 0.0, "frame {i} has no grain");
        assert!((ratio - 1.0).abs() < 0.05, "frame {i}: strength {ratio}");
        let mean = [0, 1].map(|r: usize| {
            for (block, sum) in &grain[r].1 {
                let off: f64 = sum / (BLOCK * BLOCK) as f64;
                assert!(off.abs() < 1.0, "frame {i}, block {block:?}: {off} off");
            }
            grain[r].1.values().sum::<f64>() / plain[r].data.len() as f64
        });
        let apart = (mean[0] - mean[1]).abs();
        assert!(apart < 0.1, "frame {i}: the averages are {apart} apart");
    }
    assert_eq!(vulkan.validation_messages(), Some(0));
}

/// As a session draws SDR outputs, with the usual tolerance.
#[test]
fn blurs_in_session_formats() {
    let mut gpu = gpu();
    session_formats(&mut gpu);
    draw_blurs(&mut gpu, 0.0);
}

fn session_formats(gpu: &mut Mirror) {
    gpu.set_scene_format(TargetFormat::Srgb8A8);
    gpu.set_half_frost(true);
}

fn draw_blurs(gpu: &mut Mirror, noise: f32) {
    draw_blurs_with(gpu, noise, &mut |gpu, g| {
        draw(gpu, g);
    });
}

fn draw_blurs_with(gpu: &mut Mirror, noise: f32, each: &mut dyn FnMut(&mut Mirror, &RenderGraph)) {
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
            each(gpu, &g);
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

/// The scene is only cleared when no wallpaper covers it. Nothing of the frame before may show:
/// not without a wallpaper, not beside a picture of another shape, not through a translucent one.
#[test]
fn nothing_of_the_last_frame_shows_through_the_background() {
    // Small: there are 189 pairs of a background and what is on it, and the corners tell.
    const OUTPUT: Rect = Rect::new(100.0, 50.0, 160.0, 120.0);
    let graph = |scale, passes| graph_of(OUTPUT, scale, passes);
    let mut gpu = gpu();
    let path = std::env::temp_dir().join(format!("poise-background-{}.png", std::process::id()));
    let picture = |w, h, translucent| {
        let path = path.with_extension(format!("{w}x{h}-{translucent}.png"));
        RgbaFrame::from_rgba(w, h, pixels(w, h, 1, translucent))
            .unwrap()
            .save_png(&path)
            .unwrap();
        Wallpaper::Image(path)
    };
    let backgrounds = [
        None,
        Some(picture(16, 120, false)),
        None,
        Some(picture(128, 8, false)),
        Some(picture(200, 150, true)),
        Some(Wallpaper::Color([40, 90, 160])),
        None,
    ];
    let card = Rect::new(140.0, 78.0, 60.0, 46.0);
    let on_the_background = |colour: Option<DrawOp>| PassKind::MainComposite {
        ops: colour
            .into_iter()
            .chain([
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
                    LinearRgba::new(0.2, 0.3, 0.8, 0.5),
                    Some(Squircle::smooth(12.0)),
                ),
            ])
            .collect(),
    };
    // The desktop's own colour, whole; short of an edge, see-through, or cut by a clip.
    let grey = |a| LinearRgba::new(0.1, 0.1, 0.1, a);
    let short = Rect::new(OUTPUT.x, OUTPUT.y, OUTPUT.w - 0.4, OUTPUT.h);
    let mut faded = solid(OUTPUT, grey(1.0), None);
    if let DrawOp::SolidRect { opacity, .. } = &mut faded {
        *opacity = 0.7;
    }
    let mut see_through = surface(buffer(1, 200, 150, true), OUTPUT);
    if let DrawOp::Surface { opacity, .. } = &mut see_through {
        *opacity = 0.6;
    }
    let colours = [
        None,
        Some(solid(OUTPUT, grey(1.0), None)),
        Some(solid(short, grey(1.0), None)),
        Some(solid(OUTPUT, grey(0.5), None)),
        Some(solid(OUTPUT, grey(1.0), Some(Squircle::smooth(20.0)))),
        Some(faded),
        // No background at all: a window on every pixel is the lowest thing drawn.
        Some(surface(buffer(2, 200, 150, false), OUTPUT)),
        Some(surface(buffer(1, 200, 150, true), OUTPUT)),
        Some(see_through),
    ];
    let loud = LinearRgba::new(1.0, 0.0, 1.0, 1.0);
    for scale in SCALES {
        for (background, colour) in backgrounds
            .iter()
            .flat_map(|b| colours.iter().map(move |c| (b, c)))
        {
            match background {
                Some(wallpaper) => gpu.set_wallpaper(wallpaper),
                None => gpu.remove_wallpaper(),
            }
            let covered = PassKind::MainComposite {
                ops: vec![solid(OUTPUT, loud, None)],
            };
            draw(&mut gpu, &graph(scale, vec![covered]));
            let bare = draw(
                &mut gpu,
                &graph(scale, vec![on_the_background(colour.clone())]),
            );

            // The same when only a part is drawn again, first covered and then bare.
            let part = Rect::new(130.3, 70.6, 52.0, 24.0);
            let textures = std::mem::take(&mut gpu.textures);
            for ops in [vec![solid(part, loud, None)], vec![]] {
                let PassKind::MainComposite { ops: mut all } = on_the_background(colour.clone())
                else {
                    unreachable!()
                };
                all.extend(ops);
                let mut g = graph(scale, vec![PassKind::MainComposite { ops: all }]);
                g.expanded_damage = vec![part];
                gpu.render_rgba_with_age(&g, &textures, 1).unwrap();
            }
            gpu.textures = textures;

            for (x, y) in [
                (0, 0),
                (bare.width - 1, 0),
                (0, bare.height - 1),
                (bare.width - 1, bare.height - 1),
            ] {
                let [r, g, b, _] = bare.pixel(x, y);
                assert!(
                    [r, g, b] != [255, 0, 255],
                    "{background:?} at {scale}: the last frame at {x}, {y}"
                );
            }
        }
    }
    for background in backgrounds.into_iter().flatten() {
        if let Wallpaper::Image(path) = background {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Where a shader stops drawing a pixel, the pixels beside it keep the edge GLES gives them: the
/// rounded corners of every op that has some, with the shadow around them, on fractional pixels.
#[test]
fn rounded_edges_beside_pixels_that_are_not_drawn() {
    let mut gpu = gpu();
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        for (radius, exponent) in [(3.0, 2.0), (12.0, 2.0), (12.0, 4.0), (40.0, 3.0)] {
            let clip = Some(Squircle::new(radius, exponent));
            let mut ops = Vec::new();
            for (i, opacity) in [1.0, 0.6].into_iter().enumerate() {
                let window = Rect::new(130.3 + 180.0 * i as f32, 90.7, 130.4, 100.2);
                ops.push(DrawOp::WindowShadow {
                    window,
                    clip,
                    color: Srgba::new(0.0, 0.0, 0.0, 0.9),
                    blur_radius: 18.0,
                    offset: [0.0, 6.0],
                    opacity: 1.0,
                });
                let mut client = surface(buffer(2, 200, 150, false), window);
                if let DrawOp::Surface {
                    clip: c,
                    opacity: o,
                    ..
                } = &mut client
                {
                    (*c, *o) = (clip, opacity);
                }
                ops.push(client);
                let below = Rect::new(window.x, 230.4, 130.4, 90.3);
                ops.push(solid(below, LinearRgba::new(0.9, 0.9, 0.9, 1.0), clip));
            }
            let all = PassKind::MainComposite { ops };
            draw(&mut gpu, &graph(scale, vec![all]));
        }
    }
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
            at: Rect::new(0.0, 0.0, 200.0, 150.0),
        };
        let mut g = graph(1.0, vec![pyramid, over_backdrop([op])]);
        g.output_color = output;
        draw(&mut gpu, &g);
    }
}

/// A blurred translucent card over the backdrop, and beside it a square that moves. Its x-ray form
/// blurs only what is under the windows.
fn card_and_square(scale: f32, xray: bool, square: Rect, damage: Vec<Rect>) -> RenderGraph {
    let rect = Rect::new(160.0, 90.0, 180.0, 150.0);
    // What changes also changes a blur that reads it, as `RenderGraph::compile` knows.
    let reach = if xray { 0.0 } else { 80.0 };
    let damage = damage.into_iter().map(|r| r.expand(reach)).collect();
    let blur = WindowBlur {
        enabled: true,
        passes: 2,
        radius: 5.0,
        noise: 0.0,
        xray,
        ..WindowBlur::default()
    };
    let mut ops = backdrop();
    if xray {
        ops.push(DrawOp::XrayBlur { blur });
    }
    ops.push(solid(square, LinearRgba::new(0.8, 0.1, 0.1, 1.0), None));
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
    let mut g = graph(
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
    g.expanded_damage = damage;
    g
}

/// Where the square of [`card_and_square`] is in frame `i`: it passes under the card's edge, on
/// fractional pixels.
fn square(i: usize) -> Rect {
    Rect::new(
        320.3 + 9.4 * i as f32 % 60.0,
        200.6 + 4.7 * i as f32 % 40.0,
        24.0,
        24.0,
    )
}

/// Frames that draw only their damage, in each scene format: like GLES, and like a full redraw.
#[test]
fn partial_frames_are_the_full_picture() {
    let mut gpu = gpu();
    let mut whole = VulkanRenderBackend::new_validated(VulkanDevicePreference::Software).unwrap();
    for (id, w, h, seed) in [(1, 200, 150, 0), (3, 260, 110, 2)] {
        let px = pixels(w, h, seed, false);
        gpu.import_rgba(id, w, h, &px).unwrap();
        whole.import_rgba8(id, w, h, &px, false).unwrap();
    }
    for (format, scale, half_frost, xray) in [
        (TargetFormat::Rgba16F, 1.0, false, false),
        (TargetFormat::Srgb8A8, 1.5, true, false),
        (TargetFormat::Srgb8A8, 2.0, false, true),
        (TargetFormat::Rgb10A2, 1.0, true, false),
    ] {
        gpu.set_scene_format(format);
        gpu.set_half_frost(half_frost);
        whole.set_scene_format(format).unwrap();
        whole.set_half_frost(half_frost);
        gpu.release_rebuildable().unwrap();
        gpu.render_uploaded(&card_and_square(scale, xray, square(0), vec![OUTPUT]))
            .unwrap();
        for i in 1..6 {
            let damage = vec![square(i - 1).union(square(i))];
            let g = card_and_square(scale, xray, square(i), damage);
            let vulkan = gpu.vulkan.as_mut().unwrap();
            let (stats, part) = vulkan.render_rgba_with_age(&g, 1).unwrap();
            assert!(stats.partial_damage_active, "{format:?} frame {i}");
            assert_eq!(stats.blur_band_slices > 0, !xray, "{format:?} frame {i}");
            let (_, full) = whole.render_rgba(&g).unwrap();
            let delta = worst_delta(&part, &full);
            assert!(
                delta <= 1,
                "{format:?} frame {i}: {delta} off a full redraw"
            );
        }
        assert_eq!(whole.validation_messages(), Some(0));
        assert_eq!(gpu.vulkan.as_ref().unwrap().validation_messages(), Some(0));
    }
}

/// The same with both renderers, with a target that is two and three frames old.
#[test]
fn partial_frames_match_gles_at_every_buffer_age() {
    let mut gpu = gpu();
    gpu.set_scene_format(TargetFormat::Srgb8A8);
    let textures = std::mem::take(&mut gpu.textures);
    for (scale, xray) in [(1.0, false), (1.5, false), (1.5, true)] {
        let first = card_and_square(scale, xray, square(0), vec![OUTPUT]);
        gpu.render_rgba_with_age(&first, &textures, 0).unwrap();
        for (i, age) in [1, 2, 3, 1, 0, 2].into_iter().enumerate() {
            let damage = vec![square(i).union(square(i + 1))];
            let g = card_and_square(scale, xray, square(i + 1), damage);
            gpu.render_rgba_with_age(&g, &textures, age).unwrap();
        }
    }
}

/// Two outputs take turns: each keeps its own targets, and the x-ray blur of each is made once.
#[test]
fn steady_frames_of_two_outputs_make_no_targets() {
    let mut gpu = gpu();
    let vulkan = gpu.vulkan.as_mut().unwrap();
    let t0 = Instant::now();
    vulkan.set_fixed_time(Some(t0));
    let on = |i: usize, output: usize, damage: Vec<Rect>| {
        let mut g = card_and_square(1.0, true, square(i), damage);
        if output == 1 {
            g.output_rect = Rect::new(150.0, 60.0, 320.0, 240.0);
        }
        g
    };
    for output in [0, 1] {
        vulkan.render_rgba(&on(0, output, vec![OUTPUT])).unwrap();
    }
    assert_eq!(vulkan.output_pool_count(), 2);
    assert_eq!(vulkan.xray_cache_stats(), (0, 2));
    let made = vulkan.target_allocations();
    for i in 1..5 {
        for output in [0, 1] {
            let damage = vec![square(i - 1).union(square(i))];
            // A read-back target of each size is made again when the size changes.
            let (stats, _) = vulkan
                .render_rgba_with_age(&on(i, output, damage), 1)
                .unwrap();
            assert!(stats.partial_damage_active);
        }
    }
    assert_eq!(vulkan.xray_cache_stats(), (8, 2));
    assert_eq!(
        vulkan.target_allocations() - made,
        8,
        "only the read-back targets"
    );

    // Unused targets go: first the effects, then the output that no frame draws any more.
    vulkan.set_fixed_time(Some(t0 + Duration::from_secs(61)));
    let plain = graph(1.0, vec![over_backdrop([])]);
    vulkan.render_rgba(&plain).unwrap();
    assert_eq!(vulkan.output_pool_count(), 1);
    let made = vulkan.target_allocations();
    vulkan
        .render_rgba(&card_and_square(1.0, true, square(0), vec![OUTPUT]))
        .unwrap();
    assert!(vulkan.target_allocations() > made, "the blur's were freed");
    assert_eq!(vulkan.validation_messages(), Some(0));
}

/// A window alone on nothing, in a size that does not follow from the width and the scale, with and
/// without the wallpaper, at any scale.
#[test]
fn captures_have_their_own_size_and_background() {
    let mut gpu = gpu();
    gpu.set_wallpaper(&Wallpaper::Color([30, 90, 60]));
    let window = Rect::new(120.0, 60.0, 80.0, 60.5);
    let size = (120, 90);
    gpu.import_rgba(41, 120, 90, &pixels(120, 90, 5, true))
        .unwrap();
    for (scale, size) in [(1.5, size), (1.5, (120, 91)), (1.0, (80, 61))] {
        let ops = vec![surface(buffer(41, 120, 90, false), window)];
        let mut graph = graph(scale, vec![PassKind::MainComposite { ops }]);
        graph.output_rect = window;
        for (clear_color, wallpaper) in [
            (LinearRgba::new(0.0, 0.0, 0.0, 0.0), false),
            (LinearRgba::new(0.2, 0.1, 0.3, 1.0), false),
            (LinearRgba::BLACK, true),
        ] {
            let look = CaptureLook {
                clear_color,
                wallpaper,
                size,
            };
            let picture = gpu.capture(&graph, look);
            assert_eq!((picture.width, picture.height), size);
        }
    }
}

/// The frames of an output build on each other, and a capture of the same output between two of them
/// draws something else in the same place: another background, or covers over private windows with
/// all else as on the screen. A screen has a few buffers, so the next frame goes into one that is two
/// frames old, and brings the damage of the frame before with it.
#[test]
fn a_capture_does_not_show_in_the_next_partial_frame() {
    let mut gpu = gpu();
    let textures = gpu.textures.clone();
    let all = || vec![OUTPUT];
    let frame = |i: usize, damage| card_and_square(1.0, true, square(i), damage);
    let cover = solid(
        Rect::new(110.0, 60.0, 120.0, 90.0),
        LinearRgba::new(0.0, 0.9, 0.1, 1.0),
        None,
    );
    let covered = graph(1.0, vec![over_backdrop([cover])]);
    let as_the_screen = CaptureLook {
        clear_color: DEFAULT_CLEAR_LINEAR,
        wallpaper: true,
        size: (400, 300),
    };
    let red = CaptureLook {
        clear_color: LinearRgba::new(1.0, 0.0, 0.0, 1.0),
        wallpaper: false,
        ..as_the_screen
    };
    for (what, look) in [("covers", as_the_screen), ("red", red)] {
        gpu.render_rgba_with_age(&frame(0, all()), &textures, 0)
            .unwrap();
        gpu.capture(&covered, look);
        let next = frame(1, vec![square(0), square(1)]);
        let gles: &mut GlesRenderer = &mut gpu;
        let (gles_stats, gles_partial) = gles.render_rgba_with_age(&next, &textures, 2).unwrap();
        let (_, gles_whole) = gles
            .render_rgba_with_age(&frame(1, all()), &textures, 0)
            .unwrap();
        let vulkan = gpu.vulkan();
        let (vulkan_stats, vulkan_partial) = vulkan.render_rgba_with_age(&next, 2).unwrap();
        let (_, vulkan_whole) = vulkan.render_rgba(&frame(1, all())).unwrap();
        for (renderer, stats, partial, whole) in [
            ("OpenGL", gles_stats, gles_partial, gles_whole),
            ("Vulkan", vulkan_stats, vulkan_partial, vulkan_whole),
        ] {
            let off = worst_delta(&partial, &whole);
            // A partial frame of OpenGL is as much off without a capture.
            assert!(off <= 2, "{renderer}, {what}: {off} off a full redraw");
            assert!(
                stats.partial_damage_active,
                "{renderer}, {what}: the capture cost a full redraw"
            );
        }
    }
    assert_eq!(gpu.vulkan().validation_messages(), Some(0));
}

/// A capture of an HDR screen has the colours of an SDR one, and so targets of another format.
#[test]
fn captures_of_an_hdr_screen_make_no_targets_after_the_second_frame() {
    let mut gpu = gpu();
    let textures = gpu.textures.clone();
    let look = CaptureLook {
        clear_color: DEFAULT_CLEAR_LINEAR,
        wallpaper: true,
        size: (400, 300),
    };
    let mut made = Vec::new();
    for i in 0..5 {
        let mut screen = card_and_square(1.0, true, square(i), vec![square(i), square(i + 1)]);
        screen.output_color = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
        let gles: &mut GlesRenderer = &mut gpu;
        gles.render_rgba_with_age(&screen, &textures, 1).unwrap();
        gpu.vulkan().render_rgba_with_age(&screen, 1).unwrap();
        gpu.capture(&graph(1.0, vec![over_backdrop([])]), look);
        made.push((target_allocations(), gpu.vulkan().target_allocations()));
    }
    assert!(made[1..].iter().all(|m| *m == made[1]), "{made:?}");
}

/// Every kind of frame for the CPU has its own target. One that no frame has used for a while is
/// freed by the frame that draws into another, which must still find its own.
#[test]
fn freeing_an_idle_read_back_target_leaves_the_others_alone() {
    let mut vulkan = VulkanRenderBackend::new_validated(VulkanDevicePreference::Software).unwrap();
    let t0 = Instant::now();
    let g = graph(1.0, vec![PassKind::MainComposite { ops: vec![] }]);
    let color = LinearRgba::new(1.0, 0.0, 0.0, 1.0);
    let look = CaptureLook {
        clear_color: color,
        wallpaper: false,
        size: (400, 300),
    };

    // The output's target idles, the capture's does not.
    vulkan.set_fixed_time(Some(t0));
    let (_, screen) = vulkan.render_rgba(&g).unwrap();
    vulkan.set_fixed_time(Some(t0 + Duration::from_secs(6)));
    let (_, capture) = vulkan.capture_rgba(&g, look).unwrap();
    assert_ne!(screen.data, capture.data);
    vulkan.set_fixed_time(Some(t0 + Duration::from_secs(12)));
    let made = vulkan.target_allocations();
    let (_, again) = vulkan.capture_rgba(&g, look).unwrap();
    assert_eq!(again.data, capture.data);
    assert_eq!(vulkan.target_allocations(), made, "its target was kept");

    // Now the capture's idles, and the output's is new.
    vulkan.set_fixed_time(Some(t0 + Duration::from_secs(67)));
    let (_, again) = vulkan.render_rgba(&g).unwrap();
    assert_eq!(again.data, screen.data);

    // And a measured frame, which is not read back.
    vulkan.set_fixed_time(Some(t0 + Duration::from_secs(70)));
    vulkan.capture_rgba(&g, look).unwrap();
    vulkan.set_fixed_time(Some(t0 + Duration::from_secs(135)));
    vulkan.render_unread(&g).unwrap();
    assert_eq!(vulkan.validation_messages(), Some(0));
}

/// A large outline is drawn as four strips around its empty inside, and a slightly smaller one in one
/// piece. Where the two have the same edge, they have the same pixels.
#[test]
fn a_large_outline_in_strips_is_the_outline() {
    let output = Rect::new(0.0, 0.0, 1500.0, 1100.0);
    let mut gpu = Mirror::new_software().expect("renderers");
    let heavy = HeavySides {
        by: [2.0, 9.0, 2.0, 2.0],
        color: LinearRgba::new(0.1, 0.8, 0.2, 1.0),
    };
    let mut outline = |x: f32, w: f32, radius: f32, heavy, opacity| {
        let rect = Rect::new(x, 40.4, w, 1000.0);
        let op = DrawOp::HaloOutline {
            rect,
            local_rect: rect,
            world_transform: Mat4::IDENTITY,
            color: LinearRgba::new(0.9, 0.4, 0.1, 0.8),
            thickness: 2.0,
            heavy,
            opacity,
            clip: Some(Squircle::smooth(radius)),
            rim_highlight: 0.3,
        };
        let graph = graph_of(output, 1.0, vec![PassKind::MainComposite { ops: vec![op] }]);
        draw(&mut gpu, &graph)
    };
    let columns = |frame: &RgbaFrame, from: usize| -> Vec<u8> {
        let row = frame.width as usize * 4;
        let rows = frame.data.chunks_exact(row);
        rows.flat_map(|r| r[from * 4..(from + 500) * 4].to_vec())
            .collect()
    };
    for (radius, heavy, opacity) in [
        (0.0, None, 1.0),
        (24.0, None, 1.0),
        (24.0, None, 0.5),
        (12.0, Some(heavy), 1.0),
    ] {
        // The left edges are the same, and then the right ones.
        let large = outline(50.6, 1400.0, radius, heavy, opacity);
        let left = outline(50.6, 960.0, radius, heavy, opacity);
        let right = outline(490.6, 960.0, radius, heavy, opacity);
        assert!(large.data.chunks_exact(4).any(|p| p[0] > 100), "it shows");
        for (side, from, small) in [("left", 0, left), ("right", 1000, right)] {
            let (large, small) = (columns(&large, from), columns(&small, from));
            let pairs = large.iter().zip(&small).enumerate();
            let (worst, at) = pairs.map(|(i, (a, b))| (a.abs_diff(*b), i)).max().unwrap();
            let at = (from + at % 2000 / 4, at / 2000);
            // The widths differ, so where the shader is on the edge is rounded differently.
            assert!(worst <= 1, "{side}, {radius}: {worst} of 255 at {at:?}");
        }
    }
}
