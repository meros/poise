//! Pure-Rust compositor-native perceptual hashing (`dhash64`) and tile-based RGBA8 visual differ.
//!
//! Strict dependency quarantine: ZERO image-crate, GPU, Wayland, or Smithay dependencies.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

/// Default square tile dimension (in pixels) used by [`diff_rgba_frames`].
pub const DEFAULT_DIFF_TILE_SIZE: u32 = 32;

/// Owned RGBA8 framebuffer passed to pure-Rust visual diff routines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaBuffer {
    #[must_use]
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Self {
        Self {
            width,
            height,
            data,
        }
    }

    #[must_use]
    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut data = Vec::with_capacity(count.saturating_mul(4));
        for _ in 0..count {
            data.extend_from_slice(&rgba);
        }
        Self {
            width,
            height,
            data,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.data.is_empty()
    }

    #[must_use]
    pub fn expected_len(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }
}

/// Structured result of comparing two RGBA8 frames with [`diff_rgba_frames`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualDiff {
    pub prev_hash: String,
    pub next_hash: String,
    pub hamming_distance: u32,
    pub changed_pixel_ratio: f32,
    pub dirty_regions: Vec<Rect>,
    pub prev_width: u32,
    pub prev_height: u32,
    pub next_width: u32,
    pub next_height: u32,
}

/// Format a 64-bit perceptual difference hash as a fixed-width 16-char lowercase hex string.
#[must_use]
pub fn format_dhash64(hash: u64) -> String {
    format!("{hash:016x}")
}

/// Parse a hex `dhash64` string (with optional `0x` prefix).
pub fn parse_dhash64(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.is_empty() || hex.len() > 16 {
        return Err(format!(
            "invalid dhash64 `{raw}` (expected 1..=16 hexadecimal digits)"
        ));
    }
    u64::from_str_radix(hex, 16)
        .map_err(|_| format!("invalid dhash64 `{raw}` (non-hexadecimal characters)"))
}

/// Compute the Hamming distance (differing bit count, `0..=64`) between two `dhash64` values.
#[must_use]
pub const fn dhash_hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

#[inline]
const fn gray_code(v: u8) -> u8 {
    v ^ (v >> 1)
}

