//! Client and screen buffers of the Vulkan renderer: dmabufs in linear memory, which the software
//! drivers import too, against GLES with the same buffers. `support/mirror.rs` has the pixel rule.
//!
//! The buffers are those of `support/udmabuf.rs`.

use crate::support::mirror;
use crate::support::udmabuf::{Buffer, pixels, write_yuv};

use std::time::{Duration, Instant};

use mirror::Mirror;
use poise_buffer::dmabuf::{DmabufFlags, Plane};
use poise_buffer::{
    Allocator, Dmabuf, Fence, Format, Fourcc, GbmAllocator, GbmBufferFlags, GbmDevice, Modifier,
};
use poise_golden::Golden as _;
use poise_math::{
    ColorDescription, LinearRgba, Mat4, Rect, RenderingIntent, Squircle, YuvCoding, YuvMatrix,
    YuvRange,
};
use poise_render::{
    CursorPlanePlan, DrawOp, PassId, PassKind, Pixels, RenderGraph, RenderPass, RgbaFrame,
    VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId};
use poise_types::{OutputTransform, SurfaceId};

const OUTPUT: Rect = Rect::new(0.0, 0.0, 320.0, 240.0);

fn picture(fourcc: Fourcc, size: (u32, u32), stride: usize, bytes: &[u8]) -> Pixels<'_> {
    Pixels {
        fourcc,
        size,
        stride,
        bytes,
    }
}

fn handle(id: u64, (width, height): (u32, u32), opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width,
        height,
        opaque,
        generation: id,
        turn: OutputTransform::Normal,
    }
}

