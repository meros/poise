#![cfg(feature = "gles")]
//! The GL state cache (`gles/state_cache.rs`) skips only calls that change nothing: frames drawn
//! with it are the same, pixel for pixel, as frames drawn without it. Each test draws one
//! sequence of frames twice, on two renderers, one with the cache and one without. The sequence
//! has windows with rounded corners and shadows, blur, solid rectangles and changing opacity,
//! so uniforms repeat between draws and frames, and change too. It runs on llvmpipe, and on the
//! first GPU render node when there is one (the laptop's iris; a sandbox without /dev/dri skips
//! that part and says so). A debug build also checks the cache against `glGet` after every frame.

use poise_math::{LinearRgba, Rect, Squircle, Srgba};
use poise_render::gles::OffscreenGlesRenderer;
use poise_render::{KmsCapabilities, RenderGraph, RgbaFrame};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_wm::WindowBlur;

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 640.0,
    h: 400.0,
};

fn buffer(id: u64, w: u32, h: u32, opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width: w,
        height: h,
        opaque,
        generation: 1,
    }
}

/// A gradient, so a wrong source rectangle or colour transform shows.
fn pixels(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            v.extend_from_slice(&[
                (x * 255 / w.max(1)) as u8 ^ seed,
                (y * 255 / h.max(1)) as u8,
                seed.wrapping_mul(37),
                if seed % 2 == 0 { 255 } else { 200 },
            ]);
        }
    }
    v
}

struct Desk {
    scene: SceneGraph,
    windows: Vec<SceneNodeId>,
    solid: SceneNodeId,
}

fn desk(gpu: &mut OffscreenGlesRenderer) -> Desk {
    let mut scene = SceneGraph::new();
    let wall = scene.surfaces.create_surface();
    gpu.import_rgba(1, 640, 400, &pixels(640, 400, 4))
        .expect("upload");
    scene
        .surfaces
        .commit_buffer(wall, Some(buffer(1, 640, 400, true)), vec![]);
    let node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wall,
            namespace: "wallpaper".into(),
        },
        OUTPUT,
    );
    scene.get_mut(node).unwrap().z_index = -500;

    let mut windows = Vec::new();
    for i in 0..5u32 {
        let id = 10 + u64::from(i);
        let rect = Rect::new(
            20.0 + i as f32 * 115.0,
            40.0 + (i % 2) as f32 * 60.0,
            140.0,
            220.0,
        );
        let (w, h) = (rect.w as u32, rect.h as u32);
        let opaque = i % 2 == 0;
        gpu.import_rgba(id, w, h, &pixels(w, h, i as u8 + 1))
            .expect("upload");
        let surface = scene.surfaces.create_surface();
        scene
            .surfaces
            .commit_buffer(surface, Some(buffer(id, w, h, opaque)), vec![]);
        let shadow = scene.add_node(
            scene.root,
            SceneNodeKind::WindowShadow {
                color: Srgba::new(0.0, 0.0, 0.0, 0.5),
                blur_radius: 12.0 + i as f32,
                offset: [0.0, 4.0],
            },
            rect,
        );
        scene.get_mut(shadow).unwrap().z_index = 8 + 3 * i as i32;
        if !opaque {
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
            scene.get_mut(blur).unwrap().z_index = 9 + 3 * i as i32;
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
        n.z_index = 10 + 3 * i as i32;
        n.clip = Some(Squircle {
            radius: 8.0 + 2.0 * i as f32,
            exponent: 2.0 + 0.5 * i as f32,
        });
        windows.push(node);
    }
    let solid = scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.2, 0.4, 0.8, 0.6),
        },
        Rect::new(200.0, 300.0, 240.0, 60.0),
    );
    scene.get_mut(solid).unwrap().z_index = 100;
    Desk {
        scene,
        windows,
        solid,
    }
}