/// Compute a fast, deterministic 64-bit perceptual difference hash (`dhash64`) over an RGBA8 frame.
///
/// Uses a 9×7 area-averaged luminance grid producing 56 horizontal difference bits (bits `8..64`)
/// paired with an 8-bit Gray-coded quantized mean-RGB signature (bits `0..8`) so that:
/// - Identical frames always hash identically (`hamming_distance == 0`).
/// - Structural or localized luminance edits flip gradient bits proportionally.
/// - Uniform solid-color transitions (e.g. blank black → blank white) still produce distinct hashes
///   while preserving 1-bit Gray-code monotonicity for small brightness changes.
#[must_use]
pub fn compute_dhash64(width: u32, height: u32, rgba: &[u8]) -> u64 {
    if width == 0 || height == 0 {
        return 0;
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected {
        return 0;
    }

    const GRID_W: usize = 9;
    const GRID_H: usize = 7;

    let mut cell_luma_sum = [0u64; GRID_W * GRID_H];
    let mut cell_count = [0u64; GRID_W * GRID_H];
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;

    let w = width as usize;
    let h = height as usize;

    // Sample cleanly across the full frame; stride-subsample ultra-high-res frames to stay O(100K)
    // while keeping full precision for typical window sizes.
    let step_x = (w / 256).max(1);
    let step_y = (h / 256).max(1);
    let mut sampled: u64 = 0;

    let mut y = 0usize;
    while y < h {
        let gy = (y * GRID_H) / h;
        let row_offset = y * w * 4;
        let mut x = 0usize;
        while x < w {
            let gx = (x * GRID_W) / w;
            let idx = row_offset + x * 4;
            let r = u64::from(rgba[idx]);
            let g = u64::from(rgba[idx + 1]);
            let b = u64::from(rgba[idx + 2]);
            // BT.601 integer luma approximation scaled by 256 for sub-unit precision.
            let luma = 77 * r + 150 * g + 29 * b;
            let cell = gy * GRID_W + gx;
            cell_luma_sum[cell] += luma;
            cell_count[cell] += 1;
            sum_r += r;
            sum_g += g;
            sum_b += b;
            sampled += 1;
            x += step_x;
        }
        y += step_y;
    }

    // Fallback for tiny images (< 9px wide or < 7px tall) where some cells received 0 samples.
    let mut cell_luma = [0u64; GRID_W * GRID_H];
    for gy in 0..GRID_H {
        let sy = ((gy * h) / GRID_H).min(h - 1);
        for gx in 0..GRID_W {
            let cell = gy * GRID_W + gx;
            if let Some(avg) = cell_luma_sum[cell].checked_div(cell_count[cell]) {
                cell_luma[cell] = avg;
            } else {
                let sx = ((gx * w) / GRID_W).min(w - 1);
                let idx = (sy * w + sx) * 4;
                cell_luma[cell] = 77 * u64::from(rgba[idx])
                    + 150 * u64::from(rgba[idx + 1])
                    + 29 * u64::from(rgba[idx + 2]);
            }
        }
    }

    let mut hash: u64 = 0;
    let mut bit: u32 = 8;
    for gy in 0..GRID_H {
        for gx in 0..(GRID_W - 1) {
            let left = cell_luma[gy * GRID_W + gx];
            let right = cell_luma[gy * GRID_W + gx + 1];
            if left > right {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }

    // Pack 8-bit Gray-coded mean RGB signature into bits 0..8.
    let denom = sampled.max(1);
    let mean_r = ((sum_r / denom) >> 5) as u8; // 0..8 (3 bits)
    let mean_g = ((sum_g / denom) >> 5) as u8; // 0..8 (3 bits)
    let mean_b = ((sum_b / denom) >> 6) as u8; // 0..4 (2 bits)
    let color_sig = u64::from(gray_code(mean_r & 0x07) << 5)
        | u64::from(gray_code(mean_g & 0x07) << 2)
        | u64::from(gray_code(mean_b & 0x03));
    hash |= color_sig;

    hash
}

/// Compare two RGBA8 frames using tile-based bounding-box change detection and `dhash64`.
///
/// Returns exact changed-pixel ratio in `[0.0, 1.0]`, coalesced bounding rects strictly inside
/// `[0.0, next.width] × [0.0, next.height]`, and perceptual hashes + Hamming distance.
#[must_use]
pub fn diff_rgba_frames(prev: &RgbaBuffer, next: &RgbaBuffer, tile_size: u32) -> VisualDiff {
    let tile = if tile_size == 0 {
        DEFAULT_DIFF_TILE_SIZE
    } else {
        tile_size
    };

    let prev_h = compute_dhash64(prev.width, prev.height, &prev.data);
    let next_h = compute_dhash64(next.width, next.height, &next.data);
    let hamming_distance = dhash_hamming_distance(prev_h, next_h);

    if next.is_empty() || next.data.len() < next.expected_len() {
        let ratio = if prev.is_empty() { 0.0 } else { 1.0 };
        return VisualDiff {
            prev_hash: format_dhash64(prev_h),
            next_hash: format_dhash64(next_h),
            hamming_distance,
            changed_pixel_ratio: ratio,
            dirty_regions: Vec::new(),
            prev_width: prev.width,
            prev_height: prev.height,
            next_width: next.width,
            next_height: next.height,
        };
    }

    if prev.is_empty() || prev.data.len() < prev.expected_len() {
        return VisualDiff {
            prev_hash: format_dhash64(prev_h),
            next_hash: format_dhash64(next_h),
            hamming_distance,
            changed_pixel_ratio: 1.0,
            dirty_regions: vec![Rect::new(0.0, 0.0, next.width as f32, next.height as f32)],
            prev_width: prev.width,
            prev_height: prev.height,
            next_width: next.width,
            next_height: next.height,
        };
    }

    let nw = next.width;
    let nh = next.height;
    let pw = prev.width;
    let ph = prev.height;

    let mut changed_pixels: u64 = 0;
    let mut raw_rects: Vec<Rect> = Vec::new();

    let mut ty = 0u32;
    while ty < nh {
        let y_end = (ty + tile).min(nh);
        let mut row_rects: Vec<Rect> = Vec::new();

        let mut tx = 0u32;
        while tx < nw {
            let x_end = (tx + tile).min(nw);
            let mut min_x = u32::MAX;
            let mut min_y = u32::MAX;
            let mut max_x = 0u32;
            let mut max_y = 0u32;
            let mut tile_dirty = false;

            for y in ty..y_end {
                let next_row = (y as usize) * (nw as usize) * 4;
                if y >= ph {
                    let span = u64::from(x_end - tx);
                    changed_pixels += span;
                    tile_dirty = true;
                    min_x = min_x.min(tx);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x_end - 1);
                    max_y = max_y.max(y);
                    continue;
                }
                let prev_row = (y as usize) * (pw as usize) * 4;
                for x in tx..x_end {
                    let pixel_changed = if x >= pw {
                        true
                    } else {
                        let ni = next_row + (x as usize) * 4;
                        let pi = prev_row + (x as usize) * 4;
                        next.data[ni..ni + 4] != prev.data[pi..pi + 4]
                    };
                    if pixel_changed {
                        changed_pixels += 1;
                        tile_dirty = true;
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                }
            }

            if tile_dirty {
                let rect = Rect::new(
                    min_x as f32,
                    min_y as f32,
                    (max_x - min_x + 1) as f32,
                    (max_y - min_y + 1) as f32,
                );
                // Coalesce horizontally adjacent dirty rects with matching vertical spans.
                if let Some(last) = row_rects.last_mut()
                    && (last.y - rect.y).abs() < 0.5
                    && (last.h - rect.h).abs() < 0.5
                    && (last.right() - rect.x).abs() <= 1.0
                {
                    last.w = rect.right() - last.x;
                } else {
                    row_rects.push(rect);
                }
            }

            tx += tile;
        }

        // Coalesce vertically adjacent rects with identical x/w.
        for rect in row_rects {
            if let Some(prev_rect) = raw_rects.iter_mut().rev().find(|r| {
                (r.x - rect.x).abs() < 0.5
                    && (r.w - rect.w).abs() < 0.5
                    && (r.bottom() - rect.y).abs() <= 1.0
            }) {
                prev_rect.h = rect.bottom() - prev_rect.y;
            } else {
                raw_rects.push(rect);
            }
        }

        ty += tile;
    }

    let total_pixels = (u64::from(nw) * u64::from(nh)).max(1);
    let changed_pixel_ratio =
        ((changed_pixels as f64) / (total_pixels as f64)).clamp(0.0, 1.0) as f32;

    VisualDiff {
        prev_hash: format_dhash64(prev_h),
        next_hash: format_dhash64(next_h),
        hamming_distance,
        changed_pixel_ratio,
        dirty_regions: raw_rects,
        prev_width: prev.width,
        prev_height: prev.height,
        next_width: next.width,
        next_height: next.height,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn paint_rect(buf: &mut RgbaBuffer, x0: u32, y0: u32, rw: u32, rh: u32, rgba: [u8; 4]) {
        for y in y0..(y0 + rh).min(buf.height) {
            for x in x0..(x0 + rw).min(buf.width) {
                let idx = ((y as usize) * (buf.width as usize) + (x as usize)) * 4;
                buf.data[idx..idx + 4].copy_from_slice(&rgba);
            }
        }
    }

    #[test]
    fn identical_frames_yield_zero_diff_and_matching_dhash() {
        let mut frame = RgbaBuffer::solid(128, 96, [30, 60, 110, 255]);
        paint_rect(&mut frame, 16, 16, 40, 32, [220, 180, 40, 255]);
        let clone = frame.clone();

        let diff = diff_rgba_frames(&frame, &clone, 16);
        assert_eq!(diff.prev_hash, diff.next_hash);
        assert_eq!(diff.hamming_distance, 0);
        assert_eq!(diff.changed_pixel_ratio, 0.0);
        assert!(diff.dirty_regions.is_empty());
    }

    #[test]
    fn localized_edit_produces_accurate_dirty_region_and_updated_hash() {
        let prev = RgbaBuffer::solid(128, 96, [20, 40, 80, 255]);
        let mut next = prev.clone();
        paint_rect(&mut next, 32, 24, 24, 16, [245, 220, 60, 255]);

        let diff = diff_rgba_frames(&prev, &next, 16);
        assert_ne!(diff.prev_hash, diff.next_hash);
        assert!(diff.hamming_distance > 0);
        let expected_ratio = (24.0 * 16.0) / (128.0 * 96.0);
        assert!((diff.changed_pixel_ratio - expected_ratio).abs() < 1e-5);
        assert!(!diff.dirty_regions.is_empty());

        // Every dirty rect stays inside frame bounds and covers the edited box.
        for r in &diff.dirty_regions {
            assert!(r.x >= 0.0 && r.y >= 0.0);
            assert!(r.right() <= 128.0 && r.bottom() <= 96.0);
            assert!(r.w > 0.0 && r.h > 0.0);
        }
        // Check corners of edited rectangle are covered.
        for (px, py) in [(32.5, 24.5), (55.5, 24.5), (32.5, 39.5), (55.5, 39.5)] {
            assert!(
                diff.dirty_regions
                    .iter()
                    .any(|r| r.contains(poise_math::Point::new(px, py))),
                "edited pixel ({px}, {py}) not covered by {:?}",
                diff.dirty_regions
            );
        }
    }

    #[test]
    fn solid_color_shift_changes_dhash64() {
        let dark = RgbaBuffer::solid(64, 64, [10, 15, 20, 255]);
        let light = RgbaBuffer::solid(64, 64, [240, 235, 230, 255]);
        let h_dark = compute_dhash64(dark.width, dark.height, &dark.data);
        let h_light = compute_dhash64(light.width, light.height, &light.data);
        assert_ne!(h_dark, h_light);
        assert!(dhash_hamming_distance(h_dark, h_light) > 0);
    }

    #[test]
    fn dhash64_hex_roundtrip() {
        for val in [0u64, 1, 0x0123_4567_89ab_cdef, u64::MAX] {
            let s = format_dhash64(val);
            assert_eq!(s.len(), 16);
            assert_eq!(parse_dhash64(&s).unwrap(), val);
            assert_eq!(parse_dhash64(&format!("0x{s}")).unwrap(), val);
        }
        assert!(parse_dhash64("").is_err());
        assert!(parse_dhash64("zzzz").is_err());
        assert!(parse_dhash64("1234567890abcdef0").is_err());
    }

    proptest! {
        #[test]
        fn prop_identical_frames_have_zero_diff(
            w in 1u32..48,
            h in 1u32..48,
            r in any::<u8>(),
            g in any::<u8>(),
            b in any::<u8>(),
            tile in 1u32..32,
        ) {
            let mut buf = RgbaBuffer::solid(w, h, [r, g, b, 255]);
            // Inject deterministic pixel variation so hash exercises non-trivial gradients too.
            for y in 0..h {
                for x in 0..w {
                    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                    buf.data[idx] = buf.data[idx].wrapping_add((x & 0xff) as u8);
                    buf.data[idx + 1] = buf.data[idx + 1].wrapping_add((y & 0xff) as u8);
                }
            }
            let diff = diff_rgba_frames(&buf, &buf, tile);
            prop_assert_eq!(diff.changed_pixel_ratio, 0.0);
            prop_assert_eq!(diff.hamming_distance, 0);
            prop_assert!(diff.dirty_regions.is_empty());
        }

        #[test]
        fn prop_localized_edit_yields_in_bounds_covering_dirty_regions(
            w in 8u32..64,
            h in 8u32..64,
            ex in 0u32..64,
            ey in 0u32..64,
            ew in 1u32..16,
            eh in 1u32..16,
            tile in 4u32..24,
        ) {
            let x0 = ex % w;
            let y0 = ey % h;
            let rw = ew.min(w - x0).max(1);
            let rh = eh.min(h - y0).max(1);

            let prev = RgbaBuffer::solid(w, h, [10, 20, 30, 255]);
            let mut next = prev.clone();
            paint_rect(&mut next, x0, y0, rw, rh, [240, 120, 60, 255]);

            let diff = diff_rgba_frames(&prev, &next, tile);
            let expected_ratio = (f64::from(rw) * f64::from(rh)) / (f64::from(w) * f64::from(h));
            prop_assert!(diff.changed_pixel_ratio > 0.0);
            prop_assert!((f64::from(diff.changed_pixel_ratio) - expected_ratio).abs() < 1e-4);
            prop_assert!(!diff.dirty_regions.is_empty());

            for rect in &diff.dirty_regions {
                prop_assert!(rect.x >= 0.0 && rect.y >= 0.0);
                prop_assert!(rect.right() <= w as f32 + 1e-4);
                prop_assert!(rect.bottom() <= h as f32 + 1e-4);
                prop_assert!(rect.w > 0.0 && rect.h > 0.0);
            }

            // Every edited pixel center must be covered by at least one dirty rect.
            for py in y0..(y0 + rh) {
                for px in x0..(x0 + rw) {
                    let pt = poise_math::Point::new(px as f32 + 0.5, py as f32 + 0.5);
                    prop_assert!(
                        diff.dirty_regions.iter().any(|r| r.contains(pt)),
                        "edited pixel ({px}, {py}) not covered by {:?}",
                        diff.dirty_regions
                    );
                }
            }
        }
    }
}
