//! A [`Fence`] in and out of GL, with `EGL_ANDROID_native_fence_sync`.

use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};

use poise_buffer::Fence;

use super::display::Display;
use super::{EglError, ffi};

/// A point in what the GPU draws. A context of `display` must be current.
pub struct EglFence<'a> {
    display: &'a Display,
    handle: ffi::types::EGLSync,
}

impl Drop for EglFence<'_> {
    fn drop(&mut self) {
        // SAFETY: made on this display, and destroyed once.
        unsafe { (self.display.egl.api).DestroySync(self.display.handle, self.handle) };
    }
}

impl<'a> EglFence<'a> {
    pub fn is_known_to(display: &Display) -> bool {
        display.extensions.has("EGL_ANDROID_native_fence_sync")
    }

    /// Where GL is now. It has a file once GL is flushed.
    pub fn here(display: &'a Display) -> Result<Self, EglError> {
        Self::with_file(display, ffi::NO_NATIVE_FENCE_FD_ANDROID)
    }

    pub fn of(display: &'a Display, fence: Fence) -> Result<Self, EglError> {
        let file = OwnedFd::from(fence).into_raw_fd();
        let made = Self::with_file(display, file);
        if made.is_err() {
            // SAFETY: EGL takes the file only when it makes a fence of it.
            drop(unsafe { OwnedFd::from_raw_fd(file) });
        }
        made
    }

    fn with_file(display: &'a Display, file: i32) -> Result<Self, EglError> {
        let attributes = [
            ffi::SYNC_NATIVE_FENCE_FD_ANDROID as isize,
            file as isize,
            ffi::NONE as isize,
        ];
        let egl = display.egl;
        // SAFETY: a list that ends with `NONE`.
        let handle = unsafe {
            let kind = ffi::SYNC_NATIVE_FENCE_ANDROID;
            (egl.api).CreateSync(display.handle, kind, attributes.as_ptr())
        };
        let handle = egl.given(handle)?;
        Ok(Self { display, handle })
    }

    /// The same point for others.
    pub fn export(&self) -> Result<Fence, EglError> {
        let egl = self.display.egl;
        // SAFETY: a fence of this display.
        let file = unsafe { (egl.api).DupNativeFenceFDANDROID(self.display.handle, self.handle) };
        if file == ffi::NO_NATIVE_FENCE_FD_ANDROID {
            return Err(egl.error());
        }
        // SAFETY: an answer that is no error is a file for us.
        Ok(unsafe { OwnedFd::from_raw_fd(file) }.into())
    }

    /// The GPU waits here for it, and the CPU does not.
    pub fn wait(&self) -> Result<(), EglError> {
        let egl = self.display.egl;
        // SAFETY: a fence of this display.
        egl.done(unsafe { (egl.api).WaitSync(self.display.handle, self.handle, 0) })
    }
}
