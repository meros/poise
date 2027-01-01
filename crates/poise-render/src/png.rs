//! A picture in memory, and how it is written as a PNG: `Sub` filtering and a small deflate
//! (fixed Huffman, runs only). Reading and comparing pictures is for tests: `poise-golden`.

use std::path::Path;

use thiserror::Error;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Debug, Error)]
pub enum PngError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid PNG data: {0}")]
    Invalid(String),
}

/// Top-down 8-bit RGBA framebuffer (`data.len() == width * height * 4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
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

    #[inline]
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x}, {y}) out of bounds for {}x{}",
            self.width,
            self.height
        );
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let p = &self.data[idx..idx + 4];
        [p[0], p[1], p[2], p[3]]
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
            self.data[idx..idx + 4].copy_from_slice(&rgba);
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

#[cfg(test)]
mod tests {
    use super::*;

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