fn surface(buffer: BufferHandle, rect: Rect) -> DrawOp {
    DrawOp::Surface {
        node_id: SceneNodeId(1),
        surface: SurfaceId(1),
        buffer,
        src_rect: None,
        local_rect: Rect::new(0.0, 0.0, rect.w, rect.h),
        world_transform: Mat4::translation(rect.x, rect.y, 0.0),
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

fn crossfade(old: BufferHandle, new: BufferHandle, rect: Rect) -> DrawOp {
    let local = Rect::new(0.0, 0.0, rect.w, rect.h);
    let size = |b: BufferHandle| (b.width as f32, b.height as f32);
    DrawOp::CrossfadeSurface {
        node_id: SceneNodeId(2),
        surface: SurfaceId(2),
        old_buffer: old,
        old_src_rect: None,
        old_logical_size: size(old),
        new_buffer: new,
        new_src_rect: None,
        new_logical_size: size(new),
        local_rect: local,
        world_transform: Mat4::translation(rect.x, rect.y, 0.0),
        world_bounds: rect,
        blend: 0.4,
        opacity: 1.0,
        clip: Some(Squircle::smooth(8.0)),
        srgb_blend: true,
        color_description: ColorDescription::srgb(),
        rendering_intent: RenderingIntent::Perceptual,
    }
}

fn solid(rect: Rect, color: LinearRgba) -> DrawOp {
    DrawOp::SolidRect {
        rect,
        local_rect: Rect::new(0.0, 0.0, rect.w, rect.h),
        world_transform: Mat4::translation(rect.x, rect.y, 0.0),
        color,
        opacity: 1.0,
        clip: None,
    }
}

fn graph(ops: Vec<DrawOp>, damage: Vec<Rect>) -> RenderGraph {
    let mut graph = RenderGraph::compile(&SceneGraph::new(), OUTPUT, damage);
    graph.kms_plan.cursor = CursorPlanePlan::Hidden;
    graph.direct_scanout = false;
    graph.passes = vec![RenderPass {
        id: PassId(0),
        depends_on: vec![],
        kind: PassKind::MainComposite { ops },
    }];
    graph
}

fn mirror() -> Mirror {
    Mirror::new_software().expect("llvmpipe and Lavapipe")
}

fn vulkan() -> VulkanRenderBackend {
    VulkanRenderBackend::new_validated(VulkanDevicePreference::Software).expect("Lavapipe")
}

fn wait(fence: Option<Fence>) {
    assert!(fence.is_none_or(|f| f.wait_for(Duration::from_secs(10)).expect("a wait")));
}

/// The buffer holds `want` to within two steps. Each has noise of up to 0.75 of a step before it is
/// rounded, and not the same noise, as a screen has its rows in the other order: the same colour
/// may be up to 1.5 steps apart, which rounds to 2.
fn assert_shows(buffer: &Buffer, want: &RgbaFrame, what: &str) {
    let have = buffer.read();
    let steps = have
        .chunks_exact(4)
        .zip(want.data.chunks_exact(4))
        .enumerate()
        .find(|(_, (a, b))| (0..3).any(|i| a[i].abs_diff(b[i]) > 2));
    if let Some((at, (a, b))) = steps {
        let w = buffer.size.0 as usize;
        panic!("{what}: at {},{}: {a:?}, not {b:?}", at % w, at / w);
    }
}

#[test]
fn client_dmabufs_look_as_with_gles() {
    let size = (150, 110);
    for (fourcc, translucent) in [
        (Fourcc::Argb8888, true),
        (Fourcc::Xrgb8888, false),
        (Fourcc::Abgr8888, true),
        (Fourcc::Xbgr8888, false),
        (Fourcc::Xrgb2101010, false),
        (Fourcc::Xbgr2101010, false),
    ] {
        let Some(mut buffer) = Buffer::new(size, fourcc) else {
            return;
        };
        buffer.write_rgb(&pixels(size, translucent));
        let mut gpu = mirror();
        gpu.import_dmabuf(1, &buffer.dmabuf(), YuvCoding::default(), !translucent)
            .unwrap_or_else(|e| panic!("{fourcc:?}: {e}"));
        let b = handle(1, size, !translucent);
        let ops = vec![
            surface(b, Rect::new(10.0, 10.0, 150.0, 110.0)),
            surface(b, Rect::new(170.0, 100.0, 97.0, 71.0)),
        ];
        gpu.render_uploaded(&graph(ops, vec![OUTPUT])).unwrap();
    }
}

/// The old picture of a window that fades: from the frame that copies it on, the client may draw
/// into its buffer again.
#[test]
fn a_picture_taken_over_no_longer_needs_the_buffer() {
    let size = (150, 110);
    let ops = |opaque| {
        let (old, new) = (handle(1, size, opaque), handle(2, size, opaque));
        vec![
            surface(old, Rect::new(10.0, 10.0, 150.0, 110.0)),
            crossfade(old, new, Rect::new(10.0, 125.0, 150.0, 110.0)),
        ]
    };
    for (fourcc, translucent) in [
        (Fourcc::Argb8888, true),
        (Fourcc::Xrgb8888, false),
        (Fourcc::Abgr8888, true),
        (Fourcc::Xbgr8888, false),
    ] {
        let Some(mut buffer) = Buffer::new(size, fourcc) else {
            return;
        };
        buffer.write_rgb(&pixels(size, translucent));
        let mut gpu = mirror();
        gpu.import_dmabuf(1, &buffer.dmabuf(), YuvCoding::default(), !translucent)
            .unwrap();
        let other = pixels(size, false);
        gpu.import_rgba(2, size.0, size.1, &other).unwrap();
        let g = graph(ops(!translucent), vec![OUTPUT]);
        let want = gpu.render_uploaded(&g).unwrap();
        gpu.take_over(1);
        for frame in 0..2 {
            let shown = gpu.render_uploaded(&g).unwrap();
            let (diff, _) = shown.diff(&want, 1).unwrap();
            assert_eq!(diff.differing_pixels, 0, "{fourcc:?}, {frame}: {diff:?}");
            // The client draws its next picture.
            buffer.write_rgb(&vec![255; (size.0 * size.1 * 4) as usize]);
        }
        assert_eq!(gpu.vulkan().client_texture_memory().uploaded_count, 2);
    }
}

/// Vulkan also copies what GLES leaves to the client until the fade is over.
#[test]
fn a_picture_taken_over_keeps_its_depth_and_colours() {
    for fourcc in [Fourcc::Xrgb2101010, Fourcc::Nv12, Fourcc::P010] {
        let Some(mut buffer) = Buffer::new(VIDEO, fourcc) else {
            return;
        };
        let video = fourcc != Fourcc::Xrgb2101010;
        if video {
            buffer.write_yuv();
        } else {
            buffer.write_rgb(&pixels(VIDEO, false));
        }
        let mut gpu = vulkan();
        gpu.import_dmabuf(1, &buffer.dmabuf(), YuvCoding::default(), true)
            .unwrap();
        gpu.import_rgba8(2, VIDEO.0, VIDEO.1, &pixels(VIDEO, false), true)
            .unwrap();
        let (old, new) = (handle(1, VIDEO, true), handle(2, VIDEO, true));
        let at = Rect::new(10.0, 10.0, 128.0, 96.0);
        let g = graph(vec![crossfade(old, new, at)], vec![OUTPUT]);
        let (_, want) = gpu.render_rgba(&g).unwrap();
        gpu.take_over(1);
        for frame in 0..2 {
            let (_, shown) = gpu.render_rgba(&g).unwrap();
            let (diff, _) = shown.diff(&want, 1).unwrap();
            assert_eq!(diff.differing_pixels, 0, "{fourcc:?}, {frame}: {diff:?}");
            buffer.memory.bytes_mut().fill(90);
        }
        assert_eq!(gpu.validation_messages(), Some(0));
    }
}

const VIDEO: (u32, u32) = (128, 96);

fn compare_linear_yuv(gpu: impl Fn() -> Mirror) {
    for fourcc in [Fourcc::Nv12, Fourcc::P010] {
        let Some(mut buffer) = Buffer::new(VIDEO, fourcc) else {
            return;
        };
        buffer.write_yuv();
        compare_yuv(&mut gpu(), &buffer.dmabuf());
    }
}

/// Draws a `VIDEO` buffer in every way with both renderers.
fn compare_yuv(gpu: &mut Mirror, buffer: &Dmabuf) {
    let size = VIDEO;
    gpu.import_dmabuf(1, buffer, YuvCoding::default(), true)
        .unwrap_or_else(|e| panic!("{:?}: {e}", buffer.format()));
    gpu.import_rgba(2, 128, 96, &pixels(size, false)).unwrap();
    let (video, other) = (handle(1, size, true), handle(2, size, true));
    // As it is, scaled, fading (which reads the pixel below), and through the copy in RGB.
    let mut fading = surface(video, Rect::new(10.0, 120.0, 128.0, 96.0));
    if let DrawOp::Surface { opacity, .. } = &mut fading {
        *opacity = 0.6;
    }
    let ops = vec![
        surface(video, Rect::new(10.0, 10.0, 128.0, 96.0)),
        surface(video, Rect::new(150.0, 10.0, 101.0, 77.0)),
        fading,
        crossfade(video, other, Rect::new(150.0, 120.0, 128.0, 96.0)),
    ];
    gpu.render_uploaded(&graph(ops, vec![OUTPUT])).unwrap();
}

#[test]
fn yuv_clients_look_as_with_gles() {
    compare_linear_yuv(mirror);
}

#[test]
#[ignore = "draws on the GPU"]
fn yuv_clients_look_as_with_gles_on_the_gpu() {
    compare_linear_yuv(|| Mirror::new_on_the_gpu().expect("a GPU").0);
}

/// What a video may show: the corners of the colour space, greys and what lies between.
const COLORS: [[u8; 3]; 12] = [
    [255, 0, 0],
    [0, 255, 0],
    [0, 0, 255],
    [255, 255, 255],
    [0, 0, 0],
    [128, 128, 128],
    [0, 255, 255],
    [255, 0, 255],
    [255, 255, 0],
    [200, 120, 60],
    [40, 90, 160],
    [90, 160, 40],
];
/// Four of them in a row.
const PATCH: usize = 32;

/// `rgb` as the standard says it is coded: brightness and the two colours, in `bits` bits.
fn code(rgb: [u8; 3], coding: YuvCoding, bits: u32) -> [u16; 3] {
    let (red, green, blue) = match coding.matrix {
        YuvMatrix::Bt601 => (0.299, 0.587, 0.114),
        YuvMatrix::Bt709 => (0.2126, 0.7152, 0.0722),
        YuvMatrix::Bt2020 => (0.2627, 0.6780, 0.0593),
    };
    let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0);
    let y = red * r + green * g + blue * b;
    let cb = (b - y) / (2.0 * (1.0 - blue));
    let cr = (r - y) / (2.0 * (1.0 - red));
    let step = f64::from(1 << (bits - 8));
    let top = 256.0 * step - 1.0;
    let coded = match coding.range {
        YuvRange::Narrow => [
            (16.0 + 219.0 * y) * step,
            (128.0 + 224.0 * cb) * step,
            (128.0 + 224.0 * cr) * step,
        ],
        YuvRange::Full => [top * y, 128.0 * step + top * cb, 128.0 * step + top * cr],
    };
    coded.map(|c| c.round().clamp(0.0, top) as u16)
}

/// Fills a `VIDEO` buffer with [`COLORS`].
fn write_colors(buffer: &mut Buffer, coding: YuvCoding) {
    let bits = if buffer.fourcc == Fourcc::P010 { 10 } else { 8 };
    let (w, h) = (VIDEO.0 as usize, VIDEO.1 as usize);
    let (chroma, stride) = (buffer.planes[1].0 as usize, buffer.planes[1].1 as usize);
    let bytes = buffer.memory.bytes_mut();
    let mut put = |row: usize, i: usize, v: u16| {
        if bits == 10 {
            bytes[row + i * 2..row + i * 2 + 2].copy_from_slice(&(v << 6).to_le_bytes());
        } else {
            bytes[row + i] = v as u8;
        }
    };
    for y in 0..h {
        for x in 0..w {
            let color = COLORS[y / PATCH * 4 + x / PATCH];
            let [luma, cb, cr] = code(color, coding, bits);
            put(y * stride, x, luma);
            if y % 2 == 0 && x % 2 == 0 {
                put(chroma + y / 2 * stride, x, cb);
                put(chroma + y / 2 * stride, x + 1, cr);
            }
        }
    }
}

/// The colours are in the middle of the patches of a picture whose corner is at `at`.
fn assert_colors(frame: &RgbaFrame, at: (usize, usize), what: &str) {
    for (i, want) in COLORS.into_iter().enumerate() {
        let x = at.0 + i % 4 * PATCH + PATCH / 2;
        let y = at.1 + i / 4 * PATCH + PATCH / 2;
        let p = (y * frame.width as usize + x) * 4;
        let have = &frame.data[p..p + 3];
        assert!(
            (0..3).all(|c| have[c].abs_diff(want[c]) <= 3),
            "{what}: {have:?}, not {want:?}"
        );
    }
}

/// Colours that are known come out of every matrix and range, with GLES and with Vulkan, also after
/// the app says something else about a buffer that is in use.
fn show_known_colors(mut gpu: Mirror) {
    for fourcc in [Fourcc::Nv12, Fourcc::P010] {
        let Some(mut buffer) = Buffer::new(VIDEO, fourcc) else {
            return;
        };
        let dmabuf = buffer.dmabuf();
        for matrix in YuvMatrix::ALL {
            for range in YuvRange::ALL {
                let coding = YuvCoding::new(matrix, range);
                let what = format!("{fourcc:?} {matrix:?} {range:?}");
                write_colors(&mut buffer, coding);
                gpu.import_dmabuf(1, &dmabuf, coding, true)
                    .unwrap_or_else(|e| panic!("{what}: {e}"));
                let video = handle(1, VIDEO, true);
                let ops = vec![
                    surface(video, Rect::new(10.0, 10.0, 128.0, 96.0)),
                    // Through the copy in RGB.
                    crossfade(video, video, Rect::new(150.0, 120.0, 128.0, 96.0)),
                ];
                let g = graph(ops, vec![OUTPUT]);
                let (_, vulkan) = gpu.vulkan().render_rgba(&g).unwrap();
                let gles = gpu.render_uploaded(&g).unwrap();
                for (frame, who) in [(&gles, "GLES"), (&vulkan, "Vulkan")] {
                    assert_colors(frame, (10, 10), &format!("{what} {who}"));
                    assert_colors(frame, (150, 120), &format!("{what} {who}, a copy"));
                }
            }
        }
    }
}

#[test]
fn known_colors_come_out_of_every_coding() {
    show_known_colors(mirror());
}

#[test]
#[ignore = "draws on the GPU"]
fn known_colors_come_out_of_every_coding_on_the_gpu() {
    show_known_colors(Mirror::new_on_the_gpu().expect("a GPU").0);
}

/// Video as decoders hand it over. GBM makes no tiled NV12, but a tile holds bytes, whatever the
/// format: a buffer of single bytes, half as high again, has the rows of both planes in place.
#[test]
#[ignore = "draws on the GPU"]
fn tiled_video_looks_as_with_gles_on_the_gpu() {
    let formats = {
        let (mut gpu, _) = Mirror::new_on_the_gpu().expect("a GPU");
        gpu.vulkan().dmabuf_formats()
    };
    let (w, h) = VIDEO;
    let mut tiled = 0;
    for &Format {
        code: fourcc,
        modifier,
    } in formats.iter()
    {
        let bytes = match fourcc {
            Fourcc::Nv12 => 1,
            Fourcc::P010 => 2,
            _ => continue,
        };
        let (mut gpu, node) = Mirror::new_on_the_gpu().expect("a GPU");
        let gbm = GbmDevice::new(node).expect("GBM");
        let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::empty());
        let carrier = allocator.create_buffer((w * bytes, h * 3 / 2), Fourcc::R8, &[modifier]);
        let mut carrier = match carrier {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{fourcc:?} {modifier:?}: GBM has none ({e})");
                continue;
            }
        };
        carrier
            .map_mut(0, 0, w * bytes, h * 3 / 2, |map| {
                let stride = map.stride() as usize;
                write_yuv(
                    map.buffer_mut(),
                    VIDEO,
                    stride * h as usize,
                    stride,
                    bytes == 2,
                );
            })
            .expect("mapped");
        let whole = carrier.export().expect("a dmabuf");
        let first = &whole.planes()[0];
        let stride = first.stride;
        let planes = [first.offset, first.offset + stride * h].map(|offset| Plane {
            fd: first.fd.try_clone().unwrap(),
            offset,
            stride,
        });
        let format = Format {
            code: fourcc,
            modifier,
        };
        let none = DmabufFlags::empty();
        let video = Dmabuf::new(planes.into(), (w, h), format, none, None).unwrap();
        compare_yuv(&mut gpu, &video);
        eprintln!("{fourcc:?} {modifier:?}: as with GLES");
        tiled += u32::from(modifier != Modifier::Linear);
    }
    assert!(tiled > 1, "no tiled layout was tried");
}

