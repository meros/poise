//! A context: what GL's functions are called on. And the surface of a window.

use std::any::Any;
use std::ffi::c_void;
use std::sync::Arc;

use tracing::{debug, info};

use super::display::Display;
use super::{EglError, ffi};
use crate::backend::RenderError;
use ffi::types::{EGLConfig, EGLSurface};

/// A context for OpenGL ES 3. It shares nothing with others.
pub struct Context {
    handle: ffi::types::EGLContext,
    pub display: Arc<Display>,
    /// The driver tells when it gives the context up.
    pub tells_of_reset: bool,
}

// SAFETY: a context may go to another thread while it is current on none. One that is current stays,
// because [`super::super::GlDevice`] and [`super::super::HelperContext`] cannot be sent.
unsafe impl Send for Context {}

/// Who goes first on a GPU with much to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// What is on the screen waits for it. A driver may grant less.
    High,
    Usual,
}

impl Context {
    /// `config`: what a window's surface is made with.
    pub fn new(
        display: &Arc<Display>,
        config: Option<EGLConfig>,
        priority: Priority,
    ) -> Result<Self, RenderError> {
        let (egl, extensions) = (display.egl, &display.extensions);
        let whole = "drawing without a window";
        extensions.need("EGL_KHR_surfaceless_context", whole)?;
        if config.is_none() && !extensions.has("EGL_MESA_configless_context") {
            extensions.need("EGL_KHR_no_config_context", whole)?;
        }
        // SAFETY: always allowed. The choice is each thread's own.
        let chosen = egl.done(unsafe { egl.api.BindAPI(ffi::OPENGL_ES_API) });
        chosen.map_err(|e| RenderError::Backend(format!("EGL has no OpenGL ES: {e}")))?;

        let mut wanted = vec![[ffi::CONTEXT_MAJOR_VERSION, 3]];
        let has_priority = extensions.has("EGL_IMG_context_priority");
        if priority == Priority::High && has_priority {
            let high = ffi::CONTEXT_PRIORITY_HIGH_IMG;
            wanted.push([ffi::CONTEXT_PRIORITY_LEVEL_IMG, high]);
        }
        let create = |extra: Option<[u32; 2]>| {
            let end = [[ffi::NONE; 2]];
            let list: Vec<_> = (wanted.iter().copied()).chain(extra).chain(end).collect();
            // SAFETY: a list of names and values that ends with `NONE`.
            let context = unsafe {
                let config = config.unwrap_or(ffi::NO_CONFIG_KHR);
                let list = list.as_ptr().cast();
                (egl.api).CreateContext(display.handle, config, ffi::NO_CONTEXT, list)
            };
            egl.given(context)
        };
        let telling = extensions
            .has("EGL_EXT_create_context_robustness")
            .then(|| {
                create(Some([
                    ffi::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT,
                    ffi::LOSE_CONTEXT_ON_RESET_EXT,
                ]))
            });
        let (handle, tells_of_reset) = match telling {
            Some(Ok(handle)) => (handle, true),
            _ => {
                let plain = create(None).map_err(|e| {
                    RenderError::Backend(format!("the graphics driver has no OpenGL ES 3: {e}"))
                })?;
                (plain, false)
            }
        };
        let context = Self {
            handle,
            display: display.clone(),
            tells_of_reset,
        };
        if has_priority {
            let mut granted = 0;
            // SAFETY: a context of this display.
            unsafe {
                let what = ffi::CONTEXT_PRIORITY_LEVEL_IMG as i32;
                (egl.api).QueryContext(display.handle, handle, what, &raw mut granted);
            }
            let granted = match granted as u32 {
                ffi::CONTEXT_PRIORITY_HIGH_IMG => "high",
                ffi::CONTEXT_PRIORITY_MEDIUM_IMG => "medium",
                ffi::CONTEXT_PRIORITY_LOW_IMG => "low",
                _ => "unknown",
            };
            info!(asked = ?priority, granted, tells_of_reset, "EGL context");
        } else {
            debug!(tells_of_reset, "EGL context, without priorities");
        }
        Ok(context)
    }

    /// Makes it the one that this thread draws with. Nothing happens when it is already: drivers
    /// hand all work to the GPU when a context is made current, also when it was.
    pub fn use_here(&self) -> Result<(), EglError> {
        // SAFETY: always allowed.
        if unsafe { self.display.egl.api.GetCurrentContext() } == self.handle {
            return Ok(());
        }
        self.make_current(ffi::NO_SURFACE)
    }

