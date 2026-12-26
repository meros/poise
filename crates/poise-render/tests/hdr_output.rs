//! What an HDR10 output is sent, drawn by the GLES renderer on llvmpipe and compared with Vulkan: the SDR desktop keeps
//! the light an SDR screen gives it, HDR content goes above it, and the scene target's change
//! between 8 bits and half floats is not seen.

use crate::support::mirror;

use std::sync::Arc;
use std::time::{Duration, Instant};

use mirror::Mirror;
use poise_math::{
    ColorDescription, ColorPrimaries, Rect, RenderingIntent, SDR_DISPLAY_GAMMA, nits_to_pq,
};
use poise_render::gles::{FLOAT_HOLD, TargetFormat};
use poise_render::png::RgbaFrame;
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{
    BufferHandle, CrossfadeParams, SceneGraph, SceneNodeId, SceneNodeKind,
    sample_dominant_edge_color,
};
use poise_wm::WindowBlur;

const W: u32 = 256;
const H: u32 = 128;
/// SDR white of the owner's panel at full brightness.
const WHITE: f32 = 496.0;
const GREYS: [u8; 8] = [0, 8, 24, 64, 118, 186, 230, 255];

fn screen() -> Rect {
    Rect::new(0.0, 0.0, W as f32, H as f32)
}

/// The owner's OLED panel.
fn oled(white: f32) -> ColorDescription {
    ColorDescription::hdr10_for_display(
        993.0,
        Some(497.0),
        0.000_2,
        ColorPrimaries::DISPLAY_P3,
        white,
    )
}

fn graph(scene: &SceneGraph, color: &ColorDescription, damage: Vec<Rect>) -> RenderGraph {
    graph_with_ramp(scene, color, damage, None)
}

fn graph_with_ramp(
    scene: &SceneGraph,
    color: &ColorDescription,
    damage: Vec<Rect>,
    sdr_ramp: Option<Arc<[u16]>>,
) -> RenderGraph {
    RenderGraph::compile_for_output(
        scene,
        screen(),
        damage,
        KmsCapabilities {
            direct_scanout_enabled: false,
            output_color: color.clone(),
            sdr_ramp,
            ..KmsCapabilities::default()
        },
        None,
    )
}

fn gpu() -> Mirror {
    let mut gpu = Mirror::new_software_sized(W, H).expect("llvmpipe");
    gpu.set_scene_format(TargetFormat::Srgb8A8);
    gpu
}

fn window(
    gpu: &mut Mirror,
    scene: &mut SceneGraph,
    id: u64,
    rect: Rect,
    pixels: &[u8],
    color: Option<ColorDescription>,
    z: i32,
) -> SceneNodeId {
    let (w, h) = (rect.w as u32, rect.h as u32);
    gpu.import_rgba(id, w, h, pixels).expect("upload");
    let surface = scene.surfaces.create_surface();
    let buffer = BufferHandle {
        id,
        generation: 1,
        width: w,
        height: h,
        opaque: pixels[3] == 255,
    };
    scene.surfaces.commit_buffer(surface, Some(buffer), vec![]);
    scene
        .surfaces
        .set_color_description(surface, color, RenderingIntent::Perceptual);
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
        rect,
    );
    scene.get_mut(node).unwrap().z_index = z;
    node
}

fn solid(rect: Rect, rgba: [u8; 4]) -> Vec<u8> {
    rgba.repeat((rect.w * rect.h) as usize)
}

