//! The pictures of clients on the GPU: importing, uploading and letting go of them.

use std::cell::Cell;
use std::collections::HashMap;
use std::hash::Hash;
use std::os::fd::AsFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ash::vk;
use poise_buffer::format::is_yuv;
use poise_buffer::{Dmabuf, Fence, Fourcc};
use poise_math::{Rect, YuvCoding};

use super::device::{Device, Image, ImageKind};
use super::dmabuf::Use;
use super::pyramids::disjoint;
use super::recorder::Recorder;
use super::{ClientBuffer, VulkanRenderBackend, dmabuf};
use crate::backend::RenderError;
use crate::memory::ClientTextureMemory;
use crate::vulkan::Resources;

/// A client buffer on the GPU.
pub(super) struct Texture {
    pub(super) image: Rc<Image>,
    pub(super) opaque: bool,
    /// The first row in memory is the bottom one.
    pub(super) y_inverted: bool,
    /// A dmabuf that may still be written to: no submission has waited for its client yet.
    pub(super) unsynced: Cell<bool>,
    /// An RGB copy of a YUV buffer, for the shaders that cannot sample it.
    pub(super) rgb: Option<Image>,
    /// When a frame last showed it, or it came. Only of a dmabuf.
    pub(super) shown: Cell<Option<Instant>>,
    /// The next frame that shows it copies it to `rgb`, which takes its place.
    pub(super) takes_over: bool,
}

impl Texture {
    fn new(image: Image, opaque: bool) -> Self {
        Self {
            image: Rc::new(image),
            opaque,
            y_inverted: false,
            unsynced: Cell::new(false),
            rgb: None,
            shown: Cell::new(None),
            takes_over: false,
        }
    }

    /// The image every shader can sample, and whether its first row is the bottom one.
    pub(super) fn rgb(&self) -> (&Image, i32) {
        match &self.rgb {
            // Drawn here, so its rows run as those of every target.
            Some(copy) => (copy, 1),
            None => (&self.image, i32::from(self.y_inverted)),
        }
    }

    /// The fence of the client that may still draw into it. Later submissions come after the one
    /// that waits, so this is asked once.
    pub(super) fn wait(&self) -> Option<Fence> {
        let fd = self.image.dmabuf.as_ref()?;
        self.unsynced
            .replace(false)
            .then(|| dmabuf::fence_before(fd.as_fd(), Use::Read))
            .flatten()
    }

    /// The size of the whole buffer.
    pub(super) fn texels(&self) -> [f32; 2] {
        [self.image.width as f32, self.image.height as f32]
    }

    /// `(u0, v0, u_span, v_span)` of a crop in buffer pixels, the whole buffer for `None`.
    pub(super) fn source_uv(&self, src: Option<Rect>) -> [f32; 4] {
        let (w, h) = (self.image.width as f32, self.image.height as f32);
        match src {
            Some(r) if r.w > 0.0 && r.h > 0.0 => {
                [r.x / w, r.y / h, r.w / w, r.h / h].map(|v| v.clamp(0.0, 1.0))
            }
            _ => [0.0, 0.0, 1.0, 1.0],
        }
    }
}

/// What small copies were made with, kept for the next ones: a video needs a new copy for each of
/// its pictures, and making its images took longer than drawing them.
#[derive(Default)]
pub(super) struct SpareImages(pub(super) Vec<(Image, Instant)>);

impl SpareImages {
    /// One with those properties. What it holds is not known.
    pub(super) fn take(
        &mut self,
        dev: &Device,
        (width, height): (u32, u32),
        format: vk::Format,
        kind: ImageKind,
    ) -> Result<Image, RenderError> {
        let fits = |(i, _): &(Image, Instant)| {
            (i.width, i.height, i.format, i.kind) == (width, height, format, kind)
        };
        match self.0.iter().position(fits) {
            Some(at) => Ok(self.0.swap_remove(at).0),
            None => dev.create_image(width, height, format, kind),
        }
    }

    pub(super) fn give(&mut self, images: impl IntoIterator<Item = Image>, now: Instant) {
        self.0.extend(images.into_iter().map(|image| (image, now)));
    }
}

