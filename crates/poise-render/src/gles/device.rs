//! The GL context that Poise draws with, and what is made in it: textures, targets, fences.
//!
//! Which library is below is known only here: Smithay's `GlesRenderer`, until #279. The rest of Poise
//! has plain types, and the rest of `gles` the functions of GL itself ([`ffi`]).

mod helper;
mod uploads;
mod video;
mod window;

use std::error::Error as _;
use std::ffi::{CStr, c_void};
use std::path::PathBuf;
use std::ptr;

use poise_buffer::format::is_yuv;
use poise_buffer::{Dmabuf, Fence, FormatSet, Fourcc, GbmDevice};
use poise_math::YuvCoding;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay, EGLError};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTarget, GlesTexture,
};
use smithay::backend::renderer::{Bind, Frame, ImportDma, ImportMem, Offscreen, Renderer, Texture};
use smithay::utils::{Rectangle, Size, Transform};

use self::ffi::types::{GLint, GLuint};
use self::uploads::Uploads;
use self::video::VideoTextures;
use super::ImportedTexture;
use crate::backend::RenderError;

pub use self::helper::{HelperContext, SpareContext};
pub use self::window::{GlWindow, OpenWindow};
pub(crate) use smithay::backend::renderer::gles::ffi;

/// A picture in the memory of the GPU. It goes when the last clone does.
#[derive(Debug, Clone)]
pub struct GlTexture(GlesTexture);

impl GlTexture {
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.0.width(), self.0.height())
    }

    pub(super) fn id(&self) -> GLuint {
        self.0.tex_id()
    }

    /// How its pixels are stored, where GL tells.
    pub(super) fn format(&self) -> Option<Fourcc> {
        self.0.format()
    }

    /// The first row in memory is the bottom one.
    pub(super) fn is_y_inverted(&self) -> bool {
        self.0.is_y_inverted()
    }
}

/// What a frame is drawn into.
pub struct GlTarget<'a>(GlesTarget<'a>);

/// Draws with OpenGL ES. It stays on the thread that made it.
pub struct GlDevice {
    gl: GlesRenderer,
    uploads: Uploads,
    videos: VideoTextures,
    name: String,
    version: String,
}

fn failed(what: &str) -> impl Fn(GlesError) -> RenderError + '_ {
    move |e| RenderError::Backend(format!("{what}: {e}"))
}

fn no_display(e: smithay::backend::egl::Error) -> RenderError {
    RenderError::Backend(format!("EGL: {e}"))
}

impl GlDevice {
    /// On the GPU of `gbm`.
    pub fn on_gbm(gbm: GbmDevice) -> Result<Self, RenderError> {
        // SAFETY: an open GBM device, which the display keeps.
        let display = unsafe { EGLDisplay::new(gbm) }.map_err(no_display)?;
        Self::on_display(&display)
    }

    /// Without a GPU.
    pub fn software() -> Result<Self, RenderError> {
        let devices = EGLDevice::enumerate().into_iter().flatten();
        Self::on_first(devices.filter(EGLDevice::is_software))
    }

    /// On a GPU, or without one where there is none.
    pub fn auto() -> Result<Self, RenderError> {
        let devices = EGLDevice::enumerate().into_iter().flatten();
        let (software, gpus): (Vec<_>, Vec<_>) = devices.partition(EGLDevice::is_software);
        Self::on_first(gpus.into_iter().chain(software))
    }

