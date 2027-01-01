//! A window of another desktop, Wayland's or X11's, to draw in.

use std::ffi::{c_int, c_ulong, c_void};
use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use smithay::backend::egl::context::{GlAttributes, PixelFormatRequirements};
use smithay::backend::egl::display::EGLDisplayHandle;
use smithay::backend::egl::native::{EGLNativeDisplay, EGLNativeSurface, EGLPlatform};
use smithay::backend::egl::{EGLContext, EGLDisplay, EGLError, EGLSurface, ffi, wrap_egl_call_ptr};
use smithay::backend::renderer::Bind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::egl_platform;
use wayland_egl::WlEglSurface;

use super::{GlDevice, GlTarget, failed, no_display};
use crate::backend::RenderError;

/// A window that is open, whoever made it. GL keeps a share of it, so it is there as long as
/// anything draws in it.
pub trait OpenWindow: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static {}

impl<T: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static> OpenWindow for T {}

/// What a window shows, and the picture after it.
pub struct GlWindow {
    surface: EGLSurface,
    size: (u32, u32),
}

impl GlWindow {
    /// Shows what was drawn since the last time.
    pub fn show(&mut self) -> Result<(), RenderError> {
        let shown = self.surface.swap_buffers(None);
        shown.map_err(|e| RenderError::Backend(format!("showing a frame in the window: {e}")))
    }
}

fn no_window(what: &str) -> impl Fn(EGLError) -> RenderError + '_ {
    move |e| RenderError::Backend(format!("{what} for the window: {e}"))
}

impl GlDevice {
    /// On the GPU that `window` is shown with. `size` is in pixels.
    pub fn in_window<W: OpenWindow>(
        window: &Arc<W>,
        size: (u32, u32),
    ) -> Result<(Self, GlWindow), RenderError> {
        // SAFETY: the display keeps its share of the window, and with it the connection.
        let display = unsafe { EGLDisplay::new(WindowDisplay(window.clone())) };
        let display = display.map_err(no_display)?;
        let attributes = GlAttributes {
            version: (3, 0),
            profile: None,
            debug: cfg!(debug_assertions),
            vsync: false,
        };
        let with = |pixels| EGLContext::new_with_config(&display, attributes, pixels);
        let context = with(PixelFormatRequirements::_10_bit())
            .or_else(|_| with(PixelFormatRequirements::_8_bit()))
            .map_err(|e| RenderError::Backend(format!("EGL context for a window: {e}")))?;
        let pixels = context.pixel_format().expect("made with a config");
        let config = context.config_id();
        // SAFETY: the config is the context's own, and each surface keeps its share of the window.
        let surface = match native(window.as_ref())? {
            Native::Wayland(surface) => unsafe {
                let surface = WlEglSurface::new_from_raw(surface.cast(), width(size), height(size));
                let surface = surface
                    .map_err(|e| RenderError::Backend(format!("a surface for the window: {e}")))?;
                let window = window.clone();
                EGLSurface::new(&display, pixels, config, OnWayland { surface, window })
            },
            Native::X11(id) => unsafe {
                let window = window.clone();
                EGLSurface::new(&display, pixels, config, OnX11 { id, window })
            },
        };
        let surface = surface.map_err(no_window("a surface"))?;
        // SAFETY: the context is new, and only this renderer has it.
        let gl = unsafe { GlesRenderer::new(context) }.map_err(failed("GLES"))?;
        Ok((Self::around(gl), GlWindow { surface, size }))
    }

    /// The next picture of `window`, which is `size` pixels large now.
    pub fn target_on<'a>(
        &mut self,
        window: &'a mut GlWindow,
        size: (u32, u32),
    ) -> Result<GlTarget<'a>, RenderError> {
        // Before the context is current: Mesa takes the next buffer then, and its size with it.
        if window.size != size {
            window.surface.resize(width(size), height(size), 0, 0);
            window.size = size;
        }
        let target = self.gl.bind(&mut window.surface);
        target.map(GlTarget).map_err(failed("binding the window"))
    }
}

/// EGL takes no surface without pixels.
fn width(size: (u32, u32)) -> i32 {
    size.0.max(1) as i32
}

fn height(size: (u32, u32)) -> i32 {
    size.1.max(1) as i32
}