impl VulkanRenderBackend {
    /// Shows a client's dmabuf as `buffer_id`. Every commit has its own id, also of a buffer that
    /// was here before. Nothing is copied, so the client must not get the buffer back before the
    /// last frame that shows it is done. `coding` is for video, RGB has no use for it.
    pub fn import_dmabuf(
        &mut self,
        buffer_id: u64,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<(), RenderError> {
        let now = self.now();
        let coding = if is_yuv(dmabuf.format().code) {
            coding
        } else {
            YuvCoding::default()
        };
        let key = (dmabuf.weak(), coding);
        let dev = &self.dev;
        let res = self.res.as_mut().expect("resources live until drop");
        let image = if let Some(known) = res.dmabufs.get_mut(&key) {
            known.used = now;
            Rc::clone(&known.image)
        } else {
            let image = dmabuf::import(dev, dmabuf, coding, false)?;
            let image = Rc::new(image);
            let buffer = ClientBuffer {
                image: Rc::clone(&image),
                used: now,
            };
            res.dmabufs.insert(key, buffer);
            image
        };
        let texture = Texture {
            image,
            opaque,
            y_inverted: dmabuf.y_inverted(),
            unsynced: Cell::new(true),
            rgb: None,
            shown: Cell::new(Some(now)),
            takes_over: false,
        };
        self.set_texture(buffer_id, texture);
        Ok(())
    }

    /// Uploads parts of a `wl_shm` buffer, `stride` bytes a row, into the texture of `buffer_id`.
    /// Without such a texture of that size and format, or with no `damage`, it uploads all of it.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_shm(
        &mut self,
        buffer_id: u64,
        fourcc: Fourcc,
        (width, height): (u32, u32),
        stride: usize,
        pixels: &[u8],
        damage: &[(u32, u32, u32, u32)],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let format = dmabuf::shm_format(fourcc).ok_or_else(|| {
            RenderError::Backend(format!("no upload for the pixel format {fourcc}"))
        })?;
        let row = width as usize * 4;
        let needed = stride
            .checked_mul((height as usize).saturating_sub(1))
            .and_then(|n| n.checked_add(row));
        if width == 0 || height == 0 || stride < row || needed.is_none_or(|n| pixels.len() < n) {
            return Err(RenderError::Backend(format!(
                "{} bytes are too few for {width}x{height} with {stride} bytes a row",
                pixels.len()
            )));
        }
        let have = self.res_mut().textures.get(&buffer_id).is_some_and(|t| {
            (t.image.width, t.image.height, t.image.format) == (width, height, format)
                && t.image.dmabuf.is_none()
        });
        let parts = if have && !damage.is_empty() {
            disjoint(damage, (width, height))
        } else {
            vec![(0, 0, width, height)]
        };
        if !have {
            let image = self
                .dev
                .create_image(width, height, format, ImageKind::Texture)?;
            self.set_texture(buffer_id, Texture::new(image, opaque));
        } else if parts.is_empty() {
            return Ok(());
        }
        let pixels_of = |&(_, _, w, h): &(u32, u32, u32, u32)| u64::from(w) * u64::from(h);
        self.uploaded += parts.iter().map(pixels_of).sum::<u64>();
        let dev = &self.dev;
        let Resources {
            recorder, textures, ..
        } = self.res.as_mut().expect("resources live until drop");
        let texture = textures.get_mut(&buffer_id).expect("made above");
        texture.opaque = opaque;
        let done = recorder.with_uploads(dev, |rec| {
            rec.upload_rows(dev, &texture.image, &parts, |(x, y, w, h)| {
                let (x, w) = (x as usize * 4, w as usize * 4);
                (y as usize..(y + h) as usize)
                    .map(move |line| &pixels[line * stride + x..line * stride + x + w])
            })
        });
        if done.is_err() {
            // Half an upload must not be shown.
            self.remove_texture(buffer_id);
        }
        done
    }

    /// Uploads an 8-bit RGBA client buffer, replacing the texture `buffer_id` had.
    pub fn import_rgba8(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let image = self.upload(width, height, vk::Format::R8G8B8A8_UNORM, 4, rgba)?;
        self.set_texture(buffer_id, Texture::new(image, opaque));
        Ok(())
    }

