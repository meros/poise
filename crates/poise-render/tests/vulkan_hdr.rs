#![cfg(feature = "vulkan")]
//! Hermetic Vulkan 1.3 linear-`F16` / HDR10 integration tests running on Mesa Lavapipe.
//!
//! Verifies:
//! - Linear `RGBA16F` Oklch halos & $C^2$ squircle window clipping.
//! - Liquid Glass Dual-Kawase frosted blur, refraction, specular highlight, and v2 feathering.
//! - HDR10 (BT.2020 + ST 2084 PQ) reference-white anchoring (203 nits), 1000-nit peak preservation,
//!   and 10-bit `A2B10G10R10` scanout packing.
//! - Mixed HDR10 + Windows-scRGB + SDR composition with ITU-R BT.2408 Hermite tone-mapping.
//! - Direct Scanout demotion on color-space mismatch and promotion on HDR10 match.
//! - `Plane4Renderer` runtime selection (`Vulkan` & `Gles`).

use poise_math::{
    ColorDescription, LinearRgba, Oklch, Rect, RenderingIntent, Squircle, nits_to_pq,
};
use poise_render::{
    ActiveRendererKind, KmsCapabilities, Plane4Renderer, PrimaryPlanePlan, RenderGraph,
    RendererPreference, RgbaFrame, ScanoutDemotionReason, VulkanRenderBackend,
};
use poise_scene::{BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState};
use poise_wm::LayerEffects;

fn make_solid_rgba(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        buf.extend_from_slice(&rgba);
    }
    buf
}

fn make_solid_f32(width: u32, height: u32, rgba: [f32; 4]) -> Vec<f32> {
    let mut buf = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        buf.extend_from_slice(&rgba);
    }
    buf
}

fn make_checkerboard_rgba(width: u32, height: u32, tile: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let dark = ((x / tile) + (y / tile)) % 2 == 0;
            let idx = ((y * width + x) * 4) as usize;
            if dark {
                buf[idx] = 28;
                buf[idx + 1] = 36;
                buf[idx + 2] = 68;
                buf[idx + 3] = 255;
            } else {
                buf[idx] = 242;
                buf[idx + 1] = 196;
                buf[idx + 2] = 96;
                buf[idx + 3] = 255;
            }
        }
    }
    buf
}

fn region_luma_variance(img: &RgbaFrame, x0: u32, y0: u32, x1: u32, y1: u32) -> f32 {
    let mut vals = Vec::new();
    for y in y0..y1 {
        for x in x0..x1 {
            vals.push(img.luma(x, y));
        }
    }
    let mean = vals.iter().sum::<f32>() / (vals.len().max(1) as f32);
    vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / (vals.len().max(1) as f32)
}

