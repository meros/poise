//! Pictures in the memory of the GPU, and what a frame is drawn into.

use std::marker::PhantomData;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use poise_buffer::Fourcc;
use poise_buffer::format::{depth, without_alpha};

use super::{GlDevice, ffi};
use crate::backend::RenderError;
use crate::gles::ImportedTexture;
use crate::gles::egl::context::Surface;
use crate::gles::egl::image::Image;
use ffi::types::{GLenum, GLuint};

/// A picture in the memory of the GPU. It goes when the last clone does.
#[derive(Debug, Clone)]
pub struct GlTexture(Arc<Shared>);

struct Shared {
    id: GLuint,
    /// To draw into it or copy from it; 0 until somebody does.
    framebuffer: AtomicU32,
    size: (u32, u32),
    format: Option<Fourcc>,
    y_inverted: bool,
    /// What it shows when it has no memory of its own.
    image: Option<Image>,
    gone: Sender<Names>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {:?} {:?}", self.id, self.size, self.format)
    }
}

/// What GL has of a texture.
struct Names {
    texture: GLuint,
    framebuffer: GLuint,
}

impl Drop for Shared {
    fn drop(&mut self) {
        // It may go on another thread, or while another context is current. When the device is gone,
        // so are its names.
        let _ = self.gone.send(Names {
            texture: self.id,
            framebuffer: *self.framebuffer.get_mut(),
        });
    }
}

/// Textures that nobody has any more, until the context is current.
pub(super) struct Gone {
    tell: Sender<Names>,
    told: Receiver<Names>,
}

pub(super) fn gone() -> Gone {
    let (tell, told) = channel();
    Gone { tell, told }
}

impl Gone {
    /// The context of `gl` must be current.
    pub fn free(&self, gl: &ffi::Gles2) {
        for Names {
            texture,
            framebuffer,
        } in self.told.try_iter()
        {
            // SAFETY: names of this context, each told once. The driver keeps the memory for as
            // long as the GPU needs it.
            unsafe {
                if framebuffer != 0 {
                    gl.DeleteFramebuffers(1, &raw const framebuffer);
                }
                gl.DeleteTextures(1, &raw const texture);
            }
        }
    }
}

impl GlTexture {
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.0.size
    }

    pub(in crate::gles) fn id(&self) -> GLuint {
        self.0.id
    }

    /// How its pixels are stored, where that is known.
    pub(in crate::gles) fn format(&self) -> Option<Fourcc> {
        self.0.format
    }

    /// The first row in memory is the bottom one.
    pub(in crate::gles) fn is_y_inverted(&self) -> bool {
        self.0.y_inverted
    }

    pub(super) fn is_from_dmabuf(&self) -> bool {
        self.0.image.is_some()
    }

    pub(super) fn image(&self) -> Option<&Image> {
        self.0.image.as_ref()
    }
}

/// What a frame is drawn into.
pub struct GlTarget<'a> {
    pub(super) into: Into<'a>,
    /// Nobody else uses it meanwhile.
    _alone: PhantomData<&'a mut ()>,
}

pub(super) enum Into<'a> {
    Framebuffer(GLuint),
    /// The next picture of a window.
    Window(&'a Surface),
}

impl<'a> GlTarget<'a> {
    pub(super) const fn new(into: Into<'a>) -> Self {
        Self {
            into,
            _alone: PhantomData,
        }
    }
}

/// How pixels in the memory of the CPU go to GL: how it keeps them, their order and their type.
pub(super) fn sent_as(format: Fourcc) -> Option<(GLenum, GLenum, GLenum)> {
    Some(match format {
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => (ffi::RGBA8, ffi::RGBA, ffi::UNSIGNED_BYTE),
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => (ffi::BGRA_EXT, ffi::BGRA_EXT, ffi::UNSIGNED_BYTE),
        Fourcc::Abgr2101010 | Fourcc::Xbgr2101010 => {
            (ffi::RGB10_A2, ffi::RGBA, ffi::UNSIGNED_INT_2_10_10_10_REV)
        }
        Fourcc::Abgr16161616f | Fourcc::Xbgr16161616f => (ffi::RGBA16F, ffi::RGBA, ffi::HALF_FLOAT),
        _ => return None,
    })
}

impl GlDevice {
    pub(super) fn texture(
        &self,
        id: GLuint,
        size: (u32, u32),
        format: Option<Fourcc>,
        y_inverted: bool,
        image: Option<Image>,
    ) -> GlTexture {
        GlTexture(Arc::new(Shared {
            id,
            framebuffer: AtomicU32::new(0),
            size,
            format,
            y_inverted,
            image,
            gone: self.gone.tell.clone(),
        }))
    }

    /// A texture of a picture of Poise's own, its rows without padding.
    pub fn upload(
        &mut self,
        pixels: &[u8],
        fourcc: Fourcc,
        size: (u32, u32),
    ) -> Result<GlTexture, RenderError> {
        let refused = |why: &str| RenderError::Backend(format!("texture upload: {why}"));
        let sent = sent_as(fourcc);
        let sent = sent.ok_or_else(|| refused(&format!("{fourcc} is no format for pixels")))?;
        let bytes = if sent.2 == ffi::HALF_FLOAT { 8 } else { 4 };
        if pixels.len() < size.0 as usize * size.1 as usize * bytes {
            return Err(refused("a picture with too few bytes"));
        }
        let id = self.new_texture(sent, size, pixels.as_ptr())?;
        Ok(self.texture(id, size, Some(fourcc), false, None))
    }

