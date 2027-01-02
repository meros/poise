//! Software Vulkan with the buffers of a real card, as when the card's own Vulkan has failed: it draws
//! the screens, and shows what the apps have drawn on the card.

use std::os::fd::OwnedFd;
use std::time::Duration;

use poise_buffer::{
    Allocator, CardFile, Dmabuf, Fence, Fourcc, GbmAllocator, GbmBufferFlags, GbmDevice, Modifier,
};
use poise_golden::Golden as _;
use poise_math::{ColorDescription, Mat4, Rect, RenderingIntent, YuvCoding, YuvMatrix, YuvRange};
use poise_render::card_reader::CardReader;
use poise_render::{
    CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, RenderPass, RgbaFrame,
    VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId};
use poise_types::{OutputTransform, SurfaceId};

use crate::support::udmabuf::{Buffer, pixels};

/// Not a round number of tiles.
const SIZE: (u32, u32) = (500, 300);

/// The card, its Vulkan and the one on the processor.
fn card() -> Option<(GbmDevice, VulkanRenderBackend, VulkanRenderBackend)> {
    let Ok(gpu) = VulkanRenderBackend::new(VulkanDevicePreference::HardwareOnly) else {
        eprintln!("skipping: no GPU with Vulkan");
        return None;
    };
    let node = gpu.capabilities().render_node.expect("a render node");
    let path = format!("/dev/dri/renderD{}", libc::minor(node));
    let file = std::fs::File::options().read(true).write(true).open(path);
    let file = CardFile::new(OwnedFd::from(file.expect("the render node")));
    let software = VulkanRenderBackend::new(VulkanDevicePreference::Software).expect("Lavapipe");
    Some((GbmDevice::new(file).expect("GBM"), gpu, software))
}

fn buffer(card: &GbmDevice, modifier: Modifier, flags: GbmBufferFlags) -> Option<Dmabuf> {
    GbmAllocator::new(card.clone(), flags)
        .create_buffer(SIZE, Fourcc::Xrgb8888, &[modifier])
        .ok()
        .map(|b| b.export().expect("a dmabuf"))
}

fn wait(fence: Option<Fence>) {
    assert!(fence.is_none_or(|f| f.wait_for(Duration::from_secs(10)).expect("a wait")));
}