#[test]
fn lavapipe_vulkan_f16_oklch_halos_and_squircle_clipping() {
    let width = 320u32;
    let height = 200u32;
    let output = Rect::new(0.0, 0.0, width as f32, height as f32);

    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");
    assert!(vk.capabilities().supports_f16_target);

    let client_rgba = make_solid_rgba(232, 112, [40, 210, 175, 255]);
    vk.import_rgba8(7, 232, 112, &client_rgba, true)
        .expect("upload client texture");

    let mut scene = SceneGraph::new();
    // Oklch focused window border (vivid sky blue)
    let border_color = Oklch::new(0.74, 0.14, 235.0, 1.0).to_linear_rgba();
    let border_node = scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect {
            color: border_color,
        },
        Rect::new(40.0, 40.0, 240.0, 120.0),
    );
    {
        let bn = scene.get_mut(border_node).unwrap();
        bn.z_index = 10;
        bn.clip = Some(Squircle::smooth(24.0));
    }

    // Inset client surface with C^2 squircle clip
    let surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        surf,
        Some(BufferHandle {
            id: 7,
            width: 232,
            height: 112,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    let surf_node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(44.0, 44.0, 232.0, 112.0),
    );
    {
        let sn = scene.get_mut(surf_node).unwrap();
        sn.z_index = 11;
        sn.clip = Some(Squircle::smooth(20.0));
    }

    // Emerald Oklch HaloOutline around the window
    let halo_color = Oklch::new(0.78, 0.16, 150.0, 1.0).to_linear_rgba();
    let halo_node = scene.add_node(
        scene.root,
        SceneNodeKind::HaloOutline {
            color: halo_color,
            thickness: 3.0,
            rim_highlight: 0.15,
            heavy: None,
        },
        Rect::new(34.0, 34.0, 252.0, 132.0),
    );
    {
        let hn = scene.get_mut(halo_node).unwrap();
        hn.z_index = 12;
        hn.clip = Some(Squircle::smooth(26.0));
    }

    let graph = RenderGraph::compile(&scene, output, vec![output]);
    let (stats, img) = vk.render_rgba(&graph).expect("Vulkan render_rgba");
    assert_eq!(stats.renderer_kind, ActiveRendererKind::Vulkan);
    assert!(!stats.hdr_active);

    // Top-left clipped corner outside the r=26 halo & r=24 border stays dark slate background.
    let corner = img.pixel(35, 35);
    assert!(
        corner[0] < 45 && corner[1] < 55 && corner[2] < 65,
        "expected clipped dark corner, got {corner:?}"
    );

    // Top Oklch emerald halo ring (160, 35) has vivid green dominance.
    let halo_px = img.pixel(160, 35);
    assert!(
        halo_px[1] > 180 && halo_px[1] > halo_px[0] + 50,
        "expected emerald Oklch halo, got {halo_px:?}"
    );

    // Top Oklch sky-blue border (160, 41) has blue dominance.
    let border_px = img.pixel(160, 41);
    assert!(
        border_px[2] > 180 && border_px[2] > border_px[0] + 40,
        "expected sky-blue Oklch border, got {border_px:?}"
    );

    // Window interior (160, 100) renders teal client surface.
    let center_px = img.pixel(160, 100);
    assert!(
        center_px[1] > 195 && center_px[2] > 160 && center_px[0] < 65,
        "expected teal client interior, got {center_px:?}"
    );
}

#[test]
fn lavapipe_vulkan_liquid_glass_frost_refraction_and_v2_feather() {
    let width = 320u32;
    let height = 200u32;
    let output = Rect::new(0.0, 0.0, width as f32, height as f32);

    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");
    let checker = make_checkerboard_rgba(width, height, 8);
    vk.import_rgba8(1, width, height, &checker, true)
        .expect("upload checkerboard");

    let mut scene = SceneGraph::new();
    let bg_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        bg_surf,
        Some(BufferHandle {
            id: 1,
            width,
            height,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    let bg_node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: bg_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        output,
    );
    scene.get_mut(bg_node).unwrap().z_index = 10;

    let bare_graph = RenderGraph::compile(&scene, output, vec![output]);
    let (_, bare_img) = vk.render_rgba(&bare_graph).expect("render bare backdrop");
    let bare_var = region_luma_variance(&bare_img, 120, 80, 200, 120);
    assert!(
        bare_var > 0.05,
        "expected high checkerboard variance: {bare_var}"
    );

    let mut fx = LayerEffects::default();
    fx.apply_directives(
        "liquid_glass enable; liquid_glass_surface convex_squircle; liquid_glass_refraction 1.50; \
         liquid_glass_frost 0.75; liquid_glass_frost_radius 18.0; liquid_glass_bezel 18.0; \
         liquid_glass_thickness 54.0; liquid_glass_specular 0.30; liquid_glass_shine 550; \
         liquid_glass_fill_color #32302f; liquid_glass_fill_alpha 0.30",
    )
    .expect("valid glass directives");
    scene.layer_effects.insert("posture-bar".to_string(), fx);

    // The client's own buffer, which shows nothing: only its glass is under test.
    vk.import_rgba8(2, 240, 120, &[0u8; 240 * 120 * 4], false)
        .expect("upload clear buffer");
    let glass_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        glass_surf,
        Some(BufferHandle {
            id: 2,
            width: 240,
            height: 120,
            opaque: false,
            generation: 1,
        }),
        vec![],
    );
    scene
        .surfaces
        .set_layer_namespace(glass_surf, Some("posture-bar".to_string()));
    scene.surfaces.set_effect_shape(
        glass_surf,
        SurfaceEffectShapeState::Explicit(vec![EffectShape {
            rect: Rect::new(0.0, 0.0, 240.0, 120.0),
            radii: [24.0; 4],
            feather: 0.0,
        }]),
    );
    let layer_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: glass_surf,
            namespace: "posture-bar".to_string(),
        },
        Rect::new(40.0, 40.0, 240.0, 120.0),
    );
    scene.get_mut(layer_node).unwrap().z_index = 600;

    let glass_graph = RenderGraph::compile(&scene, output, vec![output]);
    let (stats, glass_img) = vk
        .render_rgba(&glass_graph)
        .expect("render vulkan liquid glass");
    assert_eq!(stats.liquid_glass_passes, 1);

    // Outside shape & outside rounded corner remain identical to bare backdrop.
    assert_eq!(glass_img.pixel(10, 10), bare_img.pixel(10, 10));
    assert_eq!(glass_img.pixel(42, 42), bare_img.pixel(42, 42));

    // Dual-Kawase frost strongly smooths interior variance.
    let center_var = region_luma_variance(&glass_img, 120, 80, 200, 120);
    assert!(
        center_var < bare_var * 0.30,
        "Dual-Kawase frost must smooth variance on Vulkan: bare={bare_var:.4}, glass={center_var:.4}"
    );

    // v2 feathering softens boundary smoothly.
    scene.surfaces.set_effect_shape(
        glass_surf,
        SurfaceEffectShapeState::Explicit(vec![EffectShape {
            rect: Rect::new(0.0, 0.0, 240.0, 120.0),
            radii: [24.0; 4],
            feather: 28.0,
        }]),
    );
    let feather_graph = RenderGraph::compile(&scene, output, vec![output]);
    let (_, feather_img) = vk
        .render_rgba(&feather_graph)
        .expect("render feathered glass");
    let edge_diff: f32 = (120..200)
        .map(|x| (feather_img.luma(x, 42) - bare_img.luma(x, 42)).abs())
        .sum::<f32>()
        / 80.0;
    let hard_edge_diff: f32 = (120..200)
        .map(|x| (glass_img.luma(x, 42) - bare_img.luma(x, 42)).abs())
        .sum::<f32>()
        / 80.0;
    assert!(
        edge_diff < hard_edge_diff * 0.55,
        "v2 feather should soften outline: feathered={edge_diff:.3}, hard={hard_edge_diff:.3}"
    );
}