    fn on_first(mut devices: impl Iterator<Item = EGLDevice>) -> Result<Self, RenderError> {
        // SAFETY: a device that EGL has listed.
        let display = match devices.find_map(|device| unsafe { EGLDisplay::new(device) }.ok()) {
            Some(display) => display,
            // SAFETY: this display needs nothing to be alive.
            None => unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }.map_err(no_display)?,
        };
        Self::on_display(&display)
    }

    fn on_display(display: &EGLDisplay) -> Result<Self, RenderError> {
        let context = EGLContext::new(display)
            .map_err(|e| RenderError::Backend(format!("EGL context: {e}")))?;
        // SAFETY: the context is new, and only this renderer has it.
        let gl = unsafe { GlesRenderer::new(context) }.map_err(failed("GLES"))?;
        Ok(Self::around(gl))
    }

    fn around(mut gl: GlesRenderer) -> Self {
        let read = |gl: &ffi::Gles2, what| {
            // SAFETY: the context is current. GL gives null, or a string that lives as long as it.
            unsafe {
                let text = gl.GetString(what);
                (!text.is_null())
                    .then(|| CStr::from_ptr(text.cast()).to_string_lossy().into_owned())
            }
        };
        let names = gl.with_context(|gl| (read(gl, ffi::RENDERER), read(gl, ffi::VERSION)));
        let (name, version) = names.unwrap_or_default();
        let or_unknown = |text: Option<String>| text.unwrap_or_else(|| "unknown".to_string());
        Self {
            gl,
            uploads: Uploads::default(),
            videos: VideoTextures::default(),
            name: or_unknown(name),
            version: or_unknown(version),
        }
    }

    /// What GL calls the thing it draws with.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The device file of the GPU: its render node, if it has one.
    #[must_use]
    pub fn render_node(&self) -> Option<PathBuf> {
        let device = EGLDevice::device_for_display(self.gl.egl_context().display()).ok()?;
        device
            .render_device_path()
            .ok()
            .or_else(|| device.drm_device_path().ok())
    }

    /// The dmabufs that this can show.
    #[must_use]
    pub fn dmabuf_formats(&self) -> FormatSet {
        self.gl.dmabuf_formats()
    }

    /// The dmabufs that this can draw into, such as the screens'.
    #[must_use]
    pub fn dmabuf_render_formats(&self) -> FormatSet {
        self.gl.egl_context().dmabuf_render_formats().clone()
    }

    /// The driver has given this context up, as after a reset of the GPU. Nothing works from then
    /// on, and only a new device helps.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        // SAFETY: the context belongs to this thread.
        let current = unsafe { self.gl.egl_context().make_current() };
        let why = current.err();
        let why = why.as_ref().and_then(|e| e.source()?.downcast_ref());
        matches!(why, Some(EGLError::ContextLost))
    }

    /// Calls GL with the context current.
    pub(crate) fn with_gl<R>(
        &mut self,
        call: impl FnOnce(&ffi::Gles2) -> R,
    ) -> Result<R, RenderError> {
        self.gl.with_context(call).map_err(failed("GL context"))
    }

    /// A texture of a picture of Poise's own, its rows without padding.
    pub fn upload(
        &mut self,
        pixels: &[u8],
        fourcc: Fourcc,
        (width, height): (u32, u32),
    ) -> Result<GlTexture, RenderError> {
        let size = Size::from((width as i32, height as i32));
        let texture = self.gl.import_memory(pixels, fourcc, size, false);
        texture.map(GlTexture).map_err(failed("texture upload"))
    }

    /// The texture of a client's `dmabuf`, which copies nothing. RGB has no use for `coding`.
    ///
    /// The same dmabuf gives the same texture, which then has what the client has drawn since.
    pub fn import(
        &mut self,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<ImportedTexture, RenderError> {
        if is_yuv(dmabuf.format().code) {
            return self.import_video(dmabuf, coding, opaque);
        }
        let draws = self.gl.egl_context().dmabuf_render_formats();
        let is_external = !draws.contains(&dmabuf.format());
        let texture = self.gl.import_dmabuf(dmabuf, None);
        let texture = texture.map_err(failed("import of a dmabuf"))?;
        let texture = GlTexture(texture);
        Ok(ImportedTexture::from_dmabuf(texture, is_external, opaque))
    }

    /// A copy of the picture `of` a client's dmabuf, so that the client may have its
    /// buffer back when the GPU has made it. `None` where GLES cannot copy it as it is: a video, a
    /// format it cannot draw into, and more than 8 bits.
    pub fn copy_of(
        &mut self,
        of: &ImportedTexture,
    ) -> Result<Option<ImportedTexture>, RenderError> {
        const EIGHT_BITS: [Fourcc; 4] = [
            Fourcc::Argb8888,
            Fourcc::Xrgb8888,
            Fourcc::Abgr8888,
            Fourcc::Xbgr8888,
        ];
        let eight_bits = |format| EIGHT_BITS.contains(&format);
        if of.is_external || !of.texture.format().is_some_and(eight_bits) {
            return Ok(None);
        }
        let size = of.texture.0.size();
        let from = of.texture.id();
        // SAFETY: the context is current, and every name is made or alive here.
        let copied = self.with_gl(|gl| unsafe {
            let (mut to, mut fbo) = (0, 0);
            gl.GenTextures(1, &raw mut to);
            gl.BindTexture(ffi::TEXTURE_2D, to);
            gl.TexStorage2D(ffi::TEXTURE_2D, 1, ffi::RGBA8, size.w, size.h);
            gl.GenFramebuffers(1, &raw mut fbo);
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, fbo);
            gl.FramebufferTexture2D(
                ffi::READ_FRAMEBUFFER,
                ffi::COLOR_ATTACHMENT0,
                ffi::TEXTURE_2D,
                from,
                0,
            );
            let whole =
                gl.CheckFramebufferStatus(ffi::READ_FRAMEBUFFER) == ffi::FRAMEBUFFER_COMPLETE;
            if whole {
                gl.CopyTexSubImage2D(ffi::TEXTURE_2D, 0, 0, 0, 0, 0, size.w, size.h);
            } else {
                gl.DeleteTextures(1, &raw const to);
            }
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, 0);
            gl.DeleteFramebuffers(1, &raw const fbo);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
            whole.then_some(to)
        })?;
        Ok(copied.map(|id| {
            // SAFETY: made in this context, and nothing else has the name of it.
            let texture = unsafe { GlesTexture::from_raw(&self.gl, None, of.opaque, id, size) };
            ImportedTexture {
                // The rows are copied as they lie.
                y_inverted: of.y_inverted,
                ..ImportedTexture::from_2d(GlTexture(texture), of.opaque)
            }
        }))
    }

    /// A texture to draw into and read back, 8 bits a channel.
    pub fn new_target(&mut self, (width, height): (u32, u32)) -> Result<GlTexture, RenderError> {
        let size = Size::from((width as i32, height as i32));
        let texture = self.gl.create_buffer(Fourcc::Abgr8888, size);
        texture.map(GlTexture).map_err(failed("a target"))
    }

    pub fn target<'a>(&mut self, texture: &'a mut GlTexture) -> Result<GlTarget<'a>, RenderError> {
        let target = self.gl.bind(&mut texture.0);
        target.map(GlTarget).map_err(failed("binding a target"))
    }

    /// `buffer` of a screen or of a client that captures, to draw into.
    pub fn target_in<'a>(&mut self, buffer: &'a mut Dmabuf) -> Result<GlTarget<'a>, RenderError> {
        let format = buffer.format();
        let context = self.gl.egl_context();
        if context.dmabuf_texture_formats().contains(&format)
            && !context.dmabuf_render_formats().contains(&format)
        {
            return Err(RenderError::Backend(format!(
                "the driver only reads {format:?}, and does not draw into it"
            )));
        }
        let target = self.gl.bind(buffer);
        target.map(GlTarget).map_err(failed("binding a buffer"))
    }

    /// Starts a frame of `size` in `target`: the context is current, and draws there.
    pub(crate) fn begin<'f, 't: 'f>(
        &'f mut self,
        target: &'f mut GlTarget<'t>,
        size: (i32, i32),
    ) -> Result<GlFrame<'f, 't>, RenderError> {
        let frame = self
            .gl
            .render(&mut target.0, size.into(), Transform::Normal);
        frame.map(GlFrame).map_err(failed("starting a frame"))
    }

    /// Shows `picture` in a window of `size`, pixel for pixel from its upper left corner.
    pub fn show(
        &mut self,
        window: &mut GlTarget<'_>,
        size: (u32, u32),
        picture: &GlTexture,
    ) -> Result<(), RenderError> {
        let size = (size.0 as i32, size.1 as i32).into();
        let whole = picture.0.size();
        let at = Rectangle::from_size((whole.w, whole.h).into());
        let mut show = || {
            let mut frame = self.gl.render(&mut window.0, size, Transform::Flipped180)?;
            frame.render_texture_from_to(
                &picture.0,
                Rectangle::from_size(whole.to_f64()),
                at,
                &[at],
                &[at],
                Transform::Normal,
                1.0,
                None,
                &[],
            )?;
            frame.finish().map(drop)
        };
        show().map_err(failed("window"))
    }

    /// What is drawn from here on waits for `fence`, on the GPU where it can.
    pub fn wait(&mut self, fence: &Fence) -> Result<(), RenderError> {
        self.gl.wait(fence).map_err(failed("waiting for a fence"))
    }

    /// Frees what was made from buffers that are gone. Each frame does that too.
    pub fn free_unused(&mut self) -> Result<(), RenderError> {
        self.videos.forget_gone();
        let freed = self.gl.cleanup_texture_cache();
        freed.map_err(failed("freeing textures"))
    }

    /// Makes Mesa give freed buffers back to the kernel ([`trim_freed_buffers`]).
    pub fn trim_freed_buffers(&mut self) -> Result<(), RenderError> {
        // SAFETY: the context is current.
        self.with_gl(|gl| unsafe { trim_freed_buffers(gl) })
    }

    /// Another context on the same GPU, for another thread.
    pub fn spare_context(&self) -> Result<SpareContext, RenderError> {
        SpareContext::on(self.gl.egl_context().display())
    }

    /// The pixels of `texture` as RGBA.
    #[cfg(test)]
    pub(crate) fn read(&mut self, texture: &GlTexture) -> Vec<u8> {
        use smithay::backend::renderer::ExportMem;
        let all = Rectangle::from_size(texture.0.size());
        let copy = self.gl.copy_texture(&texture.0, all, Fourcc::Abgr8888);
        let copy = copy.expect("copy");
        self.gl.map_texture(&copy).expect("map").to_vec()
    }
}

