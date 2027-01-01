//! New pixels for the texture of an app that draws in shared memory.
//!
//! `glTexSubImage2D` from Poise's memory makes the driver copy through a buffer of its own while the
//! GPU still reads the texture, and Mesa allocates that anew for each picture of a video. So the
//! pixels go through buffers that are kept: written by the CPU, copied by the GPU, and used again
//! once it is done with them.

use std::time::{Duration, Instant};

use poise_buffer::Fourcc;
use tracing::warn;

use super::textures::sent_as;
use super::{GlDevice, GlTexture, failed, ffi};
use crate::backend::RenderError;
use crate::renderer::PixelRect;

/// Less than this the driver has room for in what it keeps itself.
const SMALL: usize = 64 * 1024;
/// Buffers are made in steps of this, so that damage of about the same size fits the same ones.
const STEP: usize = 256 * 1024;
/// All of them together: three pictures of a 4K screen.
const MOST: usize = 128 * 1024 * 1024;
/// One that was not used for so long goes.
const KEPT: Duration = Duration::from_secs(2);

struct Kept {
    id: u32,
    size: usize,
    /// Signalled when the GPU has read what was written last.
    read: Option<ffi::types::GLsync>,
    used: Instant,
}

impl Kept {
    /// Whether the GPU is done with it.
    unsafe fn is_free(&mut self, gl: &ffi::Gles2) -> bool {
        if let Some(read) = self.read {
            // SAFETY: the fence is of this context, and goes here once.
            unsafe {
                let state = gl.ClientWaitSync(read, 0, 0);
                if state != ffi::ALREADY_SIGNALED && state != ffi::CONDITION_SATISFIED {
                    return false;
                }
                gl.DeleteSync(read);
            }
            self.read = None;
        }
        true
    }
}

/// The buffers of a device. They stay on the thread that made them.
#[derive(Default)]
pub(super) struct Uploads {
    kept: Vec<Kept>,
    made: usize,
    /// Pixels that apps had uploaded since the last frame.
    pixels: u64,
}

impl Uploads {
    fn count(&mut self, bytes: usize) {
        self.pixels += bytes as u64 / 4;
    }
}

impl GlDevice {
    /// How many pixels apps had uploaded since this was asked last.
    pub(crate) fn take_uploaded(&mut self) -> u64 {
        std::mem::take(&mut self.uploads.pixels)
    }

    /// A texture of the picture `pixels` of an app, its rows without padding.
    pub fn upload_for_app(
        &mut self,
        pixels: &[u8],
        fourcc: Fourcc,
        size: (u32, u32),
    ) -> Result<GlTexture, RenderError> {
        self.uploads.count(pixels.len());
        self.upload(pixels, fourcc, size)
    }

    /// Writes the `damage` of `texture`. `data` is the whole picture, its rows without padding.
    pub fn update(
        &mut self,
        texture: &GlTexture,
        data: &[u8],
        damage: &[PixelRect],
    ) -> Result<(), RenderError> {
        let (width, height) = texture.size();
        let row = width as usize * 4;
        if data.len() < row * height as usize {
            return Err(RenderError::Backend("a picture with too few bytes".into()));
        }
        let inside = |&(x, y, w, h): &PixelRect| {
            let (x, y) = (x.min(width), y.min(height));
            (x, y, w.min(width - x), h.min(height - y))
        };
        let parts: Vec<PixelRect> = (damage.iter().map(inside))
            .filter(|(_, _, w, h)| *w > 0 && *h > 0)
            .collect();
        let total: usize = parts.iter().map(|r| r.2 as usize * r.3 as usize * 4).sum();
        self.uploads.count(total);
        let sent = texture.format().and_then(sent_as);
        let Some((_, format, kind)) = sent.filter(|_| !texture.is_from_dmabuf()) else {
            let why = "a texture that takes no pixels".into();
            return Err(RenderError::Backend(why));
        };
        let uploads = &mut self.uploads;
        self.context.use_here().map_err(failed("texture update"))?;
        let gl = &self.gl;
        let (id, eight_bits) = (texture.id(), kind == ffi::UNSIGNED_BYTE);
        if eight_bits
            && total >= SMALL
            && copy_through(gl, uploads, id, format, total, &parts, data, row)
        {
            return Ok(());
        }
        // SAFETY: the context is current, and every part lies in the texture and in `data`.
        unsafe {
            gl.BindTexture(ffi::TEXTURE_2D, id);
            gl.PixelStorei(ffi::UNPACK_ROW_LENGTH, width as i32);
            for (x, y, w, h) in parts.iter().map(|&(x, y, w, h)| (x, y, w as i32, h as i32)) {
                gl.PixelStorei(ffi::UNPACK_SKIP_PIXELS, x as i32);
                gl.PixelStorei(ffi::UNPACK_SKIP_ROWS, y as i32);
                let (x, y, from) = (x as i32, y as i32, data.as_ptr().cast());
                gl.TexSubImage2D(ffi::TEXTURE_2D, 0, x, y, w, h, format, kind, from);
            }
            gl.PixelStorei(ffi::UNPACK_ROW_LENGTH, 0);
            gl.PixelStorei(ffi::UNPACK_SKIP_PIXELS, 0);
            gl.PixelStorei(ffi::UNPACK_SKIP_ROWS, 0);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
        }
        Ok(())
    }

