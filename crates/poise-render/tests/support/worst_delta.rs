use poise_render::png::RgbaFrame;

/// The largest difference of any channel of any pixel.
pub fn worst_delta(a: &RgbaFrame, b: &RgbaFrame) -> u8 {
    a.data
        .iter()
        .zip(&b.data)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap()
}
