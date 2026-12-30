//! What the GPU leaves in a 10-bit screen buffer of an HDR10 output, read back as the display engine
//! would read it: drawn as the session does, into every layout GBM gives, at the size of a laptop panel.

use crate::support::mirror;

use std::os::fd::{AsFd, AsRawFd};

use mirror::Mirror;
use poise_buffer::{Fourcc, Modifier};
use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Rect, RenderingIntent, SDR_DISPLAY_GAMMA,
    YuvCoding, nits_to_pq,
};
use poise_render::gles::TargetFormat;
use poise_render::{DmabufDesc, DmabufPlane, KmsCapabilities, RenderGraph};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeKind};
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer as _};
use smithay::backend::renderer::Bind;
use smithay::utils::Transform;

const W: u32 = 2880;
const H: u32 = 1800;
const COLUMN: u32 = W / 8;
const WHITE: f32 = 496.0;
const GREYS: [u8; 8] = [0, 8, 24, 64, 118, 186, 230, 255];

/// Grey columns on an HDR10 output.
fn scene(gpu: &mut Mirror) -> RenderGraph {
    let row: Vec<u8> = (0..W)
        .flat_map(|x| {
            let v = GREYS[(x / COLUMN) as usize];
            [v, v, v, 255]
        })
        .collect();
    gpu.import_rgba(1, W, H, &row.repeat(H as usize))
        .expect("upload");
    let mut scene = SceneGraph::new();
    let surface = scene.surfaces.create_surface();
    let buffer = BufferHandle {
        id: 1,
        generation: 1,
        width: W,
        height: H,
        opaque: true,
    };
    scene.surfaces.commit_buffer(surface, Some(buffer), vec![]);
    scene
        .surfaces
        .set_color_description(surface, None, RenderingIntent::Perceptual);
    let screen = Rect::new(0.0, 0.0, W as f32, H as f32);
    scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
        screen,
    );
    RenderGraph::compile_for_output(
        &scene,
        screen,
        vec![screen],
        KmsCapabilities {
            direct_scanout_enabled: false,
            output_color: ColorDescription::hdr10_for_display(
                993.0,
                Some(497.0),
                0.000_2,
                ColorPrimaries::DISPLAY_P3,
                WHITE,
            ),
            ..KmsCapabilities::default()
        },
        None,
    )
}

/// The mean code of each grey column, 0 to 1023, after checking that its pixels are grey.
fn columns(buffer: &GbmBuffer) -> [f32; 8] {
    buffer
        .map(0, 0, W, H, |map| {
            let (stride, bytes) = (map.stride() as usize, map.buffer());
            std::array::from_fn(|n| {
                let (mut sum, mut count) = (0.0, 0.0);
                for y in (0..H as usize).step_by(97) {
                    for x in 16..COLUMN as usize - 16 {
                        let at = y * stride + (n * COLUMN as usize + x) * 4;
                        let v = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
                        let rgb = [v >> 20 & 1023, v >> 10 & 1023, v & 1023];
                        let spread = rgb.iter().max().unwrap() - rgb.iter().min().unwrap();
                        assert!(spread <= 4, "{rgb:?}");
                        sum += rgb[1] as f32;
                        count += 1.0;
                    }
                }
                sum / count
            })
        })
        .expect("mapped")
}

fn check(got: [f32; 8], what: &str) {
    let want =
        GREYS.map(|v| 1023.0 * nits_to_pq((f32::from(v) / 255.0).powf(SDR_DISPLAY_GAMMA) * WHITE));
    eprintln!("{what}: {got:.0?} for {want:.0?}");
    for (g, w) in got.into_iter().zip(want) {
        assert!((g - w).abs() < 5.0, "{what}: {got:?} for {want:?}");
    }
}

/// Draws the picture with `draw` into a buffer of every layout and checks what is in it.
fn check_every_layout(name: &str, draw: impl Fn(&mut Mirror, &RenderGraph, &GbmBuffer)) {
    let (mut gpu, node) = Mirror::new_on_the_gpu().expect("a GPU");
    gpu.set_scene_format(TargetFormat::Srgb8A8);
    let layouts = gpu.vulkan().dmabuf_formats().to_vec();
    let graph = scene(&mut gpu);
    let gbm = GbmDevice::new(node).expect("GBM");
    let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
    let mut seen = 0;
    for f in layouts
        .iter()
        .filter(|f| f.target && Fourcc::try_from(f.fourcc) == Ok(Fourcc::Xrgb2101010))
    {
        let modifier = Modifier::from(f.modifier);
        let Ok(buffer) = allocator.create_buffer(W, H, Fourcc::Xrgb2101010, &[modifier]) else {
            eprintln!("{modifier:?}: GBM has none");
            continue;
        };
        draw(&mut gpu, &graph, &buffer);
        check(columns(&buffer), &format!("{name} {modifier:?}"));
        seen += 1;
    }
    assert!(seen > 0, "no layout was tried");
}

#[test]
#[ignore = "draws on the GPU"]
fn gles_leaves_a_pq_picture_in_a_ten_bit_screen_buffer() {
    check_every_layout("GLES", |gpu, graph, buffer| {
        let mut dmabuf = buffer.export().expect("a dmabuf");
        let gles = &mut **gpu;
        let mut target = gles.renderer.bind(&mut dmabuf).expect("bind");
        let (_, done) = gles
            .backend
            .render_output_frame_with_options(
                &mut gles.renderer,
                &mut target,
                graph,
                &gles.textures,
                (W as i32, H as i32).into(),
                1.0,
                Transform::Normal,
                LinearRgba::BLACK,
                None,
                0,
                true,
            )
            .expect("drawn");
        drop(target);
        let _ = done.wait();
    });
}

#[test]
#[ignore = "draws on the GPU"]
fn vulkan_leaves_a_pq_picture_in_a_ten_bit_screen_buffer() {
    check_every_layout("Vulkan", |gpu, graph, buffer| {
        let dmabuf = buffer.export().expect("a dmabuf");
        let format = dmabuf.format();
        let desc = DmabufDesc {
            width: W,
            height: H,
            fourcc: format.code as u32,
            modifier: format.modifier.into(),
            planes: dmabuf
                .handles()
                .zip(dmabuf.offsets().zip(dmabuf.strides()))
                .map(|(fd, (offset, stride))| DmabufPlane { fd, offset, stride })
                .collect(),
            y_inverted: false,
            coding: YuvCoding::default(),
        };
        let (_, fence) = gpu
            .vulkan()
            .render_to_dmabuf(graph, &desc, 0, Vec::new())
            .expect("drawn");
        if let Some(fence) = fence {
            let mut poll = libc::pollfd {
                fd: fence.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            assert_eq!(unsafe { libc::poll(&raw mut poll, 1, 10_000) }, 1);
        }
    });
}