#[test]
fn lavapipe_vulkan_hdr10_bt2020_pq_scanout_and_oklch_preservation() {
    let width = 256u32;
    let height = 128u32;
    let output = Rect::new(0.0, 0.0, width as f32, height as f32);
    let hdr10_out = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);

    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");

    // Left half: SDR sRGB white surface (must anchor at 203 nits in PQ ~0.5807).
    let sdr_white = make_solid_rgba(128, 128, [255, 255, 255, 255]);
    vk.import_rgba8(10, 128, 128, &sdr_white, true)
        .expect("upload sdr white");

    // Right half: HDR10 BT.2020 PQ 1000-nit highlight surface (PQ ~0.7518).
    let pq_1000 = nits_to_pq(1000.0);
    let hdr_peak = make_solid_f32(128, 128, [pq_1000, pq_1000, pq_1000, 1.0]);
    vk.import_rgba32f(11, 128, 128, &hdr_peak, true)
        .expect("upload hdr10 peak");

    let mut scene = SceneGraph::new();

    let sdr_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        sdr_surf,
        Some(BufferHandle {
            id: 10,
            width: 128,
            height: 128,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: sdr_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(0.0, 0.0, 128.0, 128.0),
    );

    let hdr_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        hdr_surf,
        Some(BufferHandle {
            id: 11,
            width: 128,
            height: 128,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    scene.surfaces.set_color_description(
        hdr_surf,
        Some(hdr10_out.clone()),
        RenderingIntent::Perceptual,
    );
    scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: hdr_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(128.0, 0.0, 128.0, 128.0),
    );

    // Center Oklch accent pill rendered into BT.2020 linear working space.
    let accent = Oklch::new(0.76, 0.15, 25.0, 1.0).to_linear_rgba();
    let pill = scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect { color: accent },
        Rect::new(108.0, 44.0, 40.0, 40.0),
    );
    scene.get_mut(pill).unwrap().z_index = 20;

    let caps = KmsCapabilities {
        output_color: hdr10_out,
        ..KmsCapabilities::default()
    };
    let graph = RenderGraph::compile_for_output(&scene, output, vec![output], caps, None);
    let (stats, hdr_frame) = vk.render_hdr(&graph).expect("Vulkan HDR10 render");
    assert!(stats.hdr_active);
    assert_eq!(stats.renderer_kind, ActiveRendererKind::Vulkan);

    // Left (40, 64): SDR white anchored at 203 nits PQ (~0.5807).
    let left_px = hdr_frame.pixel(40, 64);
    let want_203 = nits_to_pq(203.0);
    for c in &left_px[..3] {
        assert!(
            (*c - want_203).abs() < 0.01,
            "SDR white must anchor at 203 nits PQ ({want_203:.4}), got {left_px:?}"
        );
    }

    // Right (210, 64): HDR10 1000-nit highlight preserved at PQ (~0.7518).
    let right_px = hdr_frame.pixel(210, 64);
    for c in &right_px[..3] {
        assert!(
            (*c - pq_1000).abs() < 0.01,
            "HDR10 1000-nit highlight must survive at PQ ({pq_1000:.4}), got {right_px:?}"
        );
    }

    // Center Oklch warm coral pill (128, 64): red > green > blue in BT.2020 PQ.
    let pill_px = hdr_frame.pixel(128, 64);
    assert!(
        pill_px[0] > pill_px[1] + 0.05 && pill_px[0] > pill_px[2] + 0.05,
        "Oklch coral hue should preserve R > G, B in BT.2020 PQ: {pill_px:?}"
    );

    // 10-bit A2B10G10R10 packing produces exact 10-bit PQ code words.
    let packed = hdr_frame.pack_abgr2101010();
    let left_word = packed[(64 * width + 40) as usize];
    let right_word = packed[(64 * width + 210) as usize];
    let left_r10 = left_word & 0x3FF;
    let right_r10 = right_word & 0x3FF;
    assert!(
        (585..=605).contains(&left_r10),
        "expected 203-nit 10-bit PQ code ~594, got {left_r10}"
    );
    assert!(
        (760..=780).contains(&right_r10),
        "expected 1000-nit 10-bit PQ code ~769, got {right_r10}"
    );
}