    /// As [`Self::use_here`], and what GL calls framebuffer 0 is the next picture of `surface`.
    pub fn use_on(&self, surface: &Surface) -> Result<(), EglError> {
        self.make_current(surface.handle)
    }

    fn make_current(&self, surface: EGLSurface) -> Result<(), EglError> {
        let egl = self.display.egl;
        // SAFETY: the context and the surface are of this display, and no other thread has the
        // context: it would have to be sent, which one that is current is not.
        egl.done(unsafe {
            (egl.api).MakeCurrent(self.display.handle, surface, surface, self.handle)
        })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        let (egl, display) = (self.display.egl, self.display.handle);
        // SAFETY: a context of this display. One that is current would stay until the thread takes
        // another.
        unsafe {
            if egl.api.GetCurrentContext() == self.handle {
                leave(&self.display);
            }
            egl.api.DestroyContext(display, self.handle);
        }
    }
}

/// This thread draws with nothing from here on.
fn leave(display: &Display) {
    let none = (ffi::NO_SURFACE, ffi::NO_CONTEXT);
    // SAFETY: always allowed. An error leaves things as they are, which is all that there is to do.
    unsafe { (display.egl.api).MakeCurrent(display.handle, none.0, none.0, none.1) };
}

/// The pictures of a window.
pub struct Surface {
    handle: EGLSurface,
    display: Arc<Display>,
    /// The window. It goes after the surface.
    _native: Box<dyn Any>,
}

impl Surface {
    /// # Safety
    ///
    /// `native` must be what the platform of `display` takes for a window, and that window must live
    /// as long as `keeps`.
    pub unsafe fn new(
        display: &Arc<Display>,
        config: EGLConfig,
        native: *mut c_void,
        keeps: impl Any,
    ) -> Result<Self, EglError> {
        let egl = display.egl;
        let attributes = [
            ffi::RENDER_BUFFER as i32,
            ffi::BACK_BUFFER as i32,
            ffi::NONE as i32,
        ];
        // SAFETY: the caller's, and a list that ends with `NONE`.
        let handle = egl.given(unsafe {
            let attributes = attributes.as_ptr();
            (egl.api).CreatePlatformWindowSurfaceEXT(display.handle, config, native, attributes)
        })?;
        Ok(Self {
            handle,
            display: display.clone(),
            _native: Box::new(keeps),
        })
    }

    /// Shows what was drawn since the last time.
    pub fn show(&self) -> Result<(), EglError> {
        let egl = self.display.egl;
        // SAFETY: a surface of this display.
        egl.done(unsafe { (egl.api).SwapBuffers(self.display.handle, self.handle) })
    }

    /// This thread does not draw in it from here on.
    pub fn leave(&self) {
        // SAFETY: always allowed.
        let drawn = unsafe { (self.display.egl.api).GetCurrentSurface(ffi::DRAW as i32) };
        if drawn == self.handle {
            leave(&self.display);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.leave();
        // SAFETY: a surface of this display, destroyed once, and before its window.
        unsafe { (self.display.egl.api).DestroySurface(self.display.handle, self.handle) };
    }
}

/// How a window's pixels are stored: `bits` of each colour, and `alpha`.
pub fn config_for_windows(
    display: &Display,
    bits: u32,
    alpha: u32,
) -> Result<EGLConfig, RenderError> {
    let wanted = [
        [ffi::COLOR_BUFFER_TYPE, ffi::RGB_BUFFER],
        [ffi::SURFACE_TYPE, ffi::WINDOW_BIT],
        [ffi::RENDERABLE_TYPE, ffi::OPENGL_ES3_BIT],
        [ffi::CONFORMANT, ffi::OPENGL_ES3_BIT],
        [ffi::CONFIG_CAVEAT, ffi::NONE],
        [ffi::RED_SIZE, bits],
        [ffi::GREEN_SIZE, bits],
        [ffi::BLUE_SIZE, bits],
        [ffi::ALPHA_SIZE, alpha],
        [ffi::NONE; 2],
    ];
    let egl = display.egl;
    let (mut config, mut count) = (std::ptr::null(), 0);
    // SAFETY: a list that ends with `NONE`, and room for one. The best comes first.
    let asked = egl.done(unsafe {
        let wanted = wanted.as_ptr().cast();
        (egl.api).ChooseConfig(display.handle, wanted, &raw mut config, 1, &raw mut count)
    });
    asked.map_err(|e| RenderError::Backend(format!("pixels for a window: {e}")))?;
    if count == 0 {
        return Err(RenderError::Backend(format!(
            "the graphics driver has no window with {bits} bits a colour"
        )));
    }
    Ok(config)
}
