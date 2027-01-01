//! Pictures in tests: reading them, and comparing them with the golden ones in the repository.
//! Poise itself only makes pictures ([`RgbaFrame`]); nothing of this is in the installed program.

use std::path::Path;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder as _};
use poise_math::Rect;
use poise_render::RgbaFrame;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GoldenError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("cannot read the picture: {0}")]
    Read(#[from] image::ImageError),
    #[error(transparent)]
    Write(#[from] poise_render::PngError),
    #[error("dimension mismatch: expected {expected_w}x{expected_h}, got {actual_w}x{actual_h}")]
    DimensionMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },
    #[error("golden frame mismatch: {0}")]
    GoldenMismatch(String),
}

/// Per-pixel comparison summary between an actual rendered frame and a golden baseline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GoldenDiff {
    pub total_pixels: usize,
    pub differing_pixels: usize,
    /// Pixels off by more than [`GOLDEN_GROSS_DELTA`] in some channel: not rasteriser noise.
    pub gross_pixels: usize,
    pub max_channel_delta: u8,
    pub mean_abs_delta: f32,
}

/// A channel off by more than this is a change in what is drawn, never llvmpipe rounding.
pub const GOLDEN_GROSS_DELTA: u8 = 32;
/// At most this share of pixels may be off grossly (at least [`GOLDEN_GROSS_MIN`] pixels),
/// whatever ratio a test allows for small differences: a missing line or border a few pixels
/// wide stays under a loose ratio but is far over this.
pub const GOLDEN_GROSS_RATIO: f32 = 0.0001;
/// The gross-pixel allowance never drops below this many pixels.
pub const GOLDEN_GROSS_MIN: usize = 8;

impl GoldenDiff {
    #[must_use]
    pub fn identical(total_pixels: usize) -> Self {
        Self {
            total_pixels,
            differing_pixels: 0,
            gross_pixels: 0,
            max_channel_delta: 0,
            mean_abs_delta: 0.0,
        }
    }

    /// How many pixels may be off grossly in a frame of this size.
    #[must_use]
    pub fn gross_allowance(&self) -> usize {
        ((self.total_pixels as f32 * GOLDEN_GROSS_RATIO) as usize).max(GOLDEN_GROSS_MIN)
    }

    #[must_use]
    pub fn diff_ratio(&self) -> f32 {
        if self.total_pixels == 0 {
            0.0
        } else {
            self.differing_pixels as f32 / self.total_pixels as f32
        }
    }
}

/// What tests ask of a picture.
pub trait Golden: Sized {
    #[must_use]
    fn luma(&self, x: u32, y: u32) -> f32;

    /// Mean RGB values in `[0.0, 255.0]` over the clamped rectangle.
    #[must_use]
    fn region_mean_rgb(&self, rect: Rect) -> [f32; 3];

    /// Standard deviation of luma across a rectangle (useful to verify frosted blur smoothing).
    #[must_use]
    fn region_luma_stddev(&self, rect: Rect) -> f32;

    /// Compose multiple equal-sized frames side-by-side with a thin dark divider (for filmstrips).
    #[must_use]
    fn horizontal_strip(frames: &[&Self], gap: u32, gap_rgba: [u8; 4]) -> Self;

    /// Compare `self` against `expected`, returning diff metrics and a magenta-highlighted diff image.
    fn diff(
        &self,
        expected: &Self,
        channel_tolerance: u8,
    ) -> Result<(GoldenDiff, Self), GoldenError>;

    /// Verify `self` against a checked-in PNG golden file.
    ///
    /// Set `POISE_UPDATE_GOLDENS=1` in the environment to regenerate golden files on disk.
    fn assert_matches_golden(
        &self,
        golden_path: impl AsRef<Path>,
        channel_tolerance: u8,
        max_diff_ratio: f32,
    ) -> Result<GoldenDiff, GoldenError>;

    /// Reads an 8-bit PNG.
    fn load_png(path: impl AsRef<Path>) -> Result<Self, GoldenError>;

    fn decode_png(bytes: &[u8]) -> Result<Self, GoldenError>;
}