/// An SDR desktop: the greys as 32-pixel columns in the top half, and a blurred translucent
/// window over a gradient in the bottom half, up to x = 160. The right end of it is left free.
fn desktop(gpu: &mut Mirror) -> SceneGraph {
    let mut scene = SceneGraph::new();
    let mut px = Vec::new();
    for y in 0..H {
        for x in 0..W {
            let v = if y < H / 2 {
                GREYS[(x / 32) as usize]
            } else {
                x as u8
            };
            px.extend([v, v, v, 255]);
        }
    }
    window(gpu, &mut scene, 1, screen(), &px, None, 0);
    let rect = Rect::new(16.0, 72.0, 144.0, 48.0);
    let surface = window(
        gpu,
        &mut scene,
        2,
        rect,
        &solid(rect, [40, 40, 40, 128]),
        None,
        20,
    );
    let SceneNodeKind::SurfaceInstance { surface, .. } = scene.get_mut(surface).unwrap().kind
    else {
        unreachable!()
    };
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
        rect,
    );
    scene.get_mut(blur).unwrap().z_index = 19;
    scene
}

/// The HDR window, away from the blur and over the free end of the gradient.
const HDR: Rect = Rect {
    x: 200.0,
    y: 72.0,
    w: 48.0,
    h: 48.0,
};

fn add_hdr(gpu: &mut Mirror, scene: &mut SceneGraph, nits: f32) -> SceneNodeId {
    let code = (nits_to_pq(nits) * 255.0).round() as u8;
    let color = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    let px = solid(HDR, [code, code, code, 255]);
    window(gpu, scene, 3, HDR, &px, Some(color), 30)
}

/// The mean of a channel inside a grey column.
fn grey(f: &RgbaFrame, column: usize, channel: usize) -> f32 {
    let mut sum = 0.0;
    for y in 16..48 {
        for x in 8..24 {
            sum += f32::from(f.pixel(column as u32 * 32 + x, y)[channel]);
        }
    }
    sum / (32.0 * 16.0)
}

fn worst(a: &RgbaFrame, b: &RgbaFrame, skip: Option<Rect>) -> u8 {
    let mut max = 0;
    for y in 0..H {
        for x in 0..W {
            let (fx, fy) = (x as f32, y as f32);
            if skip.is_some_and(|r| {
                fx >= r.x - 2.0 && fx < r.right() + 2.0 && fy >= r.y - 2.0 && fy < r.bottom() + 2.0
            }) {
                continue;
            }
            let (p, q) = (a.pixel(x, y), b.pixel(x, y));
            max = (0..3).map(|c| p[c].abs_diff(q[c])).max().unwrap().max(max);
        }
    }
    max
}

fn draw(gpu: &mut Mirror, graph: &RenderGraph) -> RgbaFrame {
    gpu.render_graph(graph).expect("render").0
}

/// The light of code `v` on an SDR screen (gamma 2.2) whose white is `white` nits.
fn sdr_nits(v: u8, white: f32) -> f32 {
    (f32::from(v) / 255.0).powf(SDR_DISPLAY_GAMMA) * white
}

#[test]
fn the_sdr_desktop_gives_the_light_it_has_on_an_sdr_screen() {
    let mut gpu = gpu();
    let scene = desktop(&mut gpu);
    for white in [WHITE, 120.0] {
        let g = graph(&scene, &oled(white), vec![screen()]);
        assert!(!g.needs_float_scene());
        let f = draw(&mut gpu, &g);
        for (n, v) in GREYS.into_iter().enumerate() {
            let want = nits_to_pq(sdr_nits(v, white)) * 255.0;
            for c in 0..3 {
                let got = grey(&f, n, c);
                assert!((got - want).abs() < 1.2, "{v} at {white}: {got} for {want}");
            }
        }
    }
}

#[test]
fn hdr_content_is_brighter_than_white_and_leaves_the_desktop_alone() {
    let mut gpu = gpu();
    let mut scene = desktop(&mut gpu);
    let out = oled(WHITE);
    let alone = draw(&mut gpu, &graph(&scene, &out, vec![screen()]));
    let white = nits_to_pq(WHITE) * 255.0;
    let top = nits_to_pq(993.0) * 255.0;
    let mut last = 0.0;
    // Its own reference white (203 nits) is shown as SDR white; above it the light goes on up to
    // the panel's peak.
    for (nits, low, high) in [
        (203.0, white - 3.0, white + 2.0),
        (400.0, white + 3.0, top + 1.0),
        (1000.0, white + 10.0, top + 1.0),
    ] {
        let node = add_hdr(&mut gpu, &mut scene, nits);
        let g = graph(&scene, &out, vec![screen()]);
        assert!(g.needs_float_scene());
        let f = draw(&mut gpu, &g);
        let got = f32::from(f.pixel(224, 96)[1]);
        assert!(
            got >= low && got <= high && got > last,
            "{nits} nits: {got}, for {low}..{high} above {last}"
        );
        last = got;
        assert!(worst(&alone, &f, Some(HDR)) <= 2, "the desktop changed");
        scene.remove_node(node);
    }
}

