//! New pixels for the texture of an app that draws in shared memory.
//!
//! `glTexSubImage2D` from Poise's memory makes the driver copy through a buffer of its own while the
//! GPU still reads the texture, and Mesa allocates that anew for each picture of a video. So the
//! pixels go through buffers that are kept: written by the CPU, copied by the GPU, and used again
//! once it is done with them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use poise_buffer::Fourcc;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, ffi};
use smithay::backend::renderer::{ImportMem, Texture};
use smithay::utils::{Buffer, Rectangle, Size};
use tracing::warn;

use crate::backend::RenderError;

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

/// The buffers of a renderer, in the user data of its context, with which they go.
#[derive(Default)]
struct Uploads {
    kept: RefCell<Vec<Kept>>,
    made: Cell<usize>,
    /// Pixels that apps had uploaded since the last frame.
    pixels: Cell<u64>,
}

/// The uploads of the context of `renderer`: a handle of its own, as the renderer is lent to
/// `with_context`. They stay on the thread that made them.
fn uploads_of(renderer: &GlesRenderer) -> Option<Rc<Uploads>> {
    let user_data = renderer.egl_context().user_data();
    user_data.insert_if_missing(|| Rc::new(Uploads::default()));
    user_data.get::<Rc<Uploads>>().cloned()
}

fn count(renderer: &GlesRenderer, bytes: usize) {
    if let Some(uploads) = uploads_of(renderer) {
        uploads.pixels.set(uploads.pixels.get() + bytes as u64 / 4);
    }
}

/// How many pixels apps had uploaded since this was asked last.
pub(super) fn take_uploaded(renderer: &GlesRenderer) -> u64 {
    uploads_of(renderer).map_or(0, |u| u.pixels.take())
}

/// A texture of the picture `data` of an app, its rows without padding.
pub fn new_texture(
    renderer: &mut GlesRenderer,
    data: &[u8],
    fourcc: Fourcc,
    size: Size<i32, Buffer>,
) -> Result<GlesTexture, RenderError> {
    count(renderer, data.len());
    renderer
        .import_memory(data, fourcc, size, false)
        .map_err(|e| RenderError::Backend(format!("texture upload: {e}")))
}

/// Write the `damage` of `texture`. `data` is the whole picture, its rows without padding.
pub fn update_texture(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    data: &[u8],
    damage: &[Rectangle<i32, Buffer>],
) -> Result<(), RenderError> {
    let size = texture.size();
    let row = size.w.max(0) as usize * 4;
    if data.len() < row * size.h.max(0) as usize {
        return Err(RenderError::Backend("a picture with too few bytes".into()));
    }
    let all = Rectangle::from_size(size);
    let parts: Vec<_> = (damage.iter())
        .filter_map(|r| r.intersection(all))
        .filter(|r| r.size.w > 0 && r.size.h > 0)
        .collect();
    let bytes = |r: &Rectangle<i32, Buffer>| r.size.w as usize * r.size.h as usize * 4;
    let total: usize = parts.iter().map(bytes).sum();
    count(renderer, total);
    let format = match texture.format() {
        Some(Fourcc::Argb8888 | Fourcc::Xrgb8888) => Some(ffi::BGRA_EXT),
        Some(Fourcc::Abgr8888 | Fourcc::Xbgr8888) => Some(ffi::RGBA),
        _ => None,
    };
    if let Some(format) = format
        && total >= SMALL
        // Smithay keeps the fences by which another context would wait.
        && !renderer.egl_context().is_shared()
        && copy_through(renderer, texture.tex_id(), format, total, &parts, data, row)?
    {
        return Ok(());
    }
    for part in parts {
        renderer
            .update_memory(texture, data, part)
            .map_err(|e| RenderError::Backend(format!("texture update: {e}")))?;
    }
    Ok(())
}

/// `false`: no buffer was to be had, and nothing is written.
fn copy_through(
    renderer: &mut GlesRenderer,
    texture: u32,
    format: u32,
    total: usize,
    parts: &[Rectangle<i32, Buffer>],
    data: &[u8],
    row: usize,
) -> Result<bool, RenderError> {
    const TARGET: u32 = ffi::PIXEL_UNPACK_BUFFER;
    let now = Instant::now();
    let written = with_uploads(renderer, |gl, uploads| {
        let mut kept = uploads.kept.borrow_mut();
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
                uploads.made.set(uploads.made.get() + 1);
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
            let pieces = parts.iter().flat_map(|r| {
                let (x, y) = (r.loc.x as usize * 4, r.loc.y as usize);
                let (w, h) = (r.size.w as usize * 4, r.size.h as usize);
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
                for r in parts {
                    gl.TexSubImage2D(
                        ffi::TEXTURE_2D,
                        0,
                        r.loc.x,
                        r.loc.y,
                        r.size.w,
                        r.size.h,
                        format,
                        ffi::UNSIGNED_BYTE,
                        std::ptr::without_provenance(offset),
                    );
                    offset += r.size.w as usize * r.size.h as usize * 4;
                }
                gl.BindTexture(ffi::TEXTURE_2D, 0);
                kept.read = Some(gl.FenceSync(ffi::SYNC_GPU_COMMANDS_COMPLETE, 0));
            }
            gl.BindBuffer(TARGET, 0);
            kept.used = now;
            written
        }
    })?;
    Ok(written.unwrap_or(false))
}