impl Golden for RgbaFrame {
    fn luma(&self, x: u32, y: u32) -> f32 {
        let [r, g, b, _] = self.pixel(x, y);
        (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0
    }

    fn region_mean_rgb(&self, rect: Rect) -> [f32; 3] {
        let x0 = (rect.x.floor().max(0.0) as u32).min(self.width);
        let y0 = (rect.y.floor().max(0.0) as u32).min(self.height);
        let x1 = (rect.right().ceil().max(0.0) as u32).min(self.width);
        let y1 = (rect.bottom().ceil().max(0.0) as u32).min(self.height);
        if x1 <= x0 || y1 <= y0 {
            return [0.0, 0.0, 0.0];
        }
        let mut sums = [0.0f64; 3];
        let mut count = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.pixel(x, y);
                sums[0] += f64::from(p[0]);
                sums[1] += f64::from(p[1]);
                sums[2] += f64::from(p[2]);
                count += 1;
            }
        }
        let inv = 1.0 / (count.max(1) as f64);
        [
            (sums[0] * inv) as f32,
            (sums[1] * inv) as f32,
            (sums[2] * inv) as f32,
        ]
    }

    fn region_luma_stddev(&self, rect: Rect) -> f32 {
        let x0 = (rect.x.floor().max(0.0) as u32).min(self.width);
        let y0 = (rect.y.floor().max(0.0) as u32).min(self.height);
        let x1 = (rect.right().ceil().max(0.0) as u32).min(self.width);
        let y1 = (rect.bottom().ceil().max(0.0) as u32).min(self.height);
        if x1 <= x0 || y1 <= y0 {
            return 0.0;
        }
        let mut sum = 0.0f64;
        let mut sum_sq = 0.0f64;
        let mut count = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.pixel(x, y);
                let luma =
                    0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
                sum += luma;
                sum_sq += luma * luma;
                count += 1;
            }
        }
        let n = count.max(1) as f64;
        let mean = sum / n;
        ((sum_sq / n - mean * mean).max(0.0)).sqrt() as f32
    }

    fn horizontal_strip(frames: &[&RgbaFrame], gap: u32, gap_rgba: [u8; 4]) -> Self {
        if frames.is_empty() {
            return Self::new(1, 1);
        }
        let h = frames.iter().map(|f| f.height).max().unwrap_or(1);
        let total_w: u32 = frames.iter().map(|f| f.width).sum::<u32>()
            + gap.saturating_mul(frames.len().saturating_sub(1) as u32);
        let mut out = Self::new(total_w, h);
        for px in out.data.chunks_exact_mut(4) {
            px.copy_from_slice(&gap_rgba);
        }
        let mut x_off = 0u32;
        for frame in frames {
            for y in 0..frame.height {
                let src_start = (y as usize) * (frame.width as usize) * 4;
                let dst_start = ((y as usize) * (total_w as usize) + (x_off as usize)) * 4;
                let row_len = (frame.width as usize) * 4;
                out.data[dst_start..dst_start + row_len]
                    .copy_from_slice(&frame.data[src_start..src_start + row_len]);
            }
            x_off += frame.width + gap;
        }
        out
    }

    fn diff(
        &self,
        expected: &Self,
        channel_tolerance: u8,
    ) -> Result<(GoldenDiff, Self), GoldenError> {
        if self.width != expected.width || self.height != expected.height {
            return Err(GoldenError::DimensionMismatch {
                expected_w: expected.width,
                expected_h: expected.height,
                actual_w: self.width,
                actual_h: self.height,
            });
        }
        let total_pixels = (self.width as usize) * (self.height as usize);
        let mut differing_pixels = 0usize;
        let mut gross_pixels = 0usize;
        let mut max_channel_delta = 0u8;
        let mut delta_sum = 0u64;
        let mut diff_img = Self::new(self.width, self.height);

        for i in 0..total_pixels {
            let off = i * 4;
            let a = &self.data[off..off + 4];
            let b = &expected.data[off..off + 4];
            let dr = a[0].abs_diff(b[0]);
            let dg = a[1].abs_diff(b[1]);
            let db = a[2].abs_diff(b[2]);
            let da = a[3].abs_diff(b[3]);
            let px_max = dr.max(dg).max(db).max(da);
            max_channel_delta = max_channel_delta.max(px_max);
            delta_sum += u64::from(dr) + u64::from(dg) + u64::from(db) + u64::from(da);

            if px_max > GOLDEN_GROSS_DELTA {
                gross_pixels += 1;
            }
            if px_max > channel_tolerance {
                differing_pixels += 1;
                let boost = px_max.saturating_mul(4).max(160);
                diff_img.data[off] = boost;
                diff_img.data[off + 1] = 24;
                diff_img.data[off + 2] = boost;
                diff_img.data[off + 3] = 255;
            } else {
                diff_img.data[off] = a[0] / 3;
                diff_img.data[off + 1] = a[1] / 3;
                diff_img.data[off + 2] = a[2] / 3;
                diff_img.data[off + 3] = 255;
            }
        }

        let mean_abs_delta = if total_pixels == 0 {
            0.0
        } else {
            delta_sum as f32 / (total_pixels as f32 * 4.0)
        };

        Ok((
            GoldenDiff {
                total_pixels,
                differing_pixels,
                gross_pixels,
                max_channel_delta,
                mean_abs_delta,
            },
            diff_img,
        ))
    }

    fn assert_matches_golden(
        &self,
        golden_path: impl AsRef<Path>,
        channel_tolerance: u8,
        max_diff_ratio: f32,
    ) -> Result<GoldenDiff, GoldenError> {
        let path = golden_path.as_ref();
        if std::env::var_os("POISE_UPDATE_GOLDENS").is_some() {
            save_small(self, path)?;
            return Ok(GoldenDiff::identical(
                (self.width as usize) * (self.height as usize),
            ));
        }

        let expected = Self::load_png(path)?;
        let (stats, diff_img) = self.diff(&expected, channel_tolerance)?;
        if stats.diff_ratio() > max_diff_ratio || stats.gross_pixels > stats.gross_allowance() {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("golden");
            let diag_dir = std::env::temp_dir().join("poise-golden-failures");
            let actual_out = diag_dir.join(format!("{stem}-actual.png"));
            let diff_out = diag_dir.join(format!("{stem}-diff.png"));
            let _ = self.save_png(&actual_out);
            let _ = diff_img.save_png(&diff_out);
            return Err(GoldenError::GoldenMismatch(format!(
                "{}: {}/{} pixels ({:.4}%) exceeded tolerance ±{}, {} off by more than {} \
                 (allowed {}; max delta {}, mean delta {:.3}); saved actual to {} and diff to {}",
                path.display(),
                stats.differing_pixels,
                stats.total_pixels,
                stats.diff_ratio() * 100.0,
                channel_tolerance,
                stats.gross_pixels,
                GOLDEN_GROSS_DELTA,
                stats.gross_allowance(),
                stats.max_channel_delta,
                stats.mean_abs_delta,
                actual_out.display(),
                diff_out.display()
            )));
        }
        Ok(stats)
    }

    fn load_png(path: impl AsRef<Path>) -> Result<Self, GoldenError> {
        Self::decode_png(&std::fs::read(path)?)
    }

    fn decode_png(bytes: &[u8]) -> Result<Self, GoldenError> {
        let picture = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)?;
        let (width, height) = (picture.width(), picture.height());
        Ok(Self::from_rgba(
            width,
            height,
            picture.into_rgba8().into_raw(),
        )?)
    }
}

