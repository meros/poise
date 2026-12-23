#![cfg(feature = "gles")]
//! The screen's wallpaper is decoded off the drawing thread
//! (`ensure_wallpaper_in_background`): a new picture leaves the old one on screen until it is
//! ready, the waker then asks for a frame, and with no picture yet (a session's start, a live
//! switch) the first frame waits for it instead of showing the clear colour. On llvmpipe.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use poise_math::Rect;
use poise_render::RenderGraph;
use poise_render::gles::OffscreenGlesRenderer;
use poise_scene::SceneGraph;
use poise_wm::wallpaper::Wallpaper;

const OUT: (u32, u32) = (64, 40);
/// Large enough that decoding takes far longer than the call that starts it.
const PICTURE: (u32, u32) = (4000, 2500);
const RED: [u8; 3] = [200, 30, 30];
const BLUE: [u8; 3] = [30, 30, 200];

fn picture(name: &str, rgb: [u8; 3]) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "poise-wallpaper-background-{}-{name}.png",
        std::process::id()
    ));
    image::RgbImage::from_pixel(PICTURE.0, PICTURE.1, image::Rgb(rgb))
        .save(&path)
        .expect("write the test picture");
    path
}

/// The colour in the middle of a frame drawn with the wallpaper as it is now.
fn middle(gpu: &mut OffscreenGlesRenderer) -> [u8; 3] {
    let rect = Rect::new(0.0, 0.0, OUT.0 as f32, OUT.1 as f32);
    let graph = RenderGraph::compile(&SceneGraph::new(), rect, vec![rect]);
    let frame = gpu
        .render_rgba_with_age(&graph, &HashMap::new(), 0)
        .expect("render")
        .1;
    let i = ((OUT.1 / 2 * frame.width + OUT.0 / 2) * 4) as usize;
    [frame.data[i], frame.data[i + 1], frame.data[i + 2]]
}

fn near(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3)
}

fn show(gpu: &mut OffscreenGlesRenderer, path: &Path) {
    let wallpaper = Wallpaper::Image(path.to_path_buf());
    gpu.backend.ensure_wallpaper_in_background(
        &mut gpu.renderer,
        Some(&wallpaper),
        std::iter::once(OUT),
    );
}

#[test]
fn a_new_wallpaper_keeps_the_old_one_until_it_is_decoded() {
    let (red, blue) = (picture("red", RED), picture("blue", BLUE));
    let mut gpu = OffscreenGlesRenderer::new_software_sized(OUT.0, OUT.1).expect("llvmpipe");
    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = wakes.clone();
    gpu.backend.set_wallpaper_waker(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    }));

    // Nothing shown yet: the first frame waits and shows the picture, not the clear colour.
    show(&mut gpu, &red);
    assert!(!gpu.backend.wallpaper_loading());
    let first = middle(&mut gpu);
    assert!(
        near(first, RED),
        "the first frame shows the picture: {first:?}"
    );
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        0,
        "a frame that waited needs no wake-up"
    );

    // A new picture: the call returns at once, and the old one stays on screen.
    let started = Instant::now();
    show(&mut gpu, &blue);
    let returned = started.elapsed();
    assert!(
        gpu.backend.wallpaper_loading(),
        "decoding off the drawing thread"
    );
    let meanwhile = middle(&mut gpu);
    assert!(
        near(meanwhile, RED),
        "the old picture stays meanwhile: {meanwhile:?}"
    );

    // Once it is ready the waker asks for a frame, and that frame shows it.
    let deadline = Instant::now() + Duration::from_secs(60);
    while wakes.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the waker was never called");
        std::thread::sleep(Duration::from_millis(5));
    }
    let woken = started.elapsed();
    show(&mut gpu, &blue);
    assert!(!gpu.backend.wallpaper_loading());
    let after = middle(&mut gpu);
    assert!(
        near(after, BLUE),
        "the new picture after the wake-up: {after:?}"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    println!(
        "a {}x{} picture: the call returned in {returned:?}, ready after {woken:?}",
        PICTURE.0, PICTURE.1
    );
    assert!(returned < woken, "the call did not wait for the decode");

    let _ = std::fs::remove_file(red);
    let _ = std::fs::remove_file(blue);
}

#[test]
fn a_prefetched_wallpaper_is_ready_for_the_first_frame() {
    let red = picture("prefetched", RED);
    poise_render::gles::prefetch_wallpaper(&red);
    // As the GPU and the outputs take while a session starts.
    std::thread::sleep(Duration::from_millis(1500));
    let mut gpu = OffscreenGlesRenderer::new_software_sized(OUT.0, OUT.1).expect("llvmpipe");
    show(&mut gpu, &red);
    assert!(near(middle(&mut gpu), RED));
    let _ = std::fs::remove_file(red);
}