#[test]
fn lavapipe_vulkan_mixed_hdr10_and_scrgb_tonemapped_to_sdr() {
    let width = 256u32;
    let height = 128u32;
    let output = Rect::new(0.0, 0.0, width as f32, height as f32);

    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");

    // Left: Windows-scRGB reference white (203 nits == 2.5375 in scRGB where 1.0 == 80 nits).
    let scrgb_ref = make_solid_f32(128, 128, [2.5375, 2.5375, 2.5375, 1.0]);
    vk.import_rgba32f(20, 128, 128, &scrgb_ref, true)
        .expect("upload scrgb");

    // Right: HDR10 4000-nit peak PQ surface.
    let pq_4000 = nits_to_pq(4000.0);
    let hdr_4000 = make_solid_f32(128, 128, [pq_4000, pq_4000, pq_4000, 1.0]);
    vk.import_rgba32f(21, 128, 128, &hdr_4000, true)
        .expect("upload hdr4000");

    let mut scene = SceneGraph::new();
    let s1 = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        s1,
        Some(BufferHandle {
            id: 20,
            width: 128,
            height: 128,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    scene.surfaces.set_color_description(
        s1,
        Some(ColorDescription::windows_scrgb()),
        RenderingIntent::Perceptual,
    );
    scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: s1,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(0.0, 0.0, 128.0, 128.0),
    );

    let s2 = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        s2,
        Some(BufferHandle {
            id: 21,
            width: 128,
            height: 128,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    scene.surfaces.set_color_description(
        s2,
        Some(ColorDescription::hdr10_bt2020_pq(4000.0, 203.0)),
        RenderingIntent::Perceptual,
    );
    scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: s2,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(128.0, 0.0, 128.0, 128.0),
    );

    // Output is standard SDR sRGB -> BT.2408 Hermite tone-mapping compresses 4000-nit peak cleanly.
    let graph = RenderGraph::compile(&scene, output, vec![output]);
    let (_, frame) = vk.render_hdr(&graph).expect("render HDR->SDR tonemapped");

    let scrgb_px = frame.pixel(64, 64);
    let hdr_px = frame.pixel(192, 64);
    for c in &scrgb_px[..3] {
        assert!(
            c.is_finite() && *c > 0.3 && *c <= 1.01,
            "scrgb px: {scrgb_px:?}"
        );
    }
    for c in &hdr_px[..3] {
        assert!(
            c.is_finite() && *c > 0.90 && *c <= 1.01,
            "hdr4000 tonemapped px: {hdr_px:?}"
        );
    }
    assert!(
        hdr_px[0] > scrgb_px[0],
        "4000-nit highlight should remain brighter than 203-nit reference white after tone-mapping"
    );
}

#[test]
fn direct_scanout_demotes_on_color_space_mismatch_and_promotes_on_hdr10_match() {
    let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);

    let mut scene = SceneGraph::new();
    let surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        surf,
        Some(BufferHandle {
            id: 50,
            width: 1920,
            height: 1080,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    scene
        .surfaces
        .set_color_description(surf, Some(hdr10.clone()), RenderingIntent::Perceptual);
    scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: None,
            use_frozen_snapshot: false,
        },
        output,
    );

    // HDR10 surface on SDR output -> must demote so GPU tone-maps it!
    let sdr_graph = RenderGraph::compile(&scene, output, vec![output]);
    assert!(!sdr_graph.direct_scanout);
    assert_eq!(
        sdr_graph.kms_plan.primary,
        PrimaryPlanePlan::GpuComposite {
            reason: ScanoutDemotionReason::ColorSpaceMismatch
        }
    );

    // Same HDR10 surface on matching HDR10 output -> zero-copy Direct Scanout promotes!
    let hdr_caps = KmsCapabilities {
        output_color: hdr10,
        ..KmsCapabilities::default()
    };
    let hdr_graph = RenderGraph::compile_for_output(&scene, output, vec![output], hdr_caps, None);
    assert!(hdr_graph.direct_scanout);
}

#[test]
fn plane4_renderer_selection_supports_vulkan_and_gles() {
    let output = Rect::new(0.0, 0.0, 64.0, 64.0);
    let mut scene = SceneGraph::new();
    scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.2, 0.5, 0.8, 1.0),
        },
        output,
    );
    let graph = RenderGraph::compile(&scene, output, vec![output]);

    let (mut vk_renderer, vk_report) =
        Plane4Renderer::new(RendererPreference::Vulkan, true).expect("Vulkan software init");
    assert_eq!(vk_report.active, ActiveRendererKind::Vulkan);
    assert_eq!(vk_renderer.kind(), ActiveRendererKind::Vulkan);
    let (vk_stats, vk_img) = vk_renderer.render_rgba(&graph).expect("vk render");
    assert_eq!(vk_stats.renderer_kind, ActiveRendererKind::Vulkan);
    assert!(vk_img.pixel(32, 32)[2] > vk_img.pixel(32, 32)[0]);

    #[cfg(feature = "gles")]
    {
        let (mut gl_renderer, gl_report) =
            Plane4Renderer::new(RendererPreference::Gles, true).expect("GLES software init");
        assert_eq!(gl_report.active, ActiveRendererKind::Gles);
        assert_eq!(gl_renderer.kind(), ActiveRendererKind::Gles);
        let (gl_stats, gl_img) = gl_renderer.render_rgba(&graph).expect("gles render");
        assert_eq!(gl_stats.renderer_kind, ActiveRendererKind::Gles);
        assert!(gl_img.pixel(32, 32)[2] > gl_img.pixel(32, 32)[0]);
    }
}