    /// `pixels`: null for a picture that nothing is in yet.
    fn new_texture(
        &mut self,
        (kept, order, kind): (GLenum, GLenum, GLenum),
        size: (u32, u32),
        pixels: *const u8,
    ) -> Result<GLuint, RenderError> {
        let (width, height) = (size.0 as i32, size.1 as i32);
        // SAFETY: the context is current, and the caller has as many pixels as it says.
        self.with_gl(|gl| unsafe {
            const TARGET: u32 = ffi::TEXTURE_2D;
            let mut id = 0;
            gl.GenTextures(1, &raw mut id);
            gl.BindTexture(TARGET, id);
            gl.TexParameteri(TARGET, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as i32);
            gl.TexParameteri(TARGET, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as i32);
            let pixels = pixels.cast();
            gl.TexImage2D(
                TARGET,
                0,
                kept as i32,
                width,
                height,
                0,
                order,
                kind,
                pixels,
            );
            gl.BindTexture(TARGET, 0);
            id
        })
    }

    /// A texture to draw into and read back, 8 bits a channel.
    pub fn new_target(&mut self, size: (u32, u32)) -> Result<GlTexture, RenderError> {
        let sent = (ffi::RGBA8, ffi::RGBA, ffi::UNSIGNED_BYTE);
        let id = self.new_texture(sent, size, ptr::null())?;
        Ok(self.texture(id, size, Some(Fourcc::Abgr8888), false, None))
    }

    pub fn target<'a>(&mut self, texture: &'a mut GlTexture) -> Result<GlTarget<'a>, RenderError> {
        let framebuffer = self.framebuffer_of(texture)?;
        Ok(GlTarget::new(Into::Framebuffer(framebuffer)))
    }

    /// The framebuffer that `texture` keeps.
    pub(super) fn framebuffer_of(&mut self, texture: &GlTexture) -> Result<GLuint, RenderError> {
        let kept = texture.0.framebuffer.load(Ordering::Relaxed);
        if kept != 0 {
            return Ok(kept);
        }
        // SAFETY: the context is current, and the names are of it.
        let made = self.with_gl(|gl| unsafe {
            let mut framebuffer = 0;
            gl.GenFramebuffers(1, &raw mut framebuffer);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, framebuffer);
            let (to, what) = (ffi::COLOR_ATTACHMENT0, ffi::TEXTURE_2D);
            gl.FramebufferTexture2D(ffi::FRAMEBUFFER, to, what, texture.id(), 0);
            is_whole(gl, framebuffer).map(|()| framebuffer)
        })?;
        let framebuffer = made.map_err(|e| failed_target("a texture", e))?;
        (texture.0.framebuffer).store(framebuffer, Ordering::Relaxed);
        Ok(framebuffer)
    }

    /// A copy of the picture `of` a client's dmabuf, so that the client may have its
    /// buffer back when the GPU has made it. `None` where GLES cannot copy it as it is: a video, a
    /// format it cannot draw into, and more than 8 bits.
    pub fn copy_of(
        &mut self,
        of: &ImportedTexture,
    ) -> Result<Option<ImportedTexture>, RenderError> {
        let eight_bits = |format| depth(without_alpha(format).unwrap_or(format)) == Some(24);
        if of.is_external || !of.texture.format().is_some_and(eight_bits) {
            return Ok(None);
        }
        let size = of.texture.size();
        let (width, height) = (size.0 as i32, size.1 as i32);
        let Ok(from) = self.framebuffer_of(&of.texture) else {
            return Ok(None);
        };
        // SAFETY: the context is current, and every name is made or alive here.
        let id = self.with_gl(|gl| unsafe {
            let mut to = 0;
            gl.GenTextures(1, &raw mut to);
            gl.BindTexture(ffi::TEXTURE_2D, to);
            gl.TexStorage2D(ffi::TEXTURE_2D, 1, ffi::RGBA8, width, height);
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, from);
            gl.CopyTexSubImage2D(ffi::TEXTURE_2D, 0, 0, 0, 0, 0, width, height);
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, 0);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
            to
        })?;
        let texture = self.texture(id, size, None, false, None);
        Ok(Some(ImportedTexture {
            // The rows are copied as they lie.
            y_inverted: of.y_inverted,
            ..ImportedTexture::from_2d(texture, of.opaque)
        }))
    }

    /// The pixels of `texture` as RGBA.
    #[cfg(test)]
    pub(crate) fn read(&mut self, texture: &GlTexture) -> Vec<u8> {
        let from = self.framebuffer_of(texture).expect("a framebuffer");
        let (width, height) = texture.size();
        let mut pixels = vec![0; width as usize * height as usize * 4];
        // SAFETY: the context is current, and there is room for the whole picture.
        self.with_gl(|gl| unsafe {
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, from);
            let (width, height, to) = (width as i32, height as i32, pixels.as_mut_ptr().cast());
            gl.ReadPixels(0, 0, width, height, ffi::RGBA, ffi::UNSIGNED_BYTE, to);
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, 0);
            assert_eq!(gl.GetError(), ffi::NO_ERROR);
        })
        .expect("a context");
        pixels
    }
}

pub(super) fn failed_target(what: &str, status: GLenum) -> RenderError {
    RenderError::Backend(format!(
        "the graphics driver does not draw into {what} ({status:#x})"
    ))
}

/// Whether the `framebuffer` that is bound can be drawn into, and what is wrong if not: it is gone
/// then. Nothing is bound after this.
///
/// # Safety
///
/// The context of `gl` must be current.
pub(super) unsafe fn is_whole(gl: &ffi::Gles2, framebuffer: GLuint) -> Result<(), GLenum> {
    // SAFETY: the caller's.
    unsafe {
        let status = gl.CheckFramebufferStatus(ffi::FRAMEBUFFER);
        gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
        if status == ffi::FRAMEBUFFER_COMPLETE {
            return Ok(());
        }
        gl.DeleteFramebuffers(1, &raw const framebuffer);
        Err(status)
    }
}