    /// Lets go of the buffers that nothing went through for a while.
    pub fn trim_uploads(&mut self) {
        self.release_older(KEPT);
    }

    /// Lets go of all buffers: nothing plays.
    pub fn release_uploads(&mut self) {
        self.release_older(Duration::ZERO);
    }

    fn release_older(&mut self, age: Duration) {
        let old = |k: &Kept| k.used.elapsed() >= age;
        if !self.uploads.kept.iter().any(old) {
            return;
        }
        let kept = &mut self.uploads.kept;
        let released = self.context.use_here().map(|()| {
            let gl = &self.gl;
            kept.retain(|kept| {
                if !old(kept) {
                    return true;
                }
                // SAFETY: the context is current, and the names are of it. The driver keeps the
                // memory for as long as the GPU still reads it.
                unsafe {
                    if let Some(read) = kept.read {
                        gl.DeleteSync(read);
                    }
                    gl.DeleteBuffers(1, &raw const kept.id);
                }
                false
            });
        });
        if let Err(err) = released {
            warn!("upload buffers are not freed: {err}");
        }
    }
}

/// `false`: no buffer was to be had, and nothing is written.
#[allow(clippy::too_many_arguments)]
fn copy_through(
    gl: &ffi::Gles2,
    uploads: &mut Uploads,
    texture: u32,
    format: u32,
    total: usize,
    parts: &[PixelRect],
    data: &[u8],
    row: usize,
) -> bool {
    const TARGET: u32 = ffi::PIXEL_UNPACK_BUFFER;
    let now = Instant::now();
    let kept = &mut uploads.kept;
    // SAFETY: the context is current, the names are of it, and what is written lies inside the
    // buffer, which the GPU does not read.
    unsafe {
        let fits = |k: &mut Kept| (total..=total * 2 + STEP).contains(&k.size) && k.is_free(gl);
        let at = kept.iter_mut().position(fits).or_else(|| {
            let size = total.next_multiple_of(STEP);
            if kept.iter().map(|k| k.size).sum::<usize>() + size > MOST {
                return None;
            }
            let mut id = 0;
            gl.GenBuffers(1, &raw mut id);
            gl.BindBuffer(TARGET, id);
            gl.BufferData(TARGET, size as isize, std::ptr::null(), ffi::STREAM_DRAW);
            uploads.made += 1;
            kept.push(Kept {
                id,
                size,
                read: None,
                used: now,
            });
            Some(kept.len() - 1)
        });
        let Some(kept) = at.map(|i| &mut kept[i]) else {
            return false;
        };
        gl.BindBuffer(TARGET, kept.id);
        // Without a wait: it is free.
        let how = ffi::MAP_WRITE_BIT | ffi::MAP_UNSYNCHRONIZED_BIT;
        let to = gl.MapBufferRange(TARGET, 0, total as isize, how);
        if to.is_null() {
            gl.BindBuffer(TARGET, 0);
            return false;
        }
        let room = std::slice::from_raw_parts_mut(to.cast::<u8>(), total);
        // Rows of the full width are one piece. The CPU copies a large piece past its caches,
        // which takes half the time of copying its rows.
        let pieces = parts.iter().flat_map(|&(x, y, w, h)| {
            let (x, y) = (x as usize * 4, y as usize);
            let (w, h) = (w as usize * 4, h as usize);
            let (count, len) = if w == row { (1, w * h) } else { (h, w) };
            (y..y + count).map(move |y| (y * row + x, len))
        });
        let mut rest = &mut room[..];
        for (from, len) in pieces {
            let (to, after) = rest.split_at_mut(len);
            to.copy_from_slice(&data[from..from + len]);
            rest = after;
        }
        // What was written can be lost, as when the screen's mode changes.
        let written = gl.UnmapBuffer(TARGET) == ffi::TRUE;
        if written {
            gl.BindTexture(ffi::TEXTURE_2D, texture);
            let mut offset = 0;
            for &(x, y, w, h) in parts {
                gl.TexSubImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    x as i32,
                    y as i32,
                    w as i32,
                    h as i32,
                    format,
                    ffi::UNSIGNED_BYTE,
                    std::ptr::without_provenance(offset),
                );
                offset += w as usize * h as usize * 4;
            }
            gl.BindTexture(ffi::TEXTURE_2D, 0);
            kept.read = Some(gl.FenceSync(ffi::SYNC_GPU_COMMANDS_COMPLETE, 0));
        }
        gl.BindBuffer(TARGET, 0);
        kept.used = now;
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: usize = 256;

    fn picture(shade: u8) -> Vec<u8> {
        (0..SIDE * SIDE)
            .flat_map(|i| [(i % SIDE) as u8, (i / SIDE) as u8, shade, 255])
            .collect()
    }

    #[test]
    fn llvmpipe_a_video_goes_through_the_same_buffers() {
        let mut gl = GlDevice::software().expect("llvmpipe");
        let size = (SIDE as u32, SIDE as u32);
        let texture = gl
            .upload_for_app(&picture(0), Fourcc::Abgr8888, size)
            .expect("upload");
        let all = [(0, 0, size.0, size.1)];
        for shade in 1..=60 {
            gl.update(&texture, &picture(shade), &all).expect("update");
            assert_eq!(gl.read(&texture), picture(shade));
        }
        // An opaque window, as most videos are, with blue first.
        let opaque = gl
            .upload_for_app(&picture(0), Fourcc::Xrgb8888, size)
            .expect("upload");
        gl.update(&opaque, &picture(7), &all).expect("update");
        let mut swapped = picture(7);
        swapped.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        assert_eq!(gl.read(&opaque), swapped);
        let last = gl.uploads.kept.iter().map(|k| k.used).max();

        assert!((1..=3).contains(&gl.uploads.made), "{}", gl.uploads.made);

        // A part of a picture changes that part only, and two parts are two.
        let damage = [(8, 16, 150, 100), (100, 140, 300, 90)];
        gl.update(&texture, &picture(200), &damage).expect("update");
        assert!(gl.uploads.kept.iter().map(|k| k.used).max() > last);
        let now = gl.read(&texture);
        for (i, pixel) in now.chunks_exact(4).enumerate() {
            let at = ((i % SIDE) as u32, (i / SIDE) as u32);
            let inside = (damage.iter())
                .any(|&(x, y, w, h)| (x..x + w).contains(&at.0) && (y..y + h).contains(&at.1));
            assert_eq!(pixel[2], if inside { 200 } else { 60 }, "{at:?}");
            assert_eq!(pixel[..2], [at.0 as u8, at.1 as u8]);
        }

        for k in &mut gl.uploads.kept {
            k.used -= KEPT * 2;
        }
        gl.trim_uploads();
        assert!(gl.uploads.kept.is_empty(), "nothing went through them");
        gl.update(&texture, &picture(1), &all).expect("update");
        gl.trim_uploads();
        assert_eq!(gl.uploads.kept.len(), 1, "it plays");
        gl.release_uploads();
        assert!(gl.uploads.kept.is_empty());
    }
}
