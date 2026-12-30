//! A [`Fence`] in and out of GL, with `EGL_ANDROID_native_fence_sync`

use std::os::unix::io::{FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

use poise_buffer::Fence;

use crate::backend::egl::{
    ffi, wrap_egl_call, wrap_egl_call_bool, wrap_egl_call_ptr, EGLDisplay, EGLDisplayHandle, Error,
};

/// A fence of GL, with a file behind it
#[derive(Debug)]
pub(crate) struct EGLFence {
    display: Arc<EGLDisplayHandle>,
    handle: ffi::egl::types::EGLSync,
}

impl Drop for EGLFence {
    fn drop(&mut self) {
        unsafe {
            // Not much we can do about when this fails
            ffi::egl::DestroySync(**self.display, self.handle);
        }
    }
}

impl EGLFence {
    /// `fence` for GL
    #[profiling::function]
    pub(crate) fn import(display: &EGLDisplay, fence: Fence) -> Result<Self, Error> {
        let fd = OwnedFd::from(fence).into_raw_fd();
        let made = Self::with_file(display, fd);
        if made.is_err() {
            // SAFETY: EGL takes the file only when it makes a fence of it.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        made
    }

    /// Signals when all is done that GL was told in the current context until now. GL has to be
    /// flushed after this.
    #[profiling::function]
    pub(crate) fn create(display: &EGLDisplay) -> Result<Self, Error> {
        Self::with_file(display, ffi::egl::NO_NATIVE_FENCE_FD_ANDROID)
    }

    fn with_file(display: &EGLDisplay, fd: i32) -> Result<Self, Error> {
        if !display.supports_native_fences {
            return Err(Error::EglExtensionNotSupported(&[
                "EGL_ANDROID_native_fence_sync",
            ]));
        }
        let attributes = [
            ffi::egl::SYNC_NATIVE_FENCE_FD_ANDROID as ffi::egl::types::EGLAttrib,
            fd as ffi::egl::types::EGLAttrib,
            ffi::egl::NONE as ffi::egl::types::EGLAttrib,
        ];
        let display = display.get_display_handle();
        let handle = wrap_egl_call_ptr(|| unsafe {
            ffi::egl::CreateSync(
                **display,
                ffi::egl::SYNC_NATIVE_FENCE_ANDROID,
                attributes.as_ptr(),
            )
        })
        .map_err(Error::CreationFailed)?;
        Ok(Self { display, handle })
    }

    /// The fence for others. Only after a flush.
    #[profiling::function]
    pub(crate) fn export(&self) -> Result<Fence, Error> {
        let fd = wrap_egl_call(
            || unsafe { ffi::egl::DupNativeFenceFDANDROID(**self.display, self.handle) },
            ffi::egl::NO_NATIVE_FENCE_FD_ANDROID,
        )
        .map_err(Error::CreationFailed)?;
        // SAFETY: an answer that is no error is a file for us.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) }.into())
    }

    /// What GL is told from now on in the current context waits for the fence
    #[profiling::function]
    pub(crate) fn wait(&self) -> Result<(), Error> {
        wrap_egl_call_bool(|| unsafe { ffi::egl::WaitSync(**self.display, self.handle, 0) })
            .map_err(Error::CreationFailed)?;
        Ok(())
    }
}
