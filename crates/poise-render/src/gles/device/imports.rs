//! The dmabufs of apps and screens in GL. An app shows its few buffers in turn, and a screen has as
//! few, so what was made for one is kept until the buffer is gone.

use std::collections::HashMap;

use poise_buffer::format::is_yuv;
use poise_buffer::{Dmabuf, WeakDmabuf};
use poise_math::YuvCoding;

use super::textures::{Into, failed_target, is_whole};
use super::{GlDevice, GlTarget, ffi};
use crate::backend::RenderError;
use crate::gles::ImportedTexture;
use crate::gles::egl::image::Image;
use ffi::types::{GLenum, GLuint};

#[derive(Default)]
pub(super) struct Imports {
    /// To show. How a video is coded belongs to its image, so each coding has one.
    shown: HashMap<(WeakDmabuf, Option<YuvCoding>), ImportedTexture>,
    /// To draw into.
    drawn: HashMap<WeakDmabuf, Drawn>,
}

struct Drawn {
    framebuffer: GLuint,
    renderbuffer: GLuint,
    _image: Image,
}

impl Imports {
    /// The context of `gl` must be current.
    pub fn forget_gone(&mut self, gl: &ffi::Gles2) {
        self.shown.retain(|(dmabuf, _), _| !dmabuf.is_gone());
        self.drawn.retain(|dmabuf, drawn| {
            let gone = dmabuf.is_gone();
            if gone {
                // SAFETY: names of this context, which nothing else has.
                unsafe {
                    gl.DeleteFramebuffers(1, &raw const drawn.framebuffer);
                    gl.DeleteRenderbuffers(1, &raw const drawn.renderbuffer);
                }
            }
            !gone
        });
    }
}

const fn target_of(is_external: bool) -> GLenum {
    if is_external {
        ffi::TEXTURE_EXTERNAL_OES
    } else {
        ffi::TEXTURE_2D
    }
}

impl GlDevice {
    /// The texture of a client's `dmabuf`, which copies nothing. RGB has no use for `coding`.
    ///
    /// The same dmabuf gives the same texture, which then has what the client has drawn since.
    pub fn import(
        &mut self,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<ImportedTexture, RenderError> {
        let coding = is_yuv(dmabuf.format().code).then_some(coding);
        let key = (dmabuf.weak(), coding);
        if let Some(known) = self.imports.shown.get(&key) {
            let known = ImportedTexture {
                opaque,
                ..known.clone()
            };
            if let Some(image) = known.texture.image() {
                let (target, id) = (target_of(known.is_external), known.texture.id());
                let image = image.handle;
                // The image again: the client has drawn into the buffer since.
                // SAFETY: the context is current, and the texture keeps its image.
                self.with_gl(|gl| unsafe {
                    gl.BindTexture(target, id);
                    gl.EGLImageTargetTexture2DOES(target, image);
                    gl.BindTexture(target, 0);
                })?;
            }
            return Ok(known);
        }
        let what_for = "showing a buffer of an app without a copy";
        self.extensions.need("GL_OES_EGL_image", what_for)?;
        let display = &self.context.display;
        let is_external = coding.is_some() || !display.draws.contains(&dmabuf.format());
        if is_external {
            let what_for = "showing a video without a copy";
            (self.extensions).need("GL_OES_EGL_image_external", what_for)?;
        }
        let image = Image::of(display, dmabuf, coding)?;
        let (target, handle) = (target_of(is_external), image.handle);
        // SAFETY: the context is current, and the image is there.
        let made = self.with_gl(|gl| unsafe {
            // What went wrong before is not this buffer's.
            gl.GetError();
            let mut id = 0;
            gl.GenTextures(1, &raw mut id);
            gl.BindTexture(target, id);
            gl.EGLImageTargetTexture2DOES(target, handle);
            let error = gl.GetError();
            gl.BindTexture(target, 0);
            if error == ffi::NO_ERROR {
                return Ok(id);
            }
            gl.DeleteTextures(1, &raw const id);
            Err(error)
        })?;
        let format = dmabuf.format().code;
        let id = made.map_err(|e| {
            RenderError::Backend(format!(
                "the graphics driver makes no texture of a buffer in {format} ({e:#x})"
            ))
        })?;
        let texture = self.texture(
            id,
            dmabuf.size(),
            Some(format),
            dmabuf.y_inverted(),
            Some(image),
        );
        let texture = ImportedTexture::from_dmabuf(texture, is_external, opaque);
        self.imports.shown.insert(key, texture.clone());
        Ok(texture)
    }

    /// `buffer` of a screen or of a client that captures, to draw into.
    pub fn target_in<'a>(&mut self, buffer: &'a mut Dmabuf) -> Result<GlTarget<'a>, RenderError> {
        let format = buffer.format();
        let display = &self.context.display;
        if display.shows.contains(&format) && !display.draws.contains(&format) {
            return Err(RenderError::Backend(format!(
                "the driver only reads {format:?}, and does not draw into it"
            )));
        }
        let key = buffer.weak();
        if let Some(known) = self.imports.drawn.get(&key) {
            return Ok(GlTarget::new(Into::Framebuffer(known.framebuffer)));
        }
        let what_for = "drawing into the buffer of a screen";
        self.extensions.need("GL_OES_EGL_image", what_for)?;
        let image = Image::of(display, buffer, None)?;
        let handle = image.handle;
        // SAFETY: the context is current, and the image is there.
        let made = self.with_gl(|gl| unsafe {
            const KEPT: GLenum = ffi::RENDERBUFFER;
            let (mut renderbuffer, mut framebuffer) = (0, 0);
            gl.GenRenderbuffers(1, &raw mut renderbuffer);
            gl.BindRenderbuffer(KEPT, renderbuffer);
            gl.EGLImageTargetRenderbufferStorageOES(KEPT, handle);
            gl.BindRenderbuffer(KEPT, 0);
            gl.GenFramebuffers(1, &raw mut framebuffer);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, framebuffer);
            let to = ffi::COLOR_ATTACHMENT0;
            gl.FramebufferRenderbuffer(ffi::FRAMEBUFFER, to, KEPT, renderbuffer);
            is_whole(gl, framebuffer)
                .map(|()| (framebuffer, renderbuffer))
                .inspect_err(|_| gl.DeleteRenderbuffers(1, &raw const renderbuffer))
        })?;
        let (framebuffer, renderbuffer) =
            made.map_err(|e| failed_target(&format!("a buffer in {format:?}"), e))?;
        let drawn = Drawn {
            framebuffer,
            renderbuffer,
            _image: image,
        };
        self.imports.drawn.insert(key, drawn);
        Ok(GlTarget::new(Into::Framebuffer(framebuffer)))
    }
}