/// The brightness keys and idle dimming in HDR: Poise lowers the white it sends, and HDR content
/// must go down with it, not stay bright on a dim desktop.
#[test]
fn hdr_content_dims_with_white() {
    let mut gpu = gpu();
    let mut scene = desktop(&mut gpu);
    add_hdr(&mut gpu, &mut scene, 400.0);
    let mut last = f32::INFINITY;
    for white in [496.0, 200.0, 50.0, 10.0] {
        let f = draw(&mut gpu, &graph(&scene, &oled(white), vec![screen()]));
        let got = f32::from(f.pixel(224, 96)[1]);
        // 400 of its own 203 cd/m² white is about twice the white shown.
        let most = nits_to_pq((white * 400.0 / 203.0).min(993.0)) * 255.0 + 3.0;
        assert!(
            got > nits_to_pq(white) * 255.0 && got <= most && got < last,
            "white {white}: {got}, at most {most}, before {last}"
        );
        last = got;
    }
}

/// A video starts and ends: the scene target goes to half floats and back. Each frame is drawn
/// with only the damage the video makes, so a frame that lost its old content would show.
#[test]
fn a_change_of_scene_format_is_not_seen() {
    let mut gpu = gpu();
    let mut scene = desktop(&mut gpu);
    let out = oled(WHITE);
    let t0 = Instant::now();
    let at = |gpu: &mut Mirror, ms: u64| {
        gpu.set_fixed_time(Some(t0 + Duration::from_millis(ms)));
    };
    at(&mut gpu, 0);
    let before = draw(&mut gpu, &graph(&scene, &out, vec![screen()]));
    let still = draw(&mut gpu, &graph(&scene, &out, vec![]));
    assert_eq!(worst(&before, &still, None), 0);

    let node = add_hdr(&mut gpu, &mut scene, 1000.0);
    for ms in [16, 33, 50] {
        at(&mut gpu, ms);
        let f = draw(&mut gpu, &graph(&scene, &out, vec![HDR]));
        assert!(worst(&before, &f, Some(HDR)) <= 2, "{ms} ms: video starts");
        let video = f32::from(f.pixel(224, 96)[1]);
        assert!(
            video > nits_to_pq(WHITE) * 255.0 + 10.0,
            "{ms} ms: the video is missing"
        );
    }
    scene.remove_node(node);
    let hold = FLOAT_HOLD.as_millis() as u64;
    for (ms, damage) in [
        (66, vec![HDR]),
        (5_000, vec![]),
        (50 + hold + 1, vec![]),
        (50 + hold + 17, vec![Rect::new(0.0, 0.0, 8.0, 8.0)]),
        (50 + hold + 33, vec![]),
    ] {
        at(&mut gpu, ms);
        let f = draw(&mut gpu, &graph(&scene, &out, damage));
        assert!(worst(&before, &f, None) <= 2, "{ms} ms: video ended");
    }
}

