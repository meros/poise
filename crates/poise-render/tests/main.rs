//! All tests in this folder are one program. Each file is a module of it.
//!
//! One program links the compositor once. A program for each file linked it 20 times, which was
//! most of the time, memory and disk of a test build.
//!
//! One file: `cargo nextest run -p poise-render golden_frames::`. nextest runs every test in a process
//! of its own, so a test may set variables of its process. Plain `cargo test` would mix them.

#[cfg(all(feature = "gles", feature = "vulkan"))]
mod blur_partial_damage;
#[cfg(feature = "vulkan")]
mod copy_cost;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod crossfade_alpha;
mod damage_churn;
mod drag_patch;
mod drawn_formats;
mod gl_state_cache;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod golden_frames;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod gpu_load;
mod gpu_memory;
#[cfg(feature = "vulkan")]
mod gpu_passes;
mod gpu_reuse;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod hdr_gpu_readback;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod hdr_output;
#[cfg(feature = "vulkan")]
mod hidden_wallpaper;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod layer_blur_clear;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod lock_glass;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod one_renderer;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod region_targets;
mod scene_formats;
mod support;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod tile_backdrop;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod vulkan_dmabuf;
mod vulkan_hdr;
#[cfg(all(feature = "gles", feature = "vulkan"))]
mod vulkan_parity;
#[cfg(feature = "vulkan")]
mod vulkan_uploads;
mod wallpaper_background;
mod wallpaper_size;

/// Cargo no longer finds the files of this folder by itself: one that is not named above would
/// never run, and nothing would say so.
#[test]
fn every_test_file_is_in_this_program() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    let named = include_str!("main.rs");
    let missing: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".rs").map(str::to_owned)
        })
        .filter(|module| module != "main")
        .filter(|module| !named.lines().any(|line| line == format!("mod {module};")))
        .collect();
    assert!(
        missing.is_empty(),
        "add `mod <name>;` to tests/main.rs for {missing:?}"
    );
}