/// The picture `id` over the whole output.
fn shows(id: u64, size: (u32, u32)) -> RenderGraph {
    let output = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
    let mut graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
    graph.kms_plan.cursor = CursorPlanePlan::Hidden;
    graph.direct_scanout = false;
    let surface = DrawOp::Surface {
        node_id: SceneNodeId(1),
        surface: SurfaceId(1),
        buffer: BufferHandle {
            id,
            width: size.0,
            height: size.1,
            opaque: true,
            generation: id,
            turn: OutputTransform::Normal,
        },
        src_rect: None,
        local_rect: output,
        world_transform: Mat4::translation(0.0, 0.0, 0.0),
        world_bounds: output,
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
    graph.passes = vec![RenderPass {
        id: PassId(0),
        depends_on: vec![],
        kind: PassKind::MainComposite { ops: vec![surface] },
    }];
    graph
}

fn assert_same(what: &str, have: &RgbaFrame, want: &RgbaFrame, steps: u8) {
    let (diff, _) = have.diff(want, steps).expect("one size");
    assert_eq!(diff.differing_pixels, 0, "{what}: {diff:?}");
}

#[test]
fn what_an_app_drew_on_the_card_is_shown_in_every_layout() {
    let Some((card, mut gpu, mut software)) = card() else {
        return;
    };
    let picture = pixels(SIZE, false);
    for vk in [&mut gpu, &mut software] {
        vk.import_rgba8(1, SIZE.0, SIZE.1, &picture, true).unwrap();
    }
    let (_, want) = software.render_rgba(&shows(1, SIZE)).unwrap();
    let reader = CardReader::new(card.clone()).expect("the driver copies");
    let mut layouts = 0;
    for format in gpu.dmabuf_render_formats().iter() {
        let drawn = (format.code == Fourcc::Xrgb8888)
            .then(|| buffer(&card, format.modifier, GbmBufferFlags::RENDERING))
            .flatten();
        let Some(drawn) = drawn else { continue };
        let (_, done) = gpu
            .render_to_dmabuf(&shows(1, SIZE), &drawn, 0, vec![])
            .unwrap();
        wait(done);
        reader
            .give(&mut software, 2, &drawn, YuvCoding::default(), true)
            .unwrap();
        let (_, have) = software.render_rgba(&shows(2, SIZE)).unwrap();
        // The card's own frame has noise of less than a step.
        assert_same(&format!("{:?}", format.modifier), &have, &want, 2);
        layouts += 1;
    }
    assert!(layouts > 1, "{layouts}: linear and one of the card's own");
}

#[test]
fn a_video_on_the_card_is_shown_too() {
    let Some((card, _, mut software)) = card() else {
        return;
    };
    let reader = CardReader::new(card).expect("the driver copies");
    let size = (128, 96);
    for fourcc in [Fourcc::Nv12, Fourcc::P010] {
        for coding in [
            YuvCoding::default(),
            YuvCoding::new(YuvMatrix::Bt601, YuvRange::Full),
        ] {
            let Some(mut video) = Buffer::new(size, fourcc) else {
                return;
            };
            video.write_yuv();
            software
                .import_dmabuf(1, &video.dmabuf(), coding, true)
                .unwrap();
            let (_, want) = software.render_rgba(&shows(1, size)).unwrap();
            reader
                .give(&mut software, 2, &video.dmabuf(), coding, true)
                .unwrap();
            let (_, have) = software.render_rgba(&shows(2, size)).unwrap();
            let at = |f: &RgbaFrame, x, y| f.pixel(x, y);
            // The colour has half the size, and here it is not smoothed between its pixels: it is
            // compared where it changes little, by what a person would see.
            let far = (0..size.1)
                .flat_map(|y| (0..size.0).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let (a, b) = (at(&have, x, y), at(&want, x, y));
                    (0..3).any(|i| a[i].abs_diff(b[i]) > 8)
                })
                .count();
            assert_eq!(far, 0, "{fourcc:?} {coding:?}");
        }
    }
}

#[test]
fn software_draws_into_a_screens_buffer_on_the_card() {
    let Some((card, _, mut software)) = card() else {
        return;
    };
    let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
    let screen = buffer(&card, Modifier::Linear, flags).expect("a linear buffer");
    let picture = pixels(SIZE, false);
    software
        .import_rgba8(1, SIZE.0, SIZE.1, &picture, true)
        .unwrap();
    let (_, want) = software.render_rgba(&shows(1, SIZE)).unwrap();
    let (_, done) = software
        .render_to_dmabuf(&shows(1, SIZE), &screen, 0, vec![])
        .unwrap();
    wait(done);
    let reader = CardReader::new(card).expect("the driver copies");
    reader
        .give(&mut software, 2, &screen, YuvCoding::default(), true)
        .unwrap();
    let (_, have) = software.render_rgba(&shows(2, SIZE)).unwrap();
    assert_same("the screen", &have, &want, 2);
}

/// A buffer that no driver made is refused, and says what it was.
#[test]
fn a_buffer_that_the_card_does_not_know_is_an_error() {
    let Some((card, _, mut software)) = card() else {
        return;
    };
    let Some(other) = Buffer::new((64, 64), Fourcc::Xrgb8888) else {
        return;
    };
    let plane = other.dmabuf_planes();
    let format = poise_buffer::Format {
        code: Fourcc::Xrgb8888,
        // Of a maker that this card is not from.
        modifier: Modifier::from(0x0e00_0000_0000_0001),
    };
    let none = poise_buffer::dmabuf::DmabufFlags::empty();
    let strange = Dmabuf::new(plane, (64, 64), format, none, None).unwrap();
    let reader = CardReader::new(card).expect("the driver copies");
    let said = reader.give(&mut software, 1, &strange, YuvCoding::default(), true);
    let said = said.expect_err("refused").to_string();
    assert!(said.contains("0xe00000000000001"), "{said}");
}