/// Every layout the GPU has for a screen: Vulkan draws a picture into it, and both renderers show
/// that buffer as a client's. The same picture from memory says what it must look like.
#[test]
#[ignore = "draws on the GPU"]
fn tiled_buffers_are_drawn_to_and_read_on_the_gpu() {
    let (w, h) = (320, 240);
    let picture = pixels((w, h), false);
    let mut seen = 0;
    let formats = {
        let (mut gpu, _) = Mirror::new_on_the_gpu().expect("a GPU");
        let vk = gpu.vulkan();
        vk.dmabuf_formats()
            .intersection(&vk.dmabuf_render_formats())
    };
    for Format {
        code: fourcc,
        modifier,
    } in formats.iter().copied()
    {
        if !matches!(fourcc, Fourcc::Xrgb8888 | Fourcc::Xrgb2101010) {
            continue;
        }
        let (mut gpu, node) = Mirror::new_on_the_gpu().expect("a GPU");
        let gbm = GbmDevice::new(node).expect("GBM");
        let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
        let buffer = match allocator.create_buffer((w, h), fourcc, &[modifier]) {
            Ok(b) => b.export().expect("a dmabuf"),
            // Such as layouts only the media engine makes.
            Err(e) => {
                eprintln!("{fourcc:?} {modifier:?}: GBM has none ({e})");
                continue;
            }
        };
        gpu.import_rgba(1, w, h, &picture).unwrap();
        let ops = vec![surface(handle(1, (w, h), true), OUTPUT)];
        let drawn = graph(ops, vec![OUTPUT]);
        // Twice, the second time over the first picture and only in a part of it.
        let first = graph(vec![solid(OUTPUT, LinearRgba::BLACK)], vec![OUTPUT]);
        for g in [&first, &drawn] {
            let (_, fence) = gpu
                .vulkan()
                .render_to_dmabuf(g, &buffer, 0, Vec::new())
                .unwrap_or_else(|e| panic!("{fourcc:?} {modifier:?}: {e}"));
            wait(fence);
        }
        gpu.import_dmabuf(2, &buffer, YuvCoding::default(), true)
            .unwrap_or_else(|e| panic!("{fourcc:?} {modifier:?}: {e}"));
        let shown = graph(vec![surface(handle(2, (w, h), true), OUTPUT)], vec![OUTPUT]);
        let shown = gpu.render_uploaded(&shown).unwrap();
        let (_, want) = gpu.vulkan().render_rgba(&drawn).unwrap();
        let (diff, _) = shown.diff(&want, 3).unwrap();
        assert_eq!(
            diff.differing_pixels, 0,
            "{fourcc:?} {modifier:?}: {diff:?}"
        );
        eprintln!("{fourcc:?} {modifier:?}: drawn and read");
        seen += 1;
    }
    assert!(seen > 1, "no tiled layout was tried");
}