/// Let go of the buffers that nothing went through for a while.
pub fn trim_uploads(renderer: &mut GlesRenderer) {
    release_older(renderer, KEPT);
}

/// Let go of all buffers: nothing plays.
pub fn release_uploads(renderer: &mut GlesRenderer) {
    release_older(renderer, Duration::ZERO);
}

fn release_older(renderer: &mut GlesRenderer, age: Duration) {
    let old = |k: &Kept| k.used.elapsed() >= age;
    let user_data = renderer.egl_context().user_data();
    let any = (user_data.get::<Rc<Uploads>>()).is_some_and(|u| u.kept.borrow().iter().any(old));
    if !any {
        return;
    }
    let released = with_uploads(renderer, |gl, uploads| {
        uploads.kept.borrow_mut().retain(|kept| {
            if !old(kept) {
                return true;
            }
            // SAFETY: the context is current, and the names are of it. The driver keeps the memory
            // for as long as the GPU still reads it.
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

fn with_uploads<R>(
    renderer: &mut GlesRenderer,
    f: impl FnOnce(&ffi::Gles2, &Uploads) -> R,
) -> Result<Option<R>, RenderError> {
    let Some(uploads) = uploads_of(renderer) else {
        return Ok(None);
    };
    renderer
        .with_context(|gl| Some(f(gl, &uploads)))
        .map_err(|e| RenderError::Backend(format!("texture update: {e}")))
}

#[cfg(test)]
mod tests {
    use smithay::backend::renderer::ExportMem;

    use super::*;
    use crate::gles::OffscreenGlesRenderer;

    const SIDE: usize = 256;

    fn picture(shade: u8) -> Vec<u8> {
        (0..SIDE * SIDE)
            .flat_map(|i| [(i % SIDE) as u8, (i / SIDE) as u8, shade, 255])
            .collect()
    }

    fn read(renderer: &mut GlesRenderer, texture: &GlesTexture) -> Vec<u8> {
        let all = Rectangle::from_size(texture.size());
        let copy = renderer
            .copy_texture(texture, all, Fourcc::Abgr8888)
            .expect("copy");
        renderer.map_texture(&copy).expect("map").to_vec()
    }

    #[test]
    fn llvmpipe_a_video_goes_through_the_same_buffers() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(16, 16).expect("llvmpipe");
        let renderer = &mut offscreen.renderer;
        let size = (SIDE as i32, SIDE as i32);
        let texture = renderer
            .import_memory(&picture(0), Fourcc::Abgr8888, size.into(), false)
            .expect("import");
        let all = [Rectangle::from_size(size.into())];
        for shade in 1..=60 {
            update_texture(renderer, &texture, &picture(shade), &all).expect("update");
            assert_eq!(read(renderer, &texture), picture(shade));
        }
        let uploads = |r: &GlesRenderer| {
            let u = r.egl_context().user_data().get::<Rc<Uploads>>();
            u.cloned().expect("used")
        };
        // An opaque window, as most videos are, with blue first.
        let opaque = renderer
            .import_memory(&picture(0), Fourcc::Xrgb8888, size.into(), false)
            .expect("import");
        update_texture(renderer, &opaque, &picture(7), &all).expect("update");
        let mut swapped = picture(7);
        swapped.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        assert_eq!(read(renderer, &opaque), swapped);
        let kept = uploads(renderer);
        let last = kept.kept.borrow().iter().map(|k| k.used).max();

        assert!((1..=3).contains(&kept.made.get()), "{}", kept.made.get());

        // A part of a picture changes that part only, and two parts are two.
        let part = |x, y, w, h| Rectangle::new((x, y).into(), (w, h).into());
        let damage = [part(8, 16, 150, 100), part(100, 140, 300, 90)];
        update_texture(renderer, &texture, &picture(200), &damage).expect("update");
        assert!(kept.kept.borrow().iter().map(|k| k.used).max() > last);
        let now = read(renderer, &texture);
        for (i, pixel) in now.chunks_exact(4).enumerate() {
            let at = ((i % SIDE) as i32, (i / SIDE) as i32);
            let inside = damage.iter().any(|r| r.contains(at));
            assert_eq!(pixel[2], if inside { 200 } else { 60 }, "{at:?}");
            assert_eq!(pixel[..2], [at.0 as u8, at.1 as u8]);
        }

        for k in kept.kept.borrow_mut().iter_mut() {
            k.used -= KEPT * 2;
        }
        trim_uploads(renderer);
        assert!(kept.kept.borrow().is_empty(), "nothing went through them");
        update_texture(renderer, &texture, &picture(1), &all).expect("update");
        trim_uploads(renderer);
        assert_eq!(kept.kept.borrow().len(), 1, "it plays");
        release_uploads(renderer);
        assert!(kept.kept.borrow().is_empty());
    }
}
