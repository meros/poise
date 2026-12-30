//! What the backend keeps and lets go of.

use poise_buffer::{Format, Fourcc, Modifier, dmabuf};
use poise_math::Rect;
use poise_scene::SceneGraph;

use super::*;
use crate::vulkan::pyramids::disjoint;

#[test]
fn damage_is_joined_where_it_overlaps_and_cut_to_the_buffer() {
    let size = (100, 50);
    assert_eq!(
        disjoint(&[(90, 40, 50, u32::MAX)], size),
        [(90, 40, 10, 10)]
    );
    assert_eq!(disjoint(&[(100, 0, 5, 5), (0, 0, 0, 5)], size), []);
    assert_eq!(
        disjoint(&[(0, 0, 10, 10), (10, 0, 10, 10)], size),
        [(0, 0, 10, 10), (10, 0, 10, 10)]
    );
    // The last joins the first two.
    assert_eq!(
        disjoint(&[(0, 0, 10, 10), (20, 0, 10, 10), (5, 5, 20, 2)], size),
        [(0, 0, 30, 10)]
    );
}

#[test]
fn unit_half_rounds_to_the_nearest_half_float() {
    for (v, bits) in [
        (0.0, 0),
        (1.0, 0x3c00),
        (0.5, 0x3800),
        (0.333_251_95, 0x3555),
        (1.0 / 16384.0, 0x0400),
        (1.0 / 16_777_216.0, 1),
        // Carries into the next exponent.
        (0.999_999, 0x3c00),
    ] {
        assert_eq!(unit_half(v), bits, "{v}");
    }
}

/// The process may stand still between making a target ready and drawing into it.
#[test]
fn a_frame_never_frees_the_target_it_draws_into() {
    let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Software).unwrap();
    let t0 = Instant::now();
    let much_later = t0 + POOL_RELEASE_AFTER * 2;
    let output = Rect::new(0.0, 0.0, 64.0, 64.0);
    let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);

    vk.set_fixed_time(Some(t0));
    let [drawn, idle] = [false, true].map(|capture| MemoryKey {
        capture,
        format: vk::Format::R8G8B8A8_UNORM,
    });
    for key in [idle, drawn] {
        vk.ensure_memory(key, (64, 64), Read::Back).unwrap();
    }
    vk.set_fixed_time(Some(much_later));
    let look = vk.screen_look();
    let target = Target::Memory(drawn, Read::Back);
    vk.render_frame(&graph, &target, 255.0, Redraw::All, Vec::new(), look)
        .unwrap();
    let left: Vec<_> = vk.res_mut().memory.keys().copied().collect();
    assert_eq!(left, [drawn]);

    // The same for the screens' buffers.
    let [drawn, idle] = [0, 4096].map(|offset| {
        let plane = dmabuf::Plane {
            fd: std::fs::File::open("/dev/null").unwrap().into(),
            offset,
            stride: 256,
        };
        let format = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        };
        let flags = dmabuf::DmabufFlags::empty();
        let buffer = Dmabuf::new(vec![plane], (64, 64), format, flags, None).unwrap();
        let format = vk::Format::R8G8B8A8_UNORM;
        let image = vk.dev.create_image(64, 64, format, ImageKind::Target);
        let screen = ScreenBuffer {
            image: image.unwrap(),
            used: t0,
        };
        let key = buffer.weak();
        vk.res_mut().screens.insert(key.clone(), screen);
        key
    });
    let pool = vk.res_mut().pools[0].key;
    let target = Target::Screen(&drawn);
    vk.release_idle(Some((pool, &target)), much_later, RELEASE_AFTER);
    assert!(vk.res_mut().screens.contains_key(&drawn));
    assert!(!vk.res_mut().screens.contains_key(&idle));
}
