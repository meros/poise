#![cfg(feature = "gles")]
//! The wallpaper is uploaded only as large as the largest output's aspect-fill samples it
//! (`wallpaper_upload_size`). This checks, on a GPU render node, that the picture drawn from
//! the smaller upload matches the picture drawn from the full-size one within a small limit,
//! on the owner's two outputs, and that a larger output loads it again. Run as `gpu_reuse.rs`
//! says.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use poise_math::Rect;
use poise_render::RenderGraph;
use poise_render::gles::OffscreenGlesRenderer;
use poise_render::png::RgbaFrame;
use poise_scene::SceneGraph;
use poise_wm::wallpaper::Wallpaper;

const EDP: (u32, u32) = (2880, 1800);
const DP: (u32, u32) = (3840, 2160);
/// A camera-sized picture, larger than either output needs.
const PICTURE: (u32, u32) = (6240, 4160);

fn render_node(width: u32, height: u32) -> OffscreenGlesRenderer {
    use smithay::backend::allocator::gbm::GbmDevice;
    use smithay::backend::drm::DrmDeviceFd;
    use smithay::backend::egl::EGLDisplay;
    use smithay::utils::DeviceFd;
    use std::os::fd::OwnedFd;

    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .expect("/dev/dri")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(nodes.first().expect("a render node"))
        .expect("open the render node");
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd).expect("GBM");
    // SAFETY: `gbm` is a valid GBM device; the display keeps its own clone of it.
    let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL on GBM");
    OffscreenGlesRenderer::from_egl_display_sized(display, width, height).expect("GLES")
}

/// Like a photograph: smooth sky-like gradients, soft waves of a few periods, and soft-edged
/// shapes. Nothing finer than a few source pixels, as in a picture taken through a lens.
fn write_picture(path: &Path) {
    let (w, h) = PICTURE;
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let wave = (u * 37.0 + (v * 11.0).sin() * 2.0).sin() * 0.5 + 0.5;
        let ripple = ((u * 211.0).sin() * (v * 173.0).sin()) * 0.5 + 0.5;
        let dx = u - 0.62;
        let dy = v - 0.41;
        let sun = (1.0 - ((dx * dx + dy * dy).sqrt() * 9.0)).clamp(0.0, 1.0);
        let r = 20.0 + 120.0 * v + 60.0 * wave + 50.0 * sun;
        let g = 40.0 + 90.0 * (1.0 - v) + 40.0 * ripple + 40.0 * sun;
        let b = 90.0 + 120.0 * (1.0 - v) * wave + 20.0 * ripple;
        image::Rgb([r.min(255.0) as u8, g.min(255.0) as u8, b.min(255.0) as u8])
    });
    img.save(path).expect("write the test picture");
}

fn draw(
    gpu: &mut OffscreenGlesRenderer,
    wallpaper: &Wallpaper,
    out: (u32, u32),
    outputs: &[(u32, u32)],
) -> RgbaFrame {
    gpu.backend
        .ensure_wallpaper(&mut gpu.renderer, Some(wallpaper), outputs.iter().copied());
    let rect = Rect::new(0.0, 0.0, out.0 as f32, out.1 as f32);
    let graph = RenderGraph::compile(&SceneGraph::new(), rect, vec![rect]);
    gpu.render_rgba_with_age(&graph, &HashMap::new(), 0)
        .expect("render")
        .1
}

/// Mean, 99.9th percentile and largest per-channel difference.
fn compare(a: &RgbaFrame, b: &RgbaFrame) -> (f64, u8, u8) {
    let mut diffs: Vec<u8> = a
        .data
        .chunks_exact(4)
        .zip(b.data.chunks_exact(4))
        .flat_map(|(p, q)| (0..3).map(move |c| p[c].abs_diff(q[c])))
        .collect();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    diffs.sort_unstable();
    let p999 = diffs[diffs.len() * 999 / 1000];
    (mean, p999, *diffs.last().unwrap_or(&0))
}

#[test]
#[ignore = "needs a GPU render node"]
fn a_wallpaper_sized_for_its_outputs_draws_as_the_full_picture_does() {
    let dir = std::env::var_os("WALLPAPER_OUT").map_or_else(std::env::temp_dir, PathBuf::from);
    let path = dir.join("poise-wallpaper-size-test.png");
    write_picture(&path);
    let wallpaper = Wallpaper::Image(path.clone());
    let session = [EDP, DP];

    for (name, out) in [("eDP 2880x1800", EDP), ("DP 3840x2160", DP)] {
        // Today: the picture at its own size.
        let mut full = render_node(out.0, out.1);
        let started = Instant::now();
        let want = draw(&mut full, &wallpaper, out, &[]);
        let full_ms = started.elapsed().as_millis();
        let full_bytes = full.backend.gpu_memory().wallpaper;

        let mut sized = render_node(out.0, out.1);
        let started = Instant::now();
        let got = draw(&mut sized, &wallpaper, out, &session);
        let sized_ms = started.elapsed().as_millis();
        let sized_bytes = sized.backend.gpu_memory().wallpaper;

        let (mean, p999, max) = compare(&want, &got);
        println!(
            "{name}: wallpaper {:.1} -> {:.1} MiB, load and first frame {full_ms} -> {sized_ms} ms, \
             difference mean {mean:.3}, p99.9 {p999}, max {max}",
            full_bytes as f64 / 1048576.0,
            sized_bytes as f64 / 1048576.0,
        );
        assert_eq!(full_bytes, u64::from(PICTURE.0 * PICTURE.1 * 4));
        assert_eq!(
            sized_bytes,
            3840 * 2560 * 4,
            "sized for the 4K output's cover"
        );
        assert!(mean < 0.5, "{name}: mean difference {mean}");
        assert!(p999 <= 4, "{name}: p99.9 difference {p999}");
        assert!(max <= 16, "{name}: largest difference {max}");
    }
    let _ = std::fs::remove_file(path);
}

#[test]
#[ignore = "needs a GPU render node"]
fn a_larger_output_loads_the_wallpaper_again_and_a_smaller_one_does_not() {
    let dir = std::env::var_os("WALLPAPER_OUT").map_or_else(std::env::temp_dir, PathBuf::from);
    let path = dir.join("poise-wallpaper-reload-test.png");
    write_picture(&path);
    let wallpaper = Wallpaper::Image(path.clone());
    let mut gpu = render_node(EDP.0, EDP.1);
    let bytes = |gpu: &OffscreenGlesRenderer| gpu.backend.gpu_memory().wallpaper;

    draw(&mut gpu, &wallpaper, EDP, &[EDP]);
    assert_eq!(bytes(&gpu), 2880 * 1920 * 4, "the laptop alone");
    draw(&mut gpu, &wallpaper, EDP, &[EDP, DP]);
    assert_eq!(bytes(&gpu), 3840 * 2560 * 4, "a 4K output joined");
    // Unplugging it keeps the larger upload: it is not loaded again for a smaller need.
    let started = Instant::now();
    draw(&mut gpu, &wallpaper, EDP, &[EDP]);
    assert_eq!(bytes(&gpu), 3840 * 2560 * 4);
    println!(
        "a frame with the wallpaper already sized: {} ms",
        started.elapsed().as_millis()
    );
    let _ = std::fs::remove_file(path);
}