/// The desktop changes while a video keeps the scene in half floats, and again without it. Each
/// change is drawn once, with its own damage, and must still be there after the next format change.
#[test]
fn what_changed_before_a_format_change_stays() {
    let mut gpu = gpu();
    let mut scene = desktop(&mut gpu);
    let out = oled(WHITE);
    let t0 = Instant::now();
    let hold = FLOAT_HOLD.as_millis() as u64;
    let mut ms = 0;
    let mut frame = |gpu: &mut Mirror, scene: &SceneGraph, wait: u64, damage: Vec<Rect>| {
        ms += wait;
        gpu.set_fixed_time(Some(t0 + Duration::from_millis(ms)));
        draw(gpu, &graph(scene, &out, damage))
    };
    frame(&mut gpu, &scene, 0, vec![screen()]);
    // Both videos start and end well inside the time an idle pool is kept.
    for round in 0..2 {
        let video = add_hdr(&mut gpu, &mut scene, 1000.0);
        frame(&mut gpu, &scene, 16, vec![HDR]);

        let during = Rect::new(8.0 + 48.0 * round as f32, 4.0, 16.0, 16.0);
        let px = solid(during, [200, 60, 20, 255]);
        window(&mut gpu, &mut scene, 10 + round, during, &px, None, 40);
        frame(&mut gpu, &scene, 16, vec![during]);

        scene.remove_node(video);
        frame(&mut gpu, &scene, 16, vec![HDR]);
        let ended = frame(&mut gpu, &scene, hold + 1, vec![]);

        let after = Rect::new(8.0 + 48.0 * round as f32, 40.0, 16.0, 16.0);
        let px = solid(after, [20, 200, 60, 255]);
        window(&mut gpu, &mut scene, 20 + round, after, &px, None, 40);
        let last = frame(&mut gpu, &scene, 16, vec![after]);

        let whole = frame(&mut gpu, &scene, 16, vec![screen()]);
        assert!(
            worst(&ended, &whole, Some(after)) <= 2,
            "round {round}: ended"
        );
        assert!(worst(&last, &whole, None) <= 2, "round {round}: after");
    }
}

/// A resize fade between two frames of one colour is not seen on an HDR output either, for a
/// translucent SDR window and an HDR one: the frames and the fill beside them are decoded alike.
/// `crossfade_alpha.rs` checks SDR outputs.
#[test]
fn a_resize_fade_keeps_the_windows_colour_and_alpha() {
    let hdr = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    let rect = Rect::new(60.0, 40.0, 100.0, 60.0);
    for (name, px, color) in [
        ("black at 80 %", [0, 0, 0, 204], None),
        ("blue at 50 %", [10, 30, 110, 128], None),
        ("HDR", [150, 120, 100, 255], Some(hdr)),
    ] {
        let mut gpu = gpu();
        let mut scene = desktop(&mut gpu);
        let node = window(&mut gpu, &mut scene, 3, rect, &solid(rect, px), color, 40);
        let out = oled(WHITE);
        let plain = draw(&mut gpu, &graph(&scene, &out, vec![screen()]));

        // The old frame covers the left part only, the new one the top only: all four areas.
        let SceneNodeKind::SurfaceInstance { surface, .. } = scene.get_mut(node).unwrap().kind
        else {
            unreachable!()
        };
        let mut frame = |id: u64, w: u32, h: u32| {
            let pixels = px.repeat((w * h) as usize);
            gpu.import_rgba(id, w, h, &pixels).expect("upload");
            let edge = sample_dominant_edge_color(&pixels, w, h);
            let buffer = BufferHandle {
                id,
                generation: 1,
                width: w,
                height: h,
                opaque: px[3] == 255,
            };
            (buffer, edge)
        };
        let (old_buffer, edge_fill_color) = frame(4, 50, 60);
        let (new_buffer, _) = frame(5, 100, 30);
        scene
            .surfaces
            .commit_buffer(surface, Some(new_buffer), vec![]);
        for blend in [0.0, 0.5, 1.0] {
            scene.get_mut(node).unwrap().kind = SceneNodeKind::CrossfadeSurface {
                surface,
                window: None,
                params: Box::new(CrossfadeParams {
                    old_buffer,
                    old_src_rect: None,
                    old_logical_size: (50.0, 60.0),
                    blend,
                    edge_fill_color,
                    edge_fill_alpha: 1.0,
                }),
            };
            let f = draw(&mut gpu, &graph(&scene, &out, vec![screen()]));
            let off = worst(&plain, &f, None);
            assert!(off <= 3, "{name} at {blend}: {off} codes off");
        }
    }
}