#[test]
fn a_screen_buffer_gets_the_picture_upright() {
    let size = (320, 240);
    for fourcc in [Fourcc::Xrgb8888, Fourcc::Xbgr8888, Fourcc::Xrgb2101010] {
        let Some(screen) = Buffer::new(size, fourcc) else {
            return;
        };
        let mut gpu = vulkan();
        let b = (150, 110);
        gpu.import_rgba8(1, b.0, b.1, &pixels(b, false), true)
            .unwrap();
        let ops = vec![surface(
            handle(1, b, true),
            Rect::new(20.0, 10.0, 150.0, 110.0),
        )];
        let g = graph(ops, vec![OUTPUT]);
        let (_, fence) = gpu
            .render_to_dmabuf(&g, &screen.dmabuf(), 0, Vec::new())
            .unwrap();
        wait(fence);
        let (_, want) = gpu.render_rgba(&g).unwrap();
        assert_shows(&screen, &want, &format!("{fourcc:?}"));
        assert_eq!(gpu.validation_messages(), Some(0));
    }
}

/// Three buffers in turn, as a swapchain, with a client that commits a dmabuf and one that commits
/// shared memory. No frame waits for the one before it.
#[test]
fn frames_overlap_and_draw_only_their_damage() {
    let size = (320, 240);
    let client = (64, 48);
    let mut screens = Vec::new();
    let mut clients = Vec::new();
    for shade in 0..3u8 {
        let Some(screen) = Buffer::new(size, Fourcc::Xrgb8888) else {
            return;
        };
        screens.push(screen);
        let mut buffer = Buffer::new(client, Fourcc::Xrgb8888).unwrap();
        let rgba: Vec<u8> = pixels(client, false)
            .iter()
            .map(|c| c.saturating_sub(shade * 60))
            .collect();
        buffer.write_rgb(&rgba);
        clients.push(buffer);
    }
    let mut gpu = vulkan();
    let mut shm = pixels(client, false);
    let xrgb = Fourcc::Xrgb8888;
    gpu.upload_shm(1, &picture(xrgb, client, 64 * 4, &shm), &[], true)
        .unwrap();
    let mut made = 0;
    let mut last = None;
    for n in 0..24usize {
        // The dmabuf client commits a new frame in a buffer it used before.
        let id = 100 + n as u64;
        gpu.import_dmabuf(id, &clients[n % 3].dmabuf(), YuvCoding::default(), true)
            .unwrap();
        if n > 0 {
            gpu.remove_texture(id - 1);
        }
        // The other changes a part of its buffer, and says so with rectangles that overlap.
        let line = n % 48;
        shm[line * 64 * 4..(line + 1) * 64 * 4].fill(n as u8 * 10);
        let damage = [(0, line as u32, 40, 1), (30, line as u32, 90, 1)];
        gpu.upload_shm(1, &picture(xrgb, client, 64 * 4, &shm), &damage, true)
            .unwrap();

        let still = Rect::new(20.0, 20.0, 64.0, 48.0);
        let video = Rect::new(120.0, 20.0, 64.0, 48.0);
        let at = |n: usize| Rect::new(10.0 + n as f32 * 9.0, 150.0, 30.0, 30.0);
        let ops = vec![
            surface(handle(1, client, true), still),
            surface(handle(id, client, true), video),
            solid(at(n), LinearRgba::new(0.8, 0.2, 0.1, 1.0)),
        ];
        let damage = vec![still, video, at(n), at(n.saturating_sub(1))];
        let g = graph(ops, if n == 0 { vec![OUTPUT] } else { damage });
        let age = if n < 3 { 0 } else { 3 };
        let (stats, fence) = gpu
            .render_to_dmabuf(
                &g,
                &screens[n % 3].dmabuf(),
                age,
                last.take().into_iter().collect(),
            )
            .unwrap();
        assert_eq!(stats.partial_damage_active, n > 0, "frame {n}");
        if n == 6 {
            made = gpu.target_allocations();
        }
        if n == 23 {
            assert_eq!(
                gpu.target_allocations(),
                made,
                "a steady frame made a target"
            );
            wait(fence);
            let (_, want) = gpu.render_rgba(&g).unwrap();
            assert_shows(&screens[n % 3], &want, "the last frame");
        } else {
            last = fence;
        }
    }
    assert_eq!(gpu.client_dmabuf_count(), 3);
    assert_eq!(gpu.validation_messages(), Some(0));
}