/// Frame `step` of the sequence: opacities and one window's place change, and back again, so
/// some frames repeat every uniform of the frame before and others change a few.
fn step(desk: &mut Desk, step: usize) {
    for (i, &w) in desk.windows.iter().enumerate() {
        let n = desk.scene.get_mut(w).unwrap();
        n.opacity = if (step + i) % 3 == 0 { 1.0 } else { 0.7 };
    }
    let moving = desk.windows[2];
    let n = desk.scene.get_mut(moving).unwrap();
    n.local_rect.x = 250.0 + (step % 4) as f32 * 10.0;
    let solid = desk.scene.get_mut(desk.solid).unwrap();
    solid.opacity = if step % 2 == 0 { 1.0 } else { 0.5 };
}

fn graph(scene: &SceneGraph) -> RenderGraph {
    RenderGraph::compile_for_output(
        scene,
        OUTPUT,
        vec![OUTPUT],
        KmsCapabilities::default(),
        None,
    )
}

/// The frames of the sequence, drawn on `gpu` with the cache on or off.
fn frames(mut gpu: OffscreenGlesRenderer, cached: bool) -> (Vec<RgbaFrame>, u64) {
    gpu.backend_mut().set_gl_state_cache(cached);
    let mut desk = desk(&mut gpu);
    let textures = std::mem::take(&mut gpu.textures);
    let mut out = Vec::new();
    for s in 0..12 {
        step(&mut desk, s);
        // Age 0: every frame is drawn in full, so frames compare as whole pictures.
        let (_, frame) = gpu
            .render_rgba_with_age(&graph(&desk.scene), &textures, 0)
            .expect("render");
        out.push(frame);
    }
    let skipped = gpu.backend().gl_calls_skipped();
    gpu.textures = textures;
    (out, skipped)
}

fn same_frames(make: impl Fn() -> OffscreenGlesRenderer, device: &str) {
    let (with, skipped) = frames(make(), true);
    let (without, skipped_off) = frames(make(), false);
    assert_eq!(skipped_off, 0, "{device}: the cache was off");
    assert!(
        skipped > 100,
        "{device}: the cache must skip calls in this sequence, skipped {skipped}"
    );
    for (i, (a, b)) in with.iter().zip(&without).enumerate() {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let differ = a
            .data
            .chunks_exact(4)
            .zip(b.data.chunks_exact(4))
            .filter(|(p, q)| p != q)
            .count();
        assert_eq!(
            differ, 0,
            "{device}: frame {i} with the GL state cache differs from frame {i} without it in {differ} pixels"
        );
    }
}

#[test]
fn cached_frames_are_the_uncached_frames_on_llvmpipe() {
    same_frames(
        || OffscreenGlesRenderer::new_software_sized(640, 400).expect("llvmpipe EGL init"),
        "llvmpipe",
    );
}

#[test]
fn cached_frames_are_the_uncached_frames_on_the_render_node() {
    let Some(node) = first_render_node() else {
        eprintln!("no /dev/dri render node here: the render-node half of this test did not run");
        return;
    };
    // The dev shell points EGL at its own pinned Mesa for llvmpipe. On the render node that
    // Mesa's EGL would load the system's newer driver, and EGL set-up crashes on the mismatch.
    // A Poise session uses the system's Mesa, so the test does too.
    let system = std::path::Path::new("/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json");
    if system.exists() {
        // SAFETY: nextest runs this test alone in its process, before any EGL call reads it.
        unsafe { std::env::set_var("__EGL_VENDOR_LIBRARY_FILENAMES", system) };
    }
    same_frames(|| render_node(&node), "the GPU render node");
}

fn first_render_node() -> Option<std::path::PathBuf> {
    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

/// A GLES renderer on `node` through GBM, as the DRM backend makes it.
fn render_node(node: &std::path::Path) -> OffscreenGlesRenderer {
    use smithay::backend::allocator::gbm::GbmDevice;
    use smithay::backend::drm::DrmDeviceFd;
    use smithay::backend::egl::EGLDisplay;
    use smithay::utils::DeviceFd;
    use std::os::fd::OwnedFd;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .expect("open the render node");
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd).expect("GBM");
    // SAFETY: `gbm` is a valid GBM device; the display keeps its own clone of it.
    let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL on GBM");
    OffscreenGlesRenderer::from_egl_display_sized(display, 640, 400).expect("GLES")
}
