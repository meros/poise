//! A second context on the GPU for a thread that makes the driver do something while the first one
//! must not wait for it.

use std::ptr;
use std::sync::Arc;

use super::{Context, Display, Priority, failed, ffi, function, trim_freed_buffers};
use crate::backend::RenderError;

/// A context that no thread uses yet.
pub struct SpareContext(Context);

impl SpareContext {
    pub(super) fn on(display: &Arc<Display>) -> Result<Self, RenderError> {
        Context::new(display, None, Priority::Usual).map(Self)
    }

    /// Makes it current on this thread, with a tiny target to draw to.
    pub fn start(self) -> Result<HelperContext, RenderError> {
        self.0.use_here().map_err(failed("helper context"))?;
        let gl = ffi::Gles2::load_with(function);
        let (mut tex, mut fbo) = (0, 0);
        // SAFETY: plain GL calls on the context that is current on this thread.
        let status = unsafe {
            gl.GenTextures(1, &mut tex);
            gl.BindTexture(ffi::TEXTURE_2D, tex);
            gl.TexImage2D(
                ffi::TEXTURE_2D,
                0,
                ffi::RGBA8 as i32,
                16,
                16,
                0,
                ffi::RGBA,
                ffi::UNSIGNED_BYTE,
                ptr::null(),
            );
            gl.GenFramebuffers(1, &mut fbo);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
            gl.FramebufferTexture2D(
                ffi::FRAMEBUFFER,
                ffi::COLOR_ATTACHMENT0,
                ffi::TEXTURE_2D,
                tex,
                0,
            );
            gl.CheckFramebufferStatus(ffi::FRAMEBUFFER)
        };
        if status != ffi::FRAMEBUFFER_COMPLETE {
            return Err(RenderError::Backend(format!(
                "helper framebuffer incomplete: {status:#x}"
            )));
        }
        Ok(HelperContext {
            gl,
            _context: self.0,
        })
    }
}

/// Current on the thread that started it, until that ends.
pub struct HelperContext {
    gl: ffi::Gles2,
    _context: Context,
}

impl HelperContext {
    /// Clears a tiny target and waits for the GPU, which first brings back all memory of this
    /// process that was pushed out.
    pub fn draw_and_wait(&self) -> Result<(), RenderError> {
        // SAFETY: plain GL calls on the context that is current on this thread.
        let err = unsafe {
            self.gl.ClearColor(0.0, 0.0, 0.0, 1.0);
            self.gl.Clear(ffi::COLOR_BUFFER_BIT);
            self.gl.Finish();
            self.gl.GetError()
        };
        if err == ffi::NO_ERROR {
            Ok(())
        } else {
            Err(RenderError::Backend(format!("GL error {err:#x}")))
        }
    }

    /// Makes Mesa give freed buffers back to the kernel.
    pub fn trim_freed_buffers(&self) {
        // SAFETY: the context is current on this thread.
        unsafe { trim_freed_buffers(&self.gl) };
    }
}