#[test]
fn gamma_control_works_on_sdr_light_and_only_on_hdr_outputs() {
    let mut gpu = gpu();
    let scene = desktop(&mut gpu);
    let sdr = ColorDescription::srgb();
    let capture = draw(&mut gpu, &graph(&scene, &sdr, vec![screen()]));

    // Night light: green at 80 %, blue at half.
    let ramp: Vec<u16> = [1.0_f32, 0.8, 0.5]
        .iter()
        .flat_map(|top| (0..1024).map(move |i| (top * i as f32 / 1023.0 * 65_535.0) as u16))
        .collect();
    let ramp: Arc<[u16]> = Arc::from(ramp);
    let warm = graph_with_ramp(&scene, &oled(WHITE), vec![screen()], Some(ramp.clone()));
    let f = draw(&mut gpu, &warm);
    // White is column 7. The light is the ramp's code to the power 2.2, moved to BT.2020.
    let m =
        poise_math::gamut_conversion_matrix(&ColorPrimaries::SRGB, &ColorPrimaries::BT2020, true);
    let light = m.mul_vec3([1.0, 0.8_f32.powf(2.2), 0.5_f32.powf(2.2)]);
    for (c, l) in light.into_iter().enumerate() {
        let (got, want) = (grey(&f, 7, c), nits_to_pq(l * WHITE) * 255.0);
        assert!((got - want).abs() < 1.5, "channel {c}: {got} for {want}");
    }

    // An SDR output has it in its CRTC.
    let again = graph_with_ramp(&scene, &sdr, vec![screen()], Some(ramp));
    let again = draw(&mut gpu, &again);
    assert_eq!(
        worst(&capture, &again, None),
        0,
        "the ramp was applied twice"
    );
    let plain = draw(&mut gpu, &graph(&scene, &oled(WHITE), vec![screen()]));
    assert!((grey(&plain, 7, 2) - nits_to_pq(WHITE) * 255.0).abs() < 1.2);
}

#[test]
fn a_capture_of_an_hdr_desktop_is_the_sdr_picture() {
    let mut gpu = gpu();
    let scene = desktop(&mut gpu);
    let sdr = graph(&scene, &ColorDescription::srgb(), vec![screen()]);
    let first = draw(&mut gpu, &sdr);
    for (n, v) in GREYS.into_iter().enumerate() {
        assert!((grey(&first, n, 0) - f32::from(v)).abs() < 1.0);
    }
    draw(&mut gpu, &graph(&scene, &oled(WHITE), vec![screen()]));
    assert_eq!(worst(&first, &draw(&mut gpu, &sdr), None), 0);
}

#[test]
fn only_content_beyond_sdr_asks_for_half_floats() {
    let mut gpu = gpu();
    let p3 = ColorDescription {
        primaries: poise_math::PrimariesSpec::Named(poise_math::NamedPrimaries::DisplayP3),
        ..ColorDescription::srgb()
    };
    let hdr = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    for (color, on_sdr, on_hdr) in [
        (None, false, false),
        (Some(ColorDescription::srgb()), false, false),
        (Some(p3), false, true),
        (Some(hdr), true, true),
        (Some(ColorDescription::windows_scrgb()), true, true),
    ] {
        for opacity in [1.0, 0.5] {
            let mut scene = desktop(&mut gpu);
            let px = solid(HDR, [90, 90, 90, 255]);
            let node = window(&mut gpu, &mut scene, 3, HDR, &px, color.clone(), 30);
            scene.get_mut(node).unwrap().opacity = opacity;
            let needs =
                |out: &ColorDescription| graph(&scene, out, vec![screen()]).needs_float_scene();
            assert_eq!(needs(&ColorDescription::srgb()), on_sdr, "{color:?}");
            assert_eq!(needs(&oled(WHITE)), on_hdr, "{color:?}");
        }
    }
}