    /// Uploads a float RGBA client buffer (PQ, HLG or scRGB), replacing what `buffer_id` had.
    pub fn import_rgba32f(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba_f32: &[f32],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let bytes: Vec<u8> = rgba_f32.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let image = self.upload(width, height, vk::Format::R32G32B32A32_SFLOAT, 16, &bytes)?;
        self.set_texture(buffer_id, Texture::new(image, opaque));
        Ok(())
    }

    /// The picture behind all windows, as RGBA pixels, or none.
    pub fn set_wallpaper_rgba(
        &mut self,
        wallpaper: Option<(u32, u32, &[u8])>,
    ) -> Result<(), RenderError> {
        let texture = match wallpaper {
            None => None,
            Some((w, h, rgba)) => Some(Texture::new(
                self.upload(w, h, vk::Format::R8G8B8A8_UNORM, 4, rgba)?,
                true,
            )),
        };
        let res = self.res_mut();
        res.wallpaper_id += 1;
        let old = std::mem::replace(&mut res.wallpaper, texture);
        self.free_texture(old);
        Ok(())
    }

    /// The pointer to draw where a frame has one and no client's buffer for it: RGBA pixels with
    /// premultiplied alpha, or none.
    pub fn set_cursor_rgba(
        &mut self,
        cursor: Option<(u32, u32, &[u8])>,
    ) -> Result<(), RenderError> {
        let texture = match cursor {
            None => None,
            Some((w, h, rgba)) => Some(Texture::new(
                self.upload(w, h, vk::Format::R8G8B8A8_UNORM, 4, rgba)?,
                false,
            )),
        };
        let old = std::mem::replace(&mut self.res_mut().cursor, texture);
        self.free_texture(old);
        Ok(())
    }

    fn set_texture(&mut self, buffer_id: u64, texture: Texture) {
        self.remove_texture(buffer_id);
        self.res_mut().textures.insert(buffer_id, texture);
    }

