//! `POISE_FAILED_FRAMES=<dir>` saves the pictures of a comparison that fails, side by side: what was
//! drawn, what it should be, and where the two differ.

use std::path::PathBuf;

use poise_golden::Golden as _;
use poise_render::RgbaFrame;

pub fn save(name: &str, got: &RgbaFrame, want: &RgbaFrame, mask: &RgbaFrame) {
    let Some(dir) = std::env::var_os("POISE_FAILED_FRAMES").map(PathBuf::from) else {
        return;
    };
    let name = name.replace([' ', ','], "-");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    RgbaFrame::horizontal_strip(&[got, want, mask], 8, [255, 0, 255, 255])
        .save_png(dir.join(format!("{name}.png")))
        .expect("save the picture");
}
