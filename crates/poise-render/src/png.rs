//! Dependency-free RGBA8 PNG encoder/decoder and golden-frame visual diff utilities.
//!
//! Uses PNG `Sub` scanline filtering + RFC 1951 fixed-Huffman RLE/LZ77 deflate for compact
//! golden baselines, and full RFC 1951 inflate (stored, fixed, and dynamic Huffman) + all 5
//! PNG scanline filters for decoding any standard 8-bit RGBA PNG.

use std::path::Path;

use poise_math::Rect;
use thiserror::Error;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Debug, Error)]
pub enum PngError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid PNG data: {0}")]
    Invalid(String),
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

/// Top-down 8-bit RGBA framebuffer (`data.len() == width * height * 4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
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

impl RgbaFrame {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![0u8; (width as usize) * (height as usize) * 4],
        }
    }

    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Result<Self, PngError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PngError::Invalid("frame dimensions overflow".to_string()))?;
        if data.len() != expected {
            return Err(PngError::Invalid(format!(
                "expected {expected} RGBA bytes for {width}x{height}, got {}",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x}, {y}) out of bounds for {}x{}",
            self.width,
            self.height
        );
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }

    #[must_use]
    pub fn luma(&self, x: u32, y: u32) -> f32 {
        let [r, g, b, _] = self.pixel(x, y);
        (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
            self.data[idx..idx + 4].copy_from_slice(&rgba);
        }
    }

    /// Mean RGB values in `[0.0, 255.0]` over the clamped rectangle.
    #[must_use]
    pub fn region_mean_rgb(&self, rect: Rect) -> [f32; 3] {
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

    /// Standard deviation of luma across a rectangle (useful to verify frosted blur smoothing).
    #[must_use]
    pub fn region_luma_stddev(&self, rect: Rect) -> f32 {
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

    /// Flip rows vertically in place.
    pub fn flip_vertical(&mut self) {
        let row_bytes = (self.width as usize) * 4;
        let h = self.height as usize;
        for y in 0..(h / 2) {
            let top = y * row_bytes;
            let bot = (h - 1 - y) * row_bytes;
            let (first, second) = self.data.split_at_mut(bot);
            first[top..top + row_bytes].swap_with_slice(&mut second[..row_bytes]);
        }
    }

    /// Aspect-preserving bilinear downscale so `width <= max_width`.
    ///
    /// Returns an unchanged clone when `max_width == 0` or `self.width <= max_width`.
    #[must_use]
    pub fn downscale_max_width(&self, max_width: u32) -> Self {
        if max_width == 0 || self.width <= max_width || self.width == 0 || self.height == 0 {
            return self.clone();
        }
        let dst_w = max_width.max(1);
        let dst_h = ((u64::from(self.height) * u64::from(dst_w) + u64::from(self.width) / 2)
            / u64::from(self.width))
        .max(1) as u32;
        let mut out = Self::new(dst_w, dst_h);

        let scale_x = self.width as f32 / dst_w as f32;
        let scale_y = self.height as f32 / dst_h as f32;

        for y in 0..dst_h {
            let src_y = ((y as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (self.height - 1) as f32);
            let y0 = src_y.floor() as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = src_y - y0 as f32;
            for x in 0..dst_w {
                let src_x = ((x as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (self.width - 1) as f32);
                let x0 = src_x.floor() as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = src_x - x0 as f32;

                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);

                let mut rgba = [0u8; 4];
                for c in 0..4 {
                    let top = f32::from(p00[c]) * (1.0 - fx) + f32::from(p10[c]) * fx;
                    let bot = f32::from(p01[c]) * (1.0 - fx) + f32::from(p11[c]) * fx;
                    let val = top * (1.0 - fy) + bot * fy;
                    rgba[c] = val.round().clamp(0.0, 255.0) as u8;
                }
                out.set_pixel(x, y, rgba);
            }
        }
        out
    }

    /// Compose multiple equal-sized frames side-by-side with a thin dark divider (for filmstrips).
    pub fn horizontal_strip(frames: &[&RgbaFrame], gap: u32, gap_rgba: [u8; 4]) -> Self {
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

    /// Compare `self` against `expected`, returning diff metrics and a magenta-highlighted diff image.
    pub fn diff(
        &self,
        expected: &Self,
        channel_tolerance: u8,
    ) -> Result<(GoldenDiff, Self), PngError> {
        if self.width != expected.width || self.height != expected.height {
            return Err(PngError::DimensionMismatch {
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

    /// Verify `self` against a checked-in PNG golden file.
    ///
    /// Set `POISE_UPDATE_GOLDENS=1` in the environment to regenerate golden files on disk.
    pub fn assert_matches_golden(
        &self,
        golden_path: impl AsRef<Path>,
        channel_tolerance: u8,
        max_diff_ratio: f32,
    ) -> Result<GoldenDiff, PngError> {
        let path = golden_path.as_ref();
        if std::env::var_os("POISE_UPDATE_GOLDENS").is_some() {
            self.save_png(path)?;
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
            return Err(PngError::GoldenMismatch(format!(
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

    /// Encode this framebuffer as a standard 8-bit RGBA PNG.
    #[must_use]
    pub fn encode_png(&self) -> Vec<u8> {
        let row_bytes = (self.width as usize) * 4;
        let mut filtered = Vec::with_capacity((row_bytes + 1) * (self.height as usize));
        for y in 0..(self.height as usize) {
            let row = &self.data[y * row_bytes..(y + 1) * row_bytes];
            // PNG filter type 1 (Sub): transforms horizontal runs into 0x00 runs.
            filtered.push(1);
            for (i, &b) in row.iter().enumerate() {
                let left = if i >= 4 { row[i - 4] } else { 0 };
                filtered.push(b.wrapping_sub(left));
            }
        }

        let zlib = zlib_compress_fixed_rle(&filtered);

        let mut out = Vec::with_capacity(64 + zlib.len());
        out.extend_from_slice(&PNG_SIGNATURE);

        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 6; // color type RGBA
        ihdr[10] = 0; // compression method
        ihdr[11] = 0; // filter method
        ihdr[12] = 0; // interlace none
        write_chunk(&mut out, *b"IHDR", &ihdr);
        write_chunk(&mut out, *b"IDAT", &zlib);
        write_chunk(&mut out, *b"IEND", &[]);
        out
    }

    pub fn save_png(&self, path: impl AsRef<Path>) -> Result<(), PngError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.encode_png())?;
        Ok(())
    }

    pub fn load_png(path: impl AsRef<Path>) -> Result<Self, PngError> {
        let bytes = std::fs::read(path)?;
        Self::decode_png(&bytes)
    }

    /// Decode a standard 8-bit RGBA (color type 6) or RGB (color type 2) PNG.
    pub fn decode_png(bytes: &[u8]) -> Result<Self, PngError> {
        if bytes.len() < 8 || bytes[..8] != PNG_SIGNATURE {
            return Err(PngError::Invalid("missing PNG signature".to_string()));
        }

        let mut pos = 8usize;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut color_type = 0u8;
        let mut seen_ihdr = false;
        let mut idat = Vec::new();

        while pos + 12 <= bytes.len() {
            let len =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            let chunk_type = &bytes[pos + 4..pos + 8];
            let data_start = pos + 8;
            let data_end = data_start
                .checked_add(len)
                .ok_or_else(|| PngError::Invalid("chunk length overflow".to_string()))?;
            let crc_end = data_end
                .checked_add(4)
                .ok_or_else(|| PngError::Invalid("chunk crc overflow".to_string()))?;
            if crc_end > bytes.len() {
                return Err(PngError::Invalid("truncated PNG chunk".to_string()));
            }
            let data = &bytes[data_start..data_end];
            let expected_crc = u32::from_be_bytes([
                bytes[data_end],
                bytes[data_end + 1],
                bytes[data_end + 2],
                bytes[data_end + 3],
            ]);
            let actual_crc = crc32_chunk(chunk_type, data);
            if expected_crc != actual_crc {
                return Err(PngError::Invalid("PNG chunk CRC mismatch".to_string()));
            }

            match chunk_type {
                b"IHDR" => {
                    if data.len() != 13 {
                        return Err(PngError::Invalid("invalid IHDR length".to_string()));
                    }
                    width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                    let bit_depth = data[8];
                    color_type = data[9];
                    let compression = data[10];
                    let filter = data[11];
                    let interlace = data[12];
                    if bit_depth != 8 || (color_type != 6 && color_type != 2) {
                        return Err(PngError::Invalid(format!(
                            "unsupported PNG format: depth={bit_depth} color_type={color_type}"
                        )));
                    }
                    if compression != 0 || filter != 0 || interlace != 0 {
                        return Err(PngError::Invalid(
                            "unsupported PNG compression/filter/interlace".to_string(),
                        ));
                    }
                    seen_ihdr = true;
                }
                b"IDAT" => idat.extend_from_slice(data),
                b"IEND" => break,
                _ => {}
            }
            pos = crc_end;
        }

        if !seen_ihdr || width == 0 || height == 0 {
            return Err(PngError::Invalid("missing or empty IHDR".to_string()));
        }

        let bpp: usize = if color_type == 6 { 4 } else { 3 };
        let stride = (width as usize) * bpp;
        let expected_raw = (stride + 1) * (height as usize);
        let raw = zlib_decompress(&idat, expected_raw)?;
        if raw.len() != expected_raw {
            return Err(PngError::Invalid(format!(
                "decompressed size {} != expected {}",
                raw.len(),
                expected_raw
            )));
        }

        let mut prev = vec![0u8; stride];
        let mut curr = vec![0u8; stride];
        let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);

        for y in 0..(height as usize) {
            let row_start = y * (stride + 1);
            let filter_type = raw[row_start];
            let src = &raw[row_start + 1..row_start + 1 + stride];
            for i in 0..stride {
                let a = if i >= bpp { curr[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                curr[i] = match filter_type {
                    0 => src[i],
                    1 => src[i].wrapping_add(a),
                    2 => src[i].wrapping_add(b),
                    3 => src[i].wrapping_add(((u16::from(a) + u16::from(b)) >> 1) as u8),
                    4 => src[i].wrapping_add(paeth_predictor(a, b, c)),
                    other => {
                        return Err(PngError::Invalid(format!(
                            "unknown PNG filter type {other}"
                        )));
                    }
                };
            }
            if bpp == 4 {
                rgba.extend_from_slice(&curr);
            } else {
                for px in curr.chunks_exact(3) {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
            std::mem::swap(&mut prev, &mut curr);
        }

        Ok(Self {
            width,
            height,
            data: rgba,
        })
    }
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = i32::from(a);
    let b = i32::from(b);
    let c = i32::from(c);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn write_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_chunk(&chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_chunk(chunk_type: &[u8], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for chunk in data.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD;
        s2 %= MOD;
    }
    (s2 << 16) | s1
}

struct BitWriter {
    buf: Vec<u8>,
    bit_buf: u64,
    bit_count: u32,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn write_bits_lsb(&mut self, value: u32, count: u32) {
        self.bit_buf |= u64::from(value) << self.bit_count;
        self.bit_count += count;
        while self.bit_count >= 8 {
            self.buf.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
    }

    fn write_bits_msb(&mut self, value: u32, count: u32) {
        // Huffman codes in DEFLATE are written MSB-first within the LSB-first bitstream.
        let mut rev = 0u32;
        for i in 0..count {
            if (value & (1 << (count - 1 - i))) != 0 {
                rev |= 1 << i;
            }
        }
        self.write_bits_lsb(rev, count);
    }

    fn write_fixed_litlen(&mut self, sym: u16) {
        match sym {
            0..=143 => self.write_bits_msb(0b0011_0000 + u32::from(sym), 8),
            144..=255 => self.write_bits_msb(0b1_1001_0000 + u32::from(sym - 144), 9),
            256..=279 => self.write_bits_msb(u32::from(sym - 256), 7),
            280..=287 => self.write_bits_msb(0b1100_0000 + u32::from(sym - 280), 8),
            _ => unreachable!("invalid fixed Huffman literal/length symbol"),
        }
    }

    fn write_fixed_match(&mut self, len: usize, dist: usize) {
        const LEN_BASE: [u16; 29] = [
            3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
            115, 131, 163, 195, 227, 258,
        ];
        const LEN_EXTRA: [u32; 29] = [
            0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
        ];
        let mut l_idx = 28usize;
        for i in 0..28 {
            if (len as u16) < LEN_BASE[i + 1] {
                l_idx = i;
                break;
            }
        }
        self.write_fixed_litlen(257 + l_idx as u16);
        let extra = LEN_EXTRA[l_idx];
        if extra > 0 {
            self.write_bits_lsb(u32::from((len as u16) - LEN_BASE[l_idx]), extra);
        }

        const DIST_BASE: [u16; 30] = [
            1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025,
            1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
        ];
        const DIST_EXTRA: [u32; 30] = [
            0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
            12, 13, 13,
        ];
        let mut d_idx = 29usize;
        for i in 0..29 {
            if (dist as u16) < DIST_BASE[i + 1] {
                d_idx = i;
                break;
            }
        }
        self.write_bits_msb(d_idx as u32, 5);
        let d_extra = DIST_EXTRA[d_idx];
        if d_extra > 0 {
            self.write_bits_lsb(u32::from((dist as u16) - DIST_BASE[d_idx]), d_extra);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_count > 0 {
            self.buf.push((self.bit_buf & 0xFF) as u8);
        }
        self.buf
    }
}

/// Compact RFC 1950 zlib stream using RFC 1951 fixed Huffman + fast distance-1/4 RLE matching.
fn zlib_compress_fixed_rle(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 4 + 16);
    // Zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (check bits valid).
    out.push(0x78);
    out.push(0x01);

    let mut bw = BitWriter::new(input.len() / 4 + 16);
    bw.write_bits_lsb(1, 1); // BFINAL = 1
    bw.write_bits_lsb(1, 2); // BTYPE = 01 (fixed Huffman)

    let mut i = 0usize;
    let n = input.len();
    while i < n {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        // Check distance-1 run (repeated byte, especially 0x00 runs after PNG Sub filter).
        if i >= 1 {
            let max_l = (n - i).min(258);
            let mut l = 0usize;
            while l < max_l && input[i + l] == input[i - 1 + l] {
                l += 1;
            }
            if l >= 3 {
                best_len = l;
                best_dist = 1;
            }
        }
        // Check distance-4 run (repeated RGBA pattern).
        if best_len < 258 && i >= 4 {
            let max_l = (n - i).min(258);
            let mut l = 0usize;
            while l < max_l && input[i + l] == input[i - 4 + l] {
                l += 1;
            }
            if l > best_len && l >= 4 {
                best_len = l;
                best_dist = 4;
            }
        }

        if best_len >= 3 {
            bw.write_fixed_match(best_len, best_dist);
            i += best_len;
        } else {
            bw.write_fixed_litlen(u16::from(input[i]));
            i += 1;
        }
    }
    bw.write_fixed_litlen(256); // End of block
    out.extend_from_slice(&bw.finish());
    out.extend_from_slice(&adler32(input).to_be_bytes());
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_count: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn ensure(&mut self, count: u32) -> Result<(), PngError> {
        while self.bit_count < count {
            if self.byte_pos >= self.data.len() {
                return Err(PngError::Invalid(
                    "unexpected EOF in deflate stream".to_string(),
                ));
            }
            self.bit_buf |= u64::from(self.data[self.byte_pos]) << self.bit_count;
            self.byte_pos += 1;
            self.bit_count += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, count: u32) -> Result<u32, PngError> {
        if count == 0 {
            return Ok(0);
        }
        self.ensure(count)?;
        let val = (self.bit_buf & ((1u64 << count) - 1)) as u32;
        self.bit_buf >>= count;
        self.bit_count -= count;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_count % 8;
        self.bit_buf >>= drop;
        self.bit_count -= drop;
    }

    fn read_aligned_u16(&mut self) -> Result<u16, PngError> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }
}

struct HuffmanTable {
    max_bits: u32,
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, PngError> {
        let mut counts = [0u16; 16];
        let mut max_bits = 0u32;
        for &len in lengths {
            if len > 15 {
                return Err(PngError::Invalid("Huffman code length > 15".to_string()));
            }
            if len > 0 {
                counts[len as usize] += 1;
                max_bits = max_bits.max(u32::from(len));
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..16 {
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize];
                symbols[idx] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Self {
            max_bits,
            counts,
            symbols,
        })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, PngError> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for len in 1..=self.max_bits {
            code |= br.read_bits(1)? as i32;
            let count = i32::from(self.counts[len as usize]);
            if code - count < first {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(PngError::Invalid(
            "invalid Huffman code in deflate stream".to_string(),
        ))
    }
}

fn fixed_huffman_tables() -> (HuffmanTable, HuffmanTable) {
    let mut lit_lengths = [0u8; 288];
    lit_lengths[..144].fill(8);
    lit_lengths[144..256].fill(9);
    lit_lengths[256..280].fill(7);
    lit_lengths[280..288].fill(8);
    let dist_lengths = [5u8; 32];
    (
        HuffmanTable::from_lengths(&lit_lengths).expect("valid fixed lit table"),
        HuffmanTable::from_lengths(&dist_lengths).expect("valid fixed dist table"),
    )
}

fn zlib_decompress(zlib: &[u8], expected_hint: usize) -> Result<Vec<u8>, PngError> {
    if zlib.len() < 6 {
        return Err(PngError::Invalid("zlib stream too short".to_string()));
    }
    let cmf = zlib[0];
    let flg = zlib[1];
    if (cmf & 0x0F) != 8 {
        return Err(PngError::Invalid(
            "zlib compression method is not deflate".to_string(),
        ));
    }
    if ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
        return Err(PngError::Invalid(
            "invalid zlib header checksum".to_string(),
        ));
    }
    let start = if (flg & 0x20) != 0 { 6 } else { 2 };
    let deflate = &zlib[start..zlib.len() - 4];
    let expected_adler = u32::from_be_bytes([
        zlib[zlib.len() - 4],
        zlib[zlib.len() - 3],
        zlib[zlib.len() - 2],
        zlib[zlib.len() - 1],
    ]);

    let mut br = BitReader::new(deflate);
    let mut out = Vec::with_capacity(expected_hint);

    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u32; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_aligned_u16()?;
                let nlen = br.read_aligned_u16()?;
                if len != !nlen {
                    return Err(PngError::Invalid("stored block NLEN mismatch".to_string()));
                }
                for _ in 0..len {
                    out.push(br.read_bits(8)? as u8);
                }
            }
            1 | 2 => {
                let (lit_table, dist_table) = if btype == 1 {
                    fixed_huffman_tables()
                } else {
                    let hlit = br.read_bits(5)? as usize + 257;
                    let hdist = br.read_bits(5)? as usize + 1;
                    let hclen = br.read_bits(4)? as usize + 4;
                    let mut cl_lengths = [0u8; 19];
                    for i in 0..hclen {
                        cl_lengths[CL_ORDER[i]] = br.read_bits(3)? as u8;
                    }
                    let cl_table = HuffmanTable::from_lengths(&cl_lengths)?;
                    let mut all_lengths = Vec::with_capacity(hlit + hdist);
                    while all_lengths.len() < hlit + hdist {
                        let sym = cl_table.decode(&mut br)?;
                        match sym {
                            0..=15 => all_lengths.push(sym as u8),
                            16 => {
                                let prev = *all_lengths.last().ok_or_else(|| {
                                    PngError::Invalid("repeat without previous code".to_string())
                                })?;
                                let repeat = br.read_bits(2)? as usize + 3;
                                all_lengths.resize(all_lengths.len() + repeat, prev);
                            }
                            17 => {
                                let repeat = br.read_bits(3)? as usize + 3;
                                all_lengths.resize(all_lengths.len() + repeat, 0);
                            }
                            18 => {
                                let repeat = br.read_bits(7)? as usize + 11;
                                all_lengths.resize(all_lengths.len() + repeat, 0);
                            }
                            _ => {
                                return Err(PngError::Invalid(
                                    "invalid code-length symbol".to_string(),
                                ));
                            }
                        }
                    }
                    (
                        HuffmanTable::from_lengths(&all_lengths[..hlit])?,
                        HuffmanTable::from_lengths(&all_lengths[hlit..hlit + hdist])?,
                    )
                };

                loop {
                    let sym = lit_table.decode(&mut br)?;
                    match sym {
                        0..=255 => out.push(sym as u8),
                        256 => break,
                        257..=285 => {
                            let l_idx = (sym - 257) as usize;
                            let length = usize::from(LEN_BASE[l_idx])
                                + br.read_bits(LEN_EXTRA[l_idx])? as usize;
                            let d_sym = dist_table.decode(&mut br)? as usize;
                            if d_sym >= 30 {
                                return Err(PngError::Invalid(
                                    "invalid distance symbol".to_string(),
                                ));
                            }
                            let dist = usize::from(DIST_BASE[d_sym])
                                + br.read_bits(DIST_EXTRA[d_sym])? as usize;
                            if dist == 0 || dist > out.len() {
                                return Err(PngError::Invalid(
                                    "deflate back-reference out of range".to_string(),
                                ));
                            }
                            for _ in 0..length {
                                let b = out[out.len() - dist];
                                out.push(b);
                            }
                        }
                        _ => {
                            return Err(PngError::Invalid(
                                "invalid literal/length symbol".to_string(),
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(PngError::Invalid(format!(
                    "reserved deflate block type {btype}"
                )));
            }
        }
        if bfinal != 0 {
            break;
        }
    }

    let actual_adler = adler32(&out);
    if actual_adler != expected_adler {
        return Err(PngError::Invalid(format!(
            "zlib Adler-32 mismatch: expected {expected_adler:#010x}, got {actual_adler:#010x}"
        )));
    }
    Ok(out)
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
        assert!(encoded.starts_with(&PNG_SIGNATURE));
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
        let dir = std::env::temp_dir().join(format!("poise-gross-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frame.png");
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downscale_max_width_preserves_aspect_ratio_and_colors() {
        let mut frame = RgbaFrame::new(160, 80);
        for y in 0..80 {
            for x in 0..160 {
                let px = if x < 80 {
                    [200, 40, 60, 255]
                } else {
                    [30, 180, 220, 255]
                };
                frame.set_pixel(x, y, px);
            }
        }
        let scaled = frame.downscale_max_width(40);
        assert_eq!(scaled.width, 40);
        assert_eq!(scaled.height, 20);
        assert_eq!(scaled.pixel(5, 10), [200, 40, 60, 255]);
        assert_eq!(scaled.pixel(35, 10), [30, 180, 220, 255]);

        // Unchanged when already <= max_width.
        assert_eq!(frame.downscale_max_width(200), frame);
    }
}