    fn upload(
        &mut self,
        width: u32,
        height: u32,
        format: vk::Format,
        pixel_bytes: usize,
        pixels: &[u8],
    ) -> Result<Image, RenderError> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(pixel_bytes);
        if pixels.len() != expected || expected == 0 {
            return Err(RenderError::Backend(format!(
                "a {width}x{height} buffer needs {expected} bytes, got {}",
                pixels.len()
            )));
        }
        let res = self.res.as_mut().expect("resources live until drop");
        upload_new(
            &self.dev,
            &mut res.recorder,
            (width, height),
            format,
            pixels,
        )
    }

    /// The next frame that shows the dmabuf `buffer_id` copies it, and later frames draw the copy.
    /// So the client may have the buffer back when the GPU is done with that frame.
    pub fn take_over(&mut self, buffer_id: u64) {
        if let Some(texture) = self.res_mut().textures.get_mut(&buffer_id) {
            texture.takes_over = texture.image.dmabuf.is_some();
        }
    }

    /// A frame that showed the dmabufs `shown` is on its way: those that it copied to keep are
    /// their copies from now on.
    pub(super) fn let_go_of_copied(&mut self, shown: &[u64]) {
        let mut old = Vec::new();
        for id in shown {
            if let Some(texture) = self.res_mut().textures.get_mut(id)
                && texture.takes_over
                && let Some(copy) = texture.rgb.take()
            {
                let copy = Texture {
                    // Drawn here, so its rows run as those of every target.
                    y_inverted: true,
                    ..Texture::new(copy, texture.opaque)
                };
                old.push(std::mem::replace(texture, copy));
            }
        }
        for texture in old {
            self.free_texture(Some(texture));
        }
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        let res = self.res_mut();
        let old = res.textures.remove(&buffer_id);
        self.free_texture(old);
    }

    /// Removes the client textures that `keep` says no to.
    pub fn retain_textures(&mut self, keep: impl Fn(u64) -> bool) {
        let ids: Vec<u64> = self
            .res_mut()
            .textures
            .keys()
            .copied()
            .filter(|id| !keep(*id))
            .collect();
        for id in ids {
            self.remove_texture(id);
        }
    }

    /// Lets go of the clients' dmabufs that no frame has shown for `after`, but those in `keep`, and
    /// returns their ids. The next frame that shows one needs it imported again.
    ///
    /// Before each submission the `xe` driver locks every buffer that is imported, shown or not. A
    /// program that holds the lock of a buffer nobody sees, for instance while the kernel reads its
    /// memory back from the disk, would hold up the whole screen.
    pub fn forget_unshown_dmabufs(&mut self, after: Duration, keep: &[u64]) -> Vec<u64> {
        let now = self.now();
        let ids: Vec<u64> = self
            .res_mut()
            .textures
            .iter()
            .filter(|(id, t)| {
                t.shown
                    .get()
                    .is_some_and(|at| now.saturating_duration_since(at) >= after)
                    && !keep.contains(id)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in &ids {
            self.remove_texture(*id);
        }
        ids
    }

    /// Client textures there are now.
    #[must_use]
    pub fn texture_count(&self) -> usize {
        self.res.as_ref().map_or(0, |r| r.textures.len())
    }

    /// Destroys images once the GPU no longer uses them.
    pub(super) fn free(&self, images: impl IntoIterator<Item = Image>) {
        for image in images {
            self.dev.retire_image(image);
        }
    }

    /// A dmabuf's image stays while [`Resources::dmabufs`] has it.
    pub(super) fn free_texture(&self, texture: Option<Texture>) {
        let Some(texture) = texture else { return };
        self.free(Rc::into_inner(texture.image).into_iter().chain(texture.rgb));
    }

    /// The textures made from client buffers, each image once however many buffers show it.
    #[must_use]
    pub fn client_texture_memory(&self) -> ClientTextureMemory {
        let mut memory = ClientTextureMemory::default();
        let Some(res) = &self.res else {
            return memory;
        };
        for texture in res.textures.values() {
            // An RGB copy of a video frame is this renderer's own.
            memory.uploaded += texture.rgb.as_ref().map_or(0, Image::bytes);
            if texture.image.dmabuf.is_none() {
                memory.uploaded += texture.image.bytes();
                memory.uploaded_count += 1;
            }
        }
        for buffer in res.dmabufs.values() {
            memory.imported += buffer.image.bytes();
            memory.imported_count += 1;
        }
        memory
    }

    /// Client dmabufs that are imported now, in use or kept for the next commit.
    #[must_use]
    pub fn client_dmabuf_count(&self) -> usize {
        self.res.as_ref().map_or(0, |r| r.dmabufs.len())
    }

    /// Frees the memory of uploads and what waited for the GPU, for when no frame comes that would
    /// do it. It does not wait for the GPU: what is still in use stays.
    pub fn release_uploads(&mut self) -> Result<(), RenderError> {
        self.dev.check()?;
        let now = self.now();
        let res = self.res.as_mut().expect("resources live until drop");
        res.recorder.flush_uploads(&self.dev)?;
        res.recorder
            .release_spares(&self.dev, now, Duration::ZERO)?;
        self.dev.collect()?;
        self.dev.release_spare_memory();
        Ok(())
    }
}

/// A new texture with `pixels`, uploaded before the next submission.
pub(super) fn upload_new(
    dev: &Device,
    rec: &mut Recorder,
    (width, height): (u32, u32),
    format: vk::Format,
    pixels: &[u8],
) -> Result<Image, RenderError> {
    let image = dev.create_image(width, height, format, ImageKind::Texture)?;
    let done = rec.with_uploads(dev, |rec| {
        rec.upload(dev, &image, (0, 0, width, height), pixels)
    });
    match done {
        Ok(()) => Ok(image),
        Err(e) => {
            dev.retire_image(image);
            Err(e)
        }
    }
}

/// Takes the values that match out of `map`.
pub(super) fn take_where<K: Clone + Eq + Hash, T>(
    map: &mut HashMap<K, T>,
    matches: impl Fn(&K, &T) -> bool,
) -> Vec<T> {
    let keys: Vec<K> = map
        .iter()
        .filter(|(k, v)| matches(k, v))
        .map(|(k, _)| k.clone())
        .collect();
    keys.iter().filter_map(|k| map.remove(k)).collect()
}