enum Native {
    /// Its `wl_surface`.
    Wayland(*mut c_void),
    X11(c_ulong),
}

fn native(window: &impl OpenWindow) -> Result<Native, RenderError> {
    let unknown = |what: String| RenderError::Backend(format!("a window GL cannot use: {what}"));
    let handle = window.window_handle().map_err(|e| unknown(e.to_string()))?;
    match handle.as_raw() {
        RawWindowHandle::Wayland(handle) => Ok(Native::Wayland(handle.surface.as_ptr())),
        RawWindowHandle::Xlib(handle) => Ok(Native::X11(handle.window)),
        other => Err(unknown(format!("{other:?}"))),
    }
}

struct WindowDisplay<W>(Arc<W>);

impl<W: OpenWindow> EGLNativeDisplay for WindowDisplay<W> {
    fn supported_platforms(&self) -> Vec<EGLPlatform<'_>> {
        match self.0.display_handle().map(|handle| handle.as_raw()) {
            Ok(RawDisplayHandle::Wayland(handle)) => {
                let display = handle.display.as_ptr();
                vec![
                    egl_platform!(PLATFORM_WAYLAND_KHR, display, &["EGL_KHR_platform_wayland"]),
                    egl_platform!(PLATFORM_WAYLAND_EXT, display, &["EGL_EXT_platform_wayland"]),
                ]
            }
            Ok(RawDisplayHandle::Xlib(handle)) => {
                let Some(display) = handle.display else {
                    return Vec::new();
                };
                let display = display.as_ptr();
                vec![
                    egl_platform!(PLATFORM_X11_KHR, display, &["EGL_KHR_platform_x11"]),
                    egl_platform!(PLATFORM_X11_EXT, display, &["EGL_EXT_platform_x11"]),
                ]
            }
            _ => Vec::new(),
        }
    }
}

/// The fields go in this order: the window last.
struct OnWayland<W> {
    surface: WlEglSurface,
    #[expect(dead_code, reason = "kept for as long as the surface is used")]
    window: Arc<W>,
}

struct OnX11<W> {
    id: c_ulong,
    #[expect(dead_code, reason = "kept for as long as the surface is used")]
    window: Arc<W>,
}

const ATTRIBUTES: [c_int; 3] = [
    ffi::egl::RENDER_BUFFER as c_int,
    ffi::egl::BACK_BUFFER as c_int,
    ffi::egl::NONE as c_int,
];

/// # Safety
///
/// `config` must be one of `display`, and `native` what its platform takes for a window.
unsafe fn create(
    display: &EGLDisplayHandle,
    config: ffi::egl::types::EGLConfig,
    native: *mut c_void,
) -> Result<*const c_void, EGLError> {
    // SAFETY: the caller's.
    wrap_egl_call_ptr(|| unsafe {
        let attributes = ATTRIBUTES.as_ptr();
        ffi::egl::CreatePlatformWindowSurfaceEXT(display.handle, config, native, attributes)
    })
}

// SAFETY: the surface is made for the window, which is there as long as this is.
unsafe impl<W: OpenWindow> EGLNativeSurface for OnWayland<W> {
    unsafe fn create(
        &self,
        display: &Arc<EGLDisplayHandle>,
        config: ffi::egl::types::EGLConfig,
    ) -> Result<*const c_void, EGLError> {
        // SAFETY: the config is the caller's, and Wayland's platform takes a `wl_egl_window`.
        unsafe { create(display, config, self.surface.ptr().cast_mut().cast()) }
    }

    fn resize(&self, width: i32, height: i32, dx: i32, dy: i32) -> bool {
        self.surface.resize(width, height, dx, dy);
        true
    }
}

// SAFETY: as above. X11 resizes the surface with the window.
unsafe impl<W: OpenWindow> EGLNativeSurface for OnX11<W> {
    unsafe fn create(
        &self,
        display: &Arc<EGLDisplayHandle>,
        config: ffi::egl::types::EGLConfig,
    ) -> Result<*const c_void, EGLError> {
        let mut id = self.id;
        // SAFETY: the config is the caller's, and X11's platform takes the address of an id.
        unsafe { create(display, config, (&raw mut id).cast()) }
    }
}