#[test]
fn lavapipe_vulkan_crossfade_surface_overlap_and_edge_fill() {
    use poise_scene::CrossfadeParams;

    let width = 200u32;
    let height = 120u32;
    let output = Rect::new(0.0, 0.0, width as f32, height as f32);

    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");

    // Old buffer: 100x100 solid pure red (sRGB).
    let mut old_px = vec![0u8; 100 * 100 * 4];
    for p in old_px.chunks_exact_mut(4) {
        p.copy_from_slice(&[255, 0, 0, 255]);
    }
    vk.import_rgba8(30, 100, 100, &old_px, true)
        .expect("upload old");

    // New buffer: 140x100 solid pure blue (sRGB).
    let mut new_px = vec![0u8; 140 * 100 * 4];
    for p in new_px.chunks_exact_mut(4) {
        p.copy_from_slice(&[0, 0, 255, 255]);
    }
    vk.import_rgba8(31, 140, 100, &new_px, true)
        .expect("upload new");

    let mut scene = SceneGraph::new();
    let surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        surf,
        Some(BufferHandle {
            id: 31,
            width: 140,
            height: 100,
            opaque: true,
            generation: 2,
        }),
        vec![],
    );
    scene.add_node(
        scene.root,
        SceneNodeKind::CrossfadeSurface {
            surface: surf,
            window: None,
            params: Box::new(CrossfadeParams {
                old_buffer: BufferHandle {
                    id: 30,
                    width: 100,
                    height: 100,
                    opaque: true,
                    generation: 1,
                },
                old_src_rect: None,
                old_logical_size: (100.0, 100.0),
                blend: 0.5,
                edge_fill_color: Some(LinearRgba::new(0.0, 0.8, 0.0, 1.0)),
                edge_fill_alpha: 1.0,
            }),
        },
        Rect::new(10.0, 10.0, 180.0, 100.0),
    );

    let graph = RenderGraph::compile(&scene, output, vec![output]);
    let (stats, frame) = vk.render_rgba(&graph).expect("Vulkan crossfade render");
    assert_eq!(stats.renderer_kind, ActiveRendererKind::Vulkan);
    assert_eq!(stats.missing_textures, 0);

    // Overlap zone (local x=50 -> world x=60, y=60): 50/50 linear blend of red + blue -> both R and B strong.
    let overlap = frame.pixel(60, 60);
    assert!(
        overlap[0] > 150 && overlap[2] > 150 && overlap[1] < 20,
        "overlap should blend red and blue in linear light: {overlap:?}"
    );

    // Unpainted grow strip past both old (100) and new (140) -> local x=160 -> world x=170, y=60: green edge fill.
    let grow_fill = frame.pixel(170, 60);
    assert!(
        grow_fill[1] > 180 && grow_fill[0] < 20 && grow_fill[2] < 20,
        "grow overhang should show dominant green edge fill: {grow_fill:?}"
    );
}