/// The buffer of a window that no frame shows is let go of after a while, also in the driver, and
/// shows the same picture once it is imported again. One that is shown stays, however old it is.
#[test]
fn a_buffer_that_no_frame_shows_is_let_go_of() {
    let mut gpu = vulkan();
    let size = (64, 48);
    let Some(mut buffers) = (0..2)
        .map(|_| Buffer::new(size, Fourcc::Xrgb8888))
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    for buffer in &mut buffers {
        buffer.write_rgb(&pixels(size, false));
    }
    let start = Instant::now();
    let at = |secs| Some(start + Duration::from_secs(secs));
    let after = Duration::from_secs(10);
    let show = |gpu: &mut VulkanRenderBackend, id| {
        let rect = Rect::new(20.0, 20.0, 64.0, 48.0);
        let g = graph(vec![surface(handle(id, size, true), rect)], vec![OUTPUT]);
        gpu.render_rgba(&g).unwrap().1.data
    };
    gpu.set_fixed_time(at(0));
    for (id, buffer) in [(1, &buffers[0]), (2, &buffers[1])] {
        gpu.import_dmabuf(id, &buffer.dmabuf(), YuvCoding::default(), true)
            .unwrap();
    }
    let before = show(&mut gpu, 2);
    show(&mut gpu, 1);
    gpu.set_fixed_time(at(9));
    show(&mut gpu, 1);
    assert_eq!(gpu.forget_unshown_dmabufs(after, &[]), [0u64; 0]);
    gpu.set_fixed_time(at(11));
    assert_eq!(gpu.forget_unshown_dmabufs(after, &[2]), [0u64; 0], "kept");
    assert_eq!(gpu.forget_unshown_dmabufs(after, &[]), [2]);
    // The next frame lets the driver's part go too.
    show(&mut gpu, 1);
    assert_eq!(gpu.client_dmabuf_count(), 1);

    gpu.import_dmabuf(2, &buffers[1].dmabuf(), YuvCoding::default(), true)
        .unwrap();
    assert_eq!(show(&mut gpu, 2), before);
    assert_eq!(gpu.validation_messages(), Some(0));
}

