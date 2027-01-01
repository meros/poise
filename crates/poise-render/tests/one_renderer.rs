//! What Poise asks of a renderer, asked of GLES and of Vulkan in the same words. That their pictures
//! are the same is for `vulkan_parity.rs`; here is what they do with buffers, fences and failures.

use std::time::Duration;

use poise_buffer::dmabuf::{DmabufFlags, Plane};
use poise_buffer::{Dmabuf, Format, Fourcc, Modifier};
use poise_math::{ColorDescription, LinearRgba, Mat4, Rect, RenderingIntent, YuvCoding};
use poise_render::gles::GlesRenderer;
use poise_render::{
    ActiveRendererKind, CaptureLook, CursorPlanePlan, DrawOp, PassId, PassKind, Pixels,
    RenderGraph, RenderPass, Renderer, RgbaFrame, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{SceneGraph, SceneNodeId};
use poise_types::SurfaceId;

use crate::support::buffer::buffer;
use crate::support::udmabuf::{Buffer, pixels};

const OUTPUT: Rect = Rect::new(0.0, 0.0, 96.0, 64.0);
const SIZE: (u32, u32) = (40, 24);
const AT: Rect = Rect::new(8.0, 8.0, 40.0, 24.0);

/// `check` with each renderer, on Mesa's software drivers.
fn each(check: impl Fn(&mut dyn Renderer)) {
    let mut gles = GlesRenderer::new_software().expect("llvmpipe");
    check(&mut gles);
    let mut vulkan =
        VulkanRenderBackend::new_validated(VulkanDevicePreference::Software).expect("Lavapipe");
    check(&mut vulkan);
    assert_eq!(vulkan.validation_messages(), Some(0));
}

/// The picture `id` in the output, and a new frame of it.
fn graph(id: u64) -> RenderGraph {
    let mut graph = RenderGraph::compile(&SceneGraph::new(), OUTPUT, vec![OUTPUT]);
    let op = DrawOp::Surface {
        node_id: SceneNodeId(1),
        surface: SurfaceId(1),
        buffer: buffer(id, SIZE.0, SIZE.1, true),
        src_rect: None,
        local_rect: Rect::new(0.0, 0.0, AT.w, AT.h),
        world_transform: Mat4::translation(AT.x, AT.y, 0.0),
        world_bounds: AT,
        opacity: 1.0,
        clip: None,
        rounded: None,
        fill_key: None,
        srgb_blend: true,
        is_clone: false,
        mipmapped: false,
        color_description: ColorDescription::srgb(),
        rendering_intent: RenderingIntent::Perceptual,
    };
    graph.kms_plan.cursor = CursorPlanePlan::Hidden;
    graph.direct_scanout = false;
    graph.passes = vec![RenderPass {
        id: PassId(0),
        depends_on: vec![],
        kind: PassKind::MainComposite { ops: vec![op] },
    }];
    graph
}

/// The pixels of [`AT`] in `frame`, row by row.
fn shown(frame: &RgbaFrame) -> Vec<u8> {
    let (x, y) = (AT.x as usize, AT.y as usize);
    let row = frame.width as usize * 4;
    (y..y + SIZE.1 as usize)
        .flat_map(|line| &frame.data[line * row + x * 4..][..SIZE.0 as usize * 4])
        .copied()
        .collect()
}

#[track_caller]
fn assert_near(have: &[u8], want: &[u8], what: &str) {
    assert_eq!(have.len(), want.len(), "{what}");
    let worst = have.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(worst <= Some(2), "{what}: {worst:?} off");
}

fn colour(rgba: [u8; 4]) -> Vec<u8> {
    rgba.repeat((SIZE.0 * SIZE.1) as usize)
}

const RED: [u8; 4] = [220, 20, 40, 255];
const BLUE: [u8; 4] = [20, 40, 220, 255];

#[test]
fn an_imported_buffer_shows_what_the_client_draws_until_it_is_let_go() {
    each(|renderer| {
        let Some(mut buffer) = Buffer::new(SIZE, Fourcc::Xrgb8888) else {
            return;
        };
        let kind = renderer.kind();
        let want = pixels(SIZE, false);
        buffer.write_rgb(&want);
        let dmabuf = buffer.dmabuf();
        assert!(renderer.dmabuf_formats().contains(&dmabuf.format()));
        (renderer.import(1, &dmabuf, YuvCoding::default(), true)).expect("import");
        let (stats, frame) = renderer.draw_pixels(&graph(1)).expect("draw");
        assert_eq!(stats.missing_textures, 0);
        assert_near(&shown(&frame), &want, &format!("{kind:?}"));

        // Its next picture comes in the same buffer, with an id of its own.
        buffer.write_rgb(&colour(RED));
        (renderer.import(2, &dmabuf, YuvCoding::default(), true)).expect("import");
        let (_, frame) = renderer.draw_pixels(&graph(2)).expect("draw");
        assert_near(&shown(&frame), &colour(RED), &format!("{kind:?}, again"));

        assert_eq!(renderer.picture_count(), 2);
        renderer.retain(&|id| id == 2);
        assert_eq!(renderer.picture_count(), 1);
        let (stats, _) = renderer.draw_pixels(&graph(1)).expect("draw");
        assert_eq!(stats.missing_textures, 1, "{kind:?} still has it");
    });
}

/// Also of rows with a gap after them, the last of which has none.
#[test]
fn an_upload_reads_only_the_damage() {
    let (row, stride) = (SIZE.0 as usize * 4, SIZE.0 as usize * 4 + 24);
    let padded = |rgba: [u8; 4]| {
        let mut bytes = vec![0xee; stride * (SIZE.1 as usize - 1) + row];
        for line in bytes.chunks_mut(stride) {
            line[..row].copy_from_slice(&rgba.repeat(SIZE.0 as usize));
        }
        bytes
    };
    for fourcc in [Fourcc::Abgr8888, Fourcc::Xbgr8888] {
        each(|renderer| {
            let what = format!("{:?}, {fourcc:?}", renderer.kind());
            let mut upload = |stride, bytes: &[u8], damage: &[_]| {
                let picture = Pixels {
                    fourcc,
                    size: SIZE,
                    stride,
                    bytes,
                };
                let done = renderer.upload(1, &picture, damage, true);
                done.map(|()| renderer.draw_pixels(&graph(1)).expect("draw").1)
            };
            // Nothing is known of it yet, so all of it is read.
            let first = upload(stride, &padded(RED), &[(0, 0, 1, 1)]).expect("upload");
            assert_near(&shown(&first), &colour(RED), &what);

            // Damage may overlap and reach outside.
            let damage = [(4, 2, 8, 4), (6, 3, 2, 2), (30, 20, 99, 99), (50, 0, 9, 9)];
            let part = upload(stride, &padded(BLUE), &damage).expect("upload");
            let mut want = colour(RED);
            for (x, y, w, h) in damage {
                for line in y..(y + h).min(SIZE.1) {
                    for at in x..(x + w).min(SIZE.0) {
                        let at = (line * SIZE.0 + at) as usize * 4;
                        want[at..at + 4].copy_from_slice(&BLUE);
                    }
                }
            }
            assert_near(&shown(&part), &want, &format!("{what}, a part"));

            let all = upload(row, &colour(BLUE), &[]).expect("upload");
            assert_near(&shown(&all), &colour(BLUE), &format!("{what}, all"));

            assert!(upload(stride, &padded(RED)[1..], &[]).is_err(), "{what}");
            assert!(upload(row - 4, &colour(RED), &[]).is_err(), "{what}");
        });
    }
}

#[test]
fn a_screens_buffer_has_the_picture_once_the_fence_signals() {
    let size = (OUTPUT.w as u32, OUTPUT.h as u32);
    each(|renderer| {
        let Some(screen) = Buffer::new(size, Fourcc::Xrgb8888) else {
            return;
        };
        let kind = renderer.kind();
        let target = screen.dmabuf();
        assert!(renderer.dmabuf_render_formats().contains(&target.format()));
        for rgba in [RED, BLUE] {
            let picture = colour(rgba);
            (renderer.upload(1, &Pixels::rgba(SIZE, &picture), &[], true)).expect("upload");
            let (_, done) = renderer
                .draw(&graph(1), &target, 0, LinearRgba::BLACK)
                .expect("draw");
            if let Some(done) = done {
                assert!(done.wait_for(Duration::from_secs(20)).expect("a fence"));
                assert!(done.is_signaled());
            }
            let frame = RgbaFrame::from_rgba(size.0, size.1, screen.read()).expect("pixels");
            assert_near(&shown(&frame), &picture, &format!("{kind:?}"));
            assert_eq!(
                frame.pixel(1, 1)[..3],
                [0, 0, 0],
                "{kind:?}: the clear colour"
            );
        }

        // A capture into a client's buffer, for which the last frame is of no matter.
        let look = CaptureLook {
            clear_color: LinearRgba::BLACK,
            wallpaper: false,
            size,
        };
        let done = renderer.capture_into(&graph(1), look, &target);
        let _ = done.expect("a capture").map(|done| done.wait());
        let (_, pixels) = renderer.capture(&graph(1), look).expect("a capture");
        assert_near(&screen.read(), &pixels.data, &format!("{kind:?}: captures"));
    });
}

#[test]
fn the_client_gets_its_buffer_back_once_its_picture_is_copied() {
    each(|renderer| {
        let Some(mut buffer) = Buffer::new(SIZE, Fourcc::Xrgb8888) else {
            return;
        };
        let kind = renderer.kind();
        let want = pixels(SIZE, false);
        buffer.write_rgb(&want);
        (renderer.import(1, &buffer.dmabuf(), YuvCoding::default(), true)).expect("import");
        assert!(renderer.take_over(1).expect("a copy"), "{kind:?}");
        for frame in 0..2 {
            let (_, drawn) = renderer.draw_pixels(&graph(1)).expect("draw");
            assert_near(&shown(&drawn), &want, &format!("{kind:?}, {frame}"));
            buffer.write_rgb(&colour(RED));
        }
        assert!(!renderer.take_over(7).expect("no picture"), "{kind:?}");
    });
}

fn open_files() -> usize {
    std::fs::read_dir("/proc/self/fd").expect("/proc").count()
}

/// A buffer whose planes are an open file, and no memory of a GPU.
fn no_buffer(size: (u32, u32), format: Format) -> Dmabuf {
    let file = std::fs::File::open("/dev/null").expect("a file");
    let plane = || Plane {
        fd: file.try_clone().expect("a file").into(),
        offset: 0,
        stride: size.0 * 4,
    };
    let planes = match format.code {
        Fourcc::Nv12 | Fourcc::P010 => vec![plane(), plane()],
        _ => vec![plane()],
    };
    Dmabuf::new(planes, size, format, DmabufFlags::empty(), None).expect("planes")
}

/// llvmpipe looks into some of them only when it draws, so that is no failure. Nothing of them may
/// stay open either way.
#[test]
fn a_buffer_that_cannot_be_imported_leaves_nothing_open() {
    each(|renderer| {
        let kind = renderer.kind();
        let round = |renderer: &mut dyn Renderer| {
            let mut refused = 0;
            for (code, modifier) in [
                (Fourcc::Xrgb8888, Modifier::Linear),
                (Fourcc::Nv12, Modifier::Linear),
                // No software driver knows the layouts of a GPU.
                (Fourcc::Xrgb8888, Modifier::I915_y_tiled),
                (Fourcc::R8, Modifier::I915_y_tiled),
            ] {
                let buffer = no_buffer((64, 64), Format { code, modifier });
                let done = renderer.import(1, &buffer, YuvCoding::default(), true);
                refused += u32::from(done.is_err());
                renderer.retain(&|_| false);
                renderer.trim(Duration::ZERO).expect("trim");
            }
            refused
        };
        // What the driver opens once is not a leak.
        assert!(round(renderer) >= 2, "{kind:?}");
        let before = open_files();
        for _ in 0..8 {
            round(renderer);
        }
        assert_eq!(open_files(), before, "{kind:?}");
        assert_eq!(renderer.picture_count(), 0, "{kind:?}");
        // And it goes on.
        assert!(!renderer.is_lost(), "{kind:?}");
        let picture = colour(RED);
        (renderer.upload(1, &Pixels::rgba(SIZE, &picture), &[], true)).expect("upload");
        let (_, frame) = renderer.draw_pixels(&graph(1)).expect("draw");
        assert_near(&shown(&frame), &picture, &format!("{kind:?}"));
    });
}

/// A screen's buffers are chosen from what the renderer can draw into (`poise_buffer::Layouts`).
#[test]
fn a_buffer_that_is_only_read_is_refused_as_a_target() {
    let size = (OUTPUT.w as u32, OUTPUT.h as u32);
    each(|renderer| {
        let kind = renderer.kind();
        let (reads, draws) = (renderer.dmabuf_formats(), renderer.dmabuf_render_formats());
        let only_read: Vec<Format> = (reads.iter().copied())
            .filter(|format| !draws.contains(format))
            .collect();
        // Which ones depends on the driver, and an older Lavapipe has none.
        if kind == ActiveRendererKind::Gles {
            assert!(
                only_read.iter().any(|format| format.code == Fourcc::Nv12),
                "llvmpipe reads video, and draws none"
            );
        }
        for format in only_read {
            let drawn = renderer.draw(&graph(1), &no_buffer(size, format), 0, LinearRgba::BLACK);
            let refused = drawn.expect_err("no target").to_string();
            assert!(
                refused.contains("only read"),
                "{kind:?}, {format:?}: {refused}"
            );
        }
        assert!(!renderer.is_lost(), "{kind:?}");
    });
}