/// Unrounded rects get exact box-filter coverage on Vulkan as on GLES: sharp on whole pixels, the
/// covered fraction in linear light on a fractional edge, and a sharp ring for an unrounded halo.
#[test]
fn lavapipe_vulkan_axis_aligned_rects_have_exact_pixel_coverage() {
    let output = Rect::new(0.0, 0.0, 128.0, 48.0);
    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");
    // Coverage, measured without the rounding of 8-bit scene targets.
    vk.set_scene_format(poise_render::TargetFormat::Rgba16F)
        .expect("pipelines");
    let mut scene = SceneGraph::new();
    let grey = LinearRgba::new(0.5, 0.5, 0.5, 1.0);
    scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.0, 0.0, 0.0, 1.0),
        },
        output,
    );
    for r in [
        Rect::new(10.0, 10.0, 20.0, 8.0),
        Rect::new(40.0, 4.0, 1.0, 30.0),
        Rect::new(50.5, 10.25, 10.0, 10.5),
    ] {
        let id = scene.add_node(scene.root, SceneNodeKind::SolidRect { color: grey }, r);
        scene.get_mut(id).unwrap().z_index = 1;
    }
    let ring = scene.add_node(
        scene.root,
        SceneNodeKind::HaloOutline {
            color: grey,
            thickness: 2.0,
            rim_highlight: 0.0,
            heavy: None,
        },
        Rect::new(70.0, 30.0, 12.0, 10.0),
    );
    scene.get_mut(ring).unwrap().z_index = 1;

    let graph = RenderGraph::compile(&scene, output, vec![output]);
    let (_, img) = vk.render_rgba(&graph).expect("Vulkan render_rgba");
    let lin = |x: u32, y: u32| {
        let c = f32::from(img.pixel(x, y)[0]) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let full = lin(20, 12);
    assert!(full > 0.4, "a covered pixel is lit: {full}");
    for (x, y, want) in [
        (9, 12, 0.0),
        (10, 12, 1.0),
        (29, 12, 1.0),
        (30, 12, 0.0),
        (20, 9, 0.0),
        (20, 10, 1.0),
        (20, 17, 1.0),
        (20, 18, 0.0),
        (39, 20, 0.0),
        (40, 20, 1.0),
        (41, 20, 0.0),
        (49, 15, 0.0),
        (50, 15, 0.5),
        (55, 15, 1.0),
        (60, 15, 0.5),
        (61, 15, 0.0),
        (55, 10, 0.75),
        (55, 20, 0.75),
        (50, 10, 0.375),
        // The ring: two pixels on each side, nothing inside or outside.
        (69, 35, 0.0),
        (70, 35, 1.0),
        (71, 35, 1.0),
        (72, 35, 0.0),
        (79, 35, 0.0),
        (80, 35, 1.0),
        (81, 35, 1.0),
        (82, 35, 0.0),
        (75, 30, 1.0),
        (75, 31, 1.0),
        (75, 32, 0.0),
    ] {
        let got = lin(x, y) / full;
        assert!(
            (got - want).abs() <= 0.02,
            "({x}, {y}): coverage {got}, want {want}"
        );
    }
}