#[test]
fn padded_and_partial_shared_memory() {
    let size = (90u32, 60u32);
    let stride = 90 * 4 + 24;
    let tight = pixels(size, true);
    let mut padded = vec![0xee; stride * 60];
    for (from, to) in tight
        .chunks_exact(90 * 4)
        .zip(padded.chunks_exact_mut(stride))
    {
        to[..90 * 4].copy_from_slice(from);
    }
    let g = graph(
        vec![surface(
            handle(1, size, false),
            Rect::new(5.0, 5.0, 90.0, 60.0),
        )],
        vec![OUTPUT],
    );
    let abgr = Fourcc::Abgr8888;
    let mut gpu = vulkan();
    gpu.import_rgba8(1, 90, 60, &tight, false).unwrap();
    let (_, want) = gpu.render_rgba(&g).unwrap();
    gpu.remove_texture(1);

    // First everything, but with a wrong corner. The last row needs no padding after it.
    let mut wrong = padded.clone();
    for row in 10..20 {
        wrong[row * stride + 80..row * stride + 160].fill(0);
    }
    let short = &wrong[..stride * 59 + 90 * 4];
    gpu.upload_shm(
        1,
        &picture(abgr, size, stride, short),
        &[(0, 0, 1, 1)],
        false,
    )
    .unwrap();
    let (_, bad) = gpu.render_rgba(&g).unwrap();
    assert_ne!(bad.data, want.data);
    // Then only that corner.
    gpu.upload_shm(
        1,
        &picture(abgr, size, stride, &padded),
        &[(20, 10, 20, 10)],
        false,
    )
    .unwrap();
    let (_, have) = gpu.render_rgba(&g).unwrap();
    assert_eq!(have.data, want.data);

    let too_short = &padded[..stride * 59];
    assert!(
        gpu.upload_shm(1, &picture(abgr, size, stride, too_short), &[], false)
            .is_err()
    );
    assert_eq!(gpu.validation_messages(), Some(0));
}

