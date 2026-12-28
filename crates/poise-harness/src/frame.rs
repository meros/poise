//! What a picture shows. The tests that film look at each pixel of hundreds of frames, so what runs
//! per pixel is here, in one place, and quick also in a debug build.

use poise_render::RgbaFrame;
use std::path::PathBuf;

/// `(left, top, right, bottom)` in pixels, the last two outside.
pub type Box4 = (u32, u32, u32, u32);

/// `px` is `argb` but for `tolerance` in each colour. The alpha does not count.
#[inline(always)]
#[must_use]
pub fn near(px: [u8; 4], argb: u32, tolerance: u8) -> bool {
    let [_, r, g, b] = argb.to_be_bytes();
    px[0].abs_diff(r) <= tolerance
        && px[1].abs_diff(g) <= tolerance
        && px[2].abs_diff(b) <= tolerance
}

/// The pixels of row `y`, from the left.
#[inline(always)]
pub fn row(
    frame: &RgbaFrame,
    y: u32,
) -> impl DoubleEndedIterator<Item = [u8; 4]> + ExactSizeIterator {
    let width = frame.width as usize * 4;
    frame.data[y as usize * width..][..width]
        .chunks_exact(4)
        .map(|p| [p[0], p[1], p[2], p[3]])
}

/// The box around every pixel that `is` holds for.
#[inline]
pub fn box_where(frame: &RgbaFrame, is: impl Fn([u8; 4]) -> bool) -> Option<Box4> {
    let mut found: Option<Box4> = None;
    for y in 0..frame.height {
        let Some(l) = row(frame, y).position(&is) else {
            continue;
        };
        let r = row(frame, y).rposition(&is).expect("it has one") as u32 + 1;
        let (l0, t, r0, _) = found.unwrap_or((l as u32, y, r, y));
        found = Some((l0.min(l as u32), t, r0.max(r), y + 1));
    }
    found
}

/// Save `frame` as a PNG in the folder that the environment variable `var` names, if it is set.
pub fn keep(var: &str, name: &str, frame: &RgbaFrame) {
    let Some(dir) = std::env::var_os(var) else {
        return;
    };
    let test = std::thread::current().name().unwrap_or("t").to_string();
    let file = format!("{}-{name}.png", test.replace("::", "-"));
    frame.save_png(PathBuf::from(dir).join(file)).expect("save");
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: u32 = 0xFFC8_1E1E;

    fn picture(red: &[(u32, u32)]) -> RgbaFrame {
        let mut frame = RgbaFrame::new(7, 5);
        for &(x, y) in red {
            frame.set_pixel(x, y, [0xC8, 0x1E, 0x1E, 255]);
        }
        frame
    }

    #[test]
    fn the_box_holds_every_pixel_and_no_more() {
        let red = |p| near(p, RED, 6);
        assert_eq!(box_where(&picture(&[]), red), None);
        assert_eq!(box_where(&picture(&[(6, 4)]), red), Some((6, 4, 7, 5)));
        let apart = picture(&[(3, 1), (1, 2), (5, 3)]);
        assert_eq!(box_where(&apart, red), Some((1, 1, 6, 4)));
    }

    #[test]
    fn near_goes_to_the_tolerance_in_each_colour() {
        for (px, is) in [
            ([0xC8 - 6, 0x1E + 6, 0x1E, 0], true),
            ([0xC8 - 7, 0x1E, 0x1E, 0], false),
            ([0xC8, 0x1E + 7, 0x1E, 0], false),
            ([0xC8, 0x1E, 0x1E - 7, 0], false),
        ] {
            assert_eq!(near(px, RED, 6), is, "{px:?}");
        }
    }
}