/// A PNG for the repository. Poise's own are made fast and are many times as large.
fn save_small(frame: &RgbaFrame, path: &Path) -> Result<(), GoldenError> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let encoder = PngEncoder::new_with_quality(file, CompressionType::Best, FilterType::Adaptive);
    let (w, h) = (frame.width, frame.height);
    encoder.write_image(&frame.data, w, h, ExtendedColorType::Rgba8)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_solid_gradient_and_checkerboard() {
        let mut frame = RgbaFrame::new(96, 64);
        for y in 0..64 {
            for x in 0..96 {
                let rgba = if y < 20 {
                    // Flat solid span (exercises Sub + RLE distance-1).
                    [36, 148, 224, 255]
                } else if y < 40 {
                    // Repeating 2px RGBA pattern.
                    if (x & 1) == 0 {
                        [240, 120, 40, 255]
                    } else {
                        [20, 30, 50, 200]
                    }
                } else {
                    // Smooth gradient with pseudo-noise.
                    [
                        ((x * 7 + y * 3) & 0xFF) as u8,
                        (((x * 13) ^ (y * 11)) & 0xFF) as u8,
                        ((y * 17 + 42) & 0xFF) as u8,
                        255,
                    ]
                };
                frame.set_pixel(x, y, rgba);
            }
        }

        let encoded = frame.encode_png();
        let raw_bytes = frame.data.len();
        assert!(
            encoded.len() < raw_bytes,
            "expected compression below raw {raw_bytes}, got {}",
            encoded.len()
        );

        let decoded = RgbaFrame::decode_png(&encoded).expect("decode png");
        assert_eq!(decoded, frame);
    }

    #[test]
    fn golden_diff_detects_changed_pixels() {
        let mut a = RgbaFrame::new(16, 16);
        let mut b = RgbaFrame::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                a.set_pixel(x, y, [40, 60, 80, 255]);
                b.set_pixel(x, y, [40, 60, 80, 255]);
            }
        }
        b.set_pixel(5, 5, [40, 62, 80, 255]); // within tolerance 2
        b.set_pixel(6, 6, [200, 60, 80, 255]); // delta 160

        let (diff, _vis) = b.diff(&a, 2).unwrap();
        assert_eq!(diff.total_pixels, 256);
        assert_eq!(diff.differing_pixels, 1);
        assert_eq!(diff.gross_pixels, 1);
        assert_eq!(diff.max_channel_delta, 160);
    }

    /// A border a few pixels wide that goes missing stays under a loose ratio, as
    /// `spring_mid_flight_split` did while stale; the gross-pixel limit fails it. Faint noise
    /// over as many pixels still passes.
    #[test]
    fn golden_fails_a_missing_line_under_a_loose_ratio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.png");
        let mut golden = RgbaFrame::new(1000, 1000);
        for y in 0..1000 {
            for x in 0..1000 {
                golden.set_pixel(x, y, [30, 35, 49, 255]);
            }
        }
        golden.save_png(&path).unwrap();

        let mut noisy = golden.clone();
        for i in 0..1500 {
            noisy.set_pixel(i % 1000, i / 1000 * 7, [36, 35, 49, 255]);
        }
        assert!(noisy.assert_matches_golden(&path, 2, 0.002).is_ok());

        let mut missing = golden.clone();
        for y in 0..300 {
            for x in 600..603 {
                missing.set_pixel(x, y, [60, 185, 246, 255]);
            }
        }
        let err = missing.assert_matches_golden(&path, 2, 0.002).unwrap_err();
        assert!(
            format!("{err:?}").contains("900 off by more than 32"),
            "{err:?}"
        );
    }
}