#[test]
fn bad_dmabufs_are_refused() {
    let size = (64, 64);
    let Some(buffer) = Buffer::new(size, Fourcc::Nv12) else {
        return;
    };
    let other = Buffer::new(size, Fourcc::Nv12).unwrap();
    let mut gpu = vulkan();
    gpu.import_dmabuf(1, &buffer.dmabuf(), YuvCoding::default(), true)
        .unwrap();

    let plane = |of: &Buffer, i: usize| of.dmabuf_planes().remove(i);
    let both = || buffer.dmabuf_planes();
    let nv12 = buffer.dmabuf().format();
    let implicit = Format {
        modifier: Modifier::Invalid,
        ..nv12
    };
    let unknown = Format {
        code: Fourcc::Yuyv,
        ..nv12
    };
    let cases = [
        ("a plane is missing", vec![plane(&buffer, 0)], size, nv12),
        (
            "planes in two buffers",
            vec![plane(&buffer, 0), plane(&other, 1)],
            size,
            nv12,
        ),
        ("an implicit modifier", both(), size, implicit),
        ("an unknown format", both(), size, unknown),
        ("a buffer that is too small", both(), (64, 4096), nv12),
        ("no width", both(), (0, 64), nv12),
    ];
    for (what, planes, size, format) in cases {
        let bad = Dmabuf::new(planes, size, format, DmabufFlags::empty(), None).unwrap();
        let done = gpu.import_dmabuf(2, &bad, YuvCoding::default(), true);
        assert!(done.is_err(), "{what}");
    }
    let g = graph(Vec::new(), vec![OUTPUT]);
    let refused = gpu.render_to_dmabuf(&g, &buffer.dmabuf(), 0, Vec::new());
    assert!(refused.is_err(), "a YUV screen of another size");
    assert!(!gpu.is_broken());
    gpu.render_rgba(&g).unwrap();
    assert_eq!(gpu.validation_messages(), Some(0));
}