/// A `clip_rect` cuts solids, text and a backdrop blur on Vulkan as on GLES, and the blur reads
/// only inside the clip.
#[test]
fn lavapipe_vulkan_clip_rect_cuts_and_bounds_blur_sampling() {
    let output = Rect::new(0.0, 0.0, 200.0, 100.0);
    let mut vk = VulkanRenderBackend::new_software().expect("Lavapipe Vulkan 1.3 init");
    let mut render = |clipped: bool| {
        let mut scene = SceneGraph::new();
        let root = scene.root;
        let solid = |scene: &mut SceneGraph, parent, color, r: Rect, z: i32| {
            let id = scene.add_node(parent, SceneNodeKind::SolidRect { color }, r);
            scene.get_mut(id).unwrap().z_index = z;
        };
        solid(
            &mut scene,
            root,
            LinearRgba::new(0.0, 0.0, 0.0, 1.0),
            output,
            -10,
        );
        solid(
            &mut scene,
            root,
            LinearRgba::new(1.0, 1.0, 1.0, 1.0),
            Rect::new(100.0, 0.0, 10.0, 100.0),
            -5,
        );
        let group = scene.add_node(
            root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            output,
        );
        if clipped {
            scene.get_mut(group).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 100.0, 100.0));
        }
        solid(
            &mut scene,
            group,
            LinearRgba::new(1.0, 0.0, 0.0, 1.0),
            Rect::new(20.0, 10.0, 120.0, 10.0),
            1,
        );
        let text = scene.add_node(
            group,
            SceneNodeKind::TextLabel {
                text: "WWWWWWWWWWWW".into(),
                color: LinearRgba::new(0.0, 1.0, 0.0, 1.0),
                font_size: 16.0,
                font: poise_scene::TextFont::default(),
                names: None,
            },
            Rect::new(60.0, 28.0, 120.0, 24.0),
        );
        scene.get_mut(text).unwrap().z_index = 1;
        let glass_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            glass_surf,
            Some(BufferHandle {
                id: 70,
                generation: 1,
                width: 30,
                height: 30,
                opaque: false,
            }),
            vec![],
        );
        let blur = scene.add_node(
            group,
            SceneNodeKind::BackdropBlur {
                surface: glass_surf,
                blur: poise_types::WindowBlur {
                    enabled: true,
                    noise: 0.0,
                    brightness: 1.0,
                    contrast: 1.0,
                    saturation: 1.0,
                    ..Default::default()
                },
                xray: false,
            },
            Rect::new(70.0, 60.0, 30.0, 30.0),
        );
        scene.get_mut(blur).unwrap().z_index = 2;
        let graph = RenderGraph::compile(&scene, output, vec![output]);
        vk.render_rgba(&graph).expect("Vulkan render_rgba").1
    };
    let img = render(true);
    let open = render(false);

    assert!(
        img.pixel(99, 15)[0] > 200 && img.pixel(99, 15)[2] < 20,
        "{:?}",
        img.pixel(99, 15)
    );
    assert_eq!(img.pixel(120, 15)[..3], [0, 0, 0]);
    assert!(open.pixel(120, 15)[0] > 200, "unclipped the solid goes on");
    let ink = |img: &RgbaFrame, x0: u32, x1: u32| {
        (x0..x1)
            .flat_map(|x| (28..52).map(move |y| (x, y)))
            .map(|(x, y)| img.pixel(x, y)[1])
            .max()
            .unwrap()
    };
    assert!(ink(&img, 60, 100) > 100, "text inside the clip is drawn");
    assert_eq!(ink(&img, 111, 180), 0, "text outside the clip is not");
    assert!(ink(&open, 111, 180) > 100, "unclipped the text goes on");
    let glow = |img: &RgbaFrame| img.pixel(97, 75)[0];
    assert!(
        glow(&open) > 20,
        "unclipped the blur pulls in the stripe: {}",
        glow(&open)
    );
    assert!(
        glow(&img) < 8,
        "clipped the blur reads only black: {}",
        glow(&img)
    );
}