/// A frame that is being drawn.
pub(crate) struct GlFrame<'f, 't>(GlesFrame<'f, 't>);

impl GlFrame<'_, '_> {
    pub fn with_gl<R>(&mut self, call: impl FnOnce(&ffi::Gles2) -> R) -> Result<R, RenderError> {
        self.0.with_context(call).map_err(failed("GL context"))
    }

    /// Hands the frame to the GPU. The fence signals when it is drawn; `None` when it is already.
    pub fn finish(self) -> Result<Option<Fence>, RenderError> {
        self.0.finish().map_err(failed("ending a frame"))
    }
}

/// The function `name` of the driver, or null. Only with a context that is current.
pub(super) fn function(name: &str) -> *const c_void {
    // SAFETY: EGL only looks the name up.
    unsafe { smithay::backend::egl::get_proc_address(name) }
}

/// Make Mesa give freed buffers back to the kernel. It keeps them for a second to use them again,
/// and only looks at them when another buffer is freed (a real one, not a piece of a shared slab,
/// so the texture here is not tiny). Nothing is submitted to the GPU, so this
/// does not bring back memory that was pushed out.
///
/// # Safety
///
/// The context of `gl` must be current on this thread.
unsafe fn trim_freed_buffers(gl: &ffi::Gles2) {
    let mut tex = 0;
    // SAFETY: the caller keeps the context current.
    unsafe {
        gl.GenTextures(1, &mut tex);
        gl.BindTexture(ffi::TEXTURE_2D, tex);
        gl.TexImage2D(
            ffi::TEXTURE_2D,
            0,
            ffi::RGBA8 as GLint,
            1024,
            1024,
            0,
            ffi::RGBA,
            ffi::UNSIGNED_BYTE,
            ptr::null(),
        );
        gl.BindTexture(ffi::TEXTURE_2D, 0);
        gl.DeleteTextures(1, &tex);
    }
}
