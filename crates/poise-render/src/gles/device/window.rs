//! A window of another desktop, Wayland's or X11's, to draw in.

use std::ffi::{c_ulong, c_void};
use std::rc::Rc;
use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_egl::WlEglSurface;

use super::textures::{GlTexture, Into};
use super::{Context, Display, GlDevice, GlTarget, Priority, failed, ffi};
use crate::backend::RenderError;
use crate::gles::bindings::egl;
use crate::gles::egl::context::{Surface, config_for_windows};
use crate::gles::egl::display::Platform;

/// A window that is open, whoever made it. GL keeps a share of it, so it is there as long as
/// anything draws in it.
pub trait OpenWindow: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static {}

impl<T: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static> OpenWindow for T {}

/// What a window shows, and the picture after it.
pub struct GlWindow {
    surface: Surface,
    /// What Wayland's windows have their size from. It is a window of the surface.
    sized: Option<Rc<WlEglSurface>>,
    size: (u32, u32),
}

impl GlWindow {
    /// Shows what was drawn since the last time.
    pub fn show(&mut self) -> Result<(), RenderError> {
        (self.surface.show()).map_err(failed("showing a frame in the window"))
    }
}

impl GlDevice {
    /// On the GPU that `window` is shown with. `size` is in pixels.
    pub fn in_window<W: OpenWindow>(
        window: &Arc<W>,
        size: (u32, u32),
    ) -> Result<(Self, GlWindow), RenderError> {
        // SAFETY: the display keeps its share of the window, and with it the connection.
        let display = unsafe { Display::open(&platforms(window.as_ref()), window.clone()) }?;
        let config = config_for_windows(&display, 10, 2);
        let config = config.or_else(|_| config_for_windows(&display, 8, 8))?;
        let context = Context::new(&display, Some(config), Priority::Usual)?;
        // SAFETY: each surface keeps its share of the window.
        let (surface, sized) = match native(window.as_ref())? {
            Native::Wayland(surface) => unsafe {
                let sized = WlEglSurface::new_from_raw(surface.cast(), width(size), height(size));
                let sized =
                    Rc::new(sized.map_err(|e| {
                        RenderError::Backend(format!("a surface for the window: {e}"))
                    })?);
                let keeps = (sized.clone(), window.clone());
                let native = sized.ptr().cast_mut().cast();
                (Surface::new(&display, config, native, keeps), Some(sized))
            },
            // X11's platform takes the address of an id, and resizes the surface with the window.
            Native::X11(mut id) => unsafe {
                let native = (&raw mut id).cast();
                (Surface::new(&display, config, native, window.clone()), None)
            },
        };
        let surface = surface.map_err(failed("a surface for the window"))?;
        let window = GlWindow {
            surface,
            sized,
            size,
        };
        Ok((Self::around(context)?, window))
    }

    /// The next picture of `window`, which is `size` pixels large now.
    pub fn target_on<'a>(
        &mut self,
        window: &'a mut GlWindow,
        size: (u32, u32),
    ) -> Result<GlTarget<'a>, RenderError> {
        if window.size != size {
            // Mesa takes the next buffer when the surface is made current, and its size with it.
            window.surface.leave();
            if let Some(sized) = &window.sized {
                sized.resize(width(size), height(size), 0, 0);
            }
            window.size = size;
        }
        Ok(GlTarget::new(Into::Window(&window.surface)))
    }

    /// Shows `picture` in a window of `size`, pixel for pixel from its upper left corner.
    pub fn show(
        &mut self,
        window: &mut GlTarget<'_>,
        size: (u32, u32),
        picture: &GlTexture,
    ) -> Result<(), RenderError> {
        let from = self.framebuffer_of(picture)?;
        let (width, height) = (picture.size().0 as i32, picture.size().1 as i32);
        // GL counts a window's rows from the bottom.
        let (top, bottom) = (size.1 as i32, size.1 as i32 - height);
        let mut frame = self.begin(window, (size.0 as i32, size.1 as i32))?;
        // SAFETY: the context is current, and the framebuffer is made in it.
        frame.with_gl(|gl| unsafe {
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, from);
            let (what, how) = (ffi::COLOR_BUFFER_BIT, ffi::NEAREST);
            gl.BlitFramebuffer(0, 0, width, height, 0, top, width, bottom, what, how);
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, 0);
        })?;
        frame.finish().map(drop)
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

/// The ways to open a display on the connection of `window`.
fn platforms(window: &impl OpenWindow) -> Vec<Platform> {
    let ways = |native: *mut c_void, ways: [(u32, &'static str); 2]| {
        let way = |(kind, extension)| Platform {
            kind,
            extension,
            native,
        };
        ways.map(way).into()
    };
    match window.display_handle().map(|handle| handle.as_raw()) {
        Ok(RawDisplayHandle::Wayland(handle)) => ways(
            handle.display.as_ptr(),
            [
                (egl::PLATFORM_WAYLAND_KHR, "EGL_KHR_platform_wayland"),
                (egl::PLATFORM_WAYLAND_EXT, "EGL_EXT_platform_wayland"),
            ],
        ),
        Ok(RawDisplayHandle::Xlib(handle)) => handle.display.map_or_else(Vec::new, |display| {
            ways(
                display.as_ptr(),
                [
                    (egl::PLATFORM_X11_KHR, "EGL_KHR_platform_x11"),
                    (egl::PLATFORM_X11_EXT, "EGL_EXT_platform_x11"),
                ],
            )
        }),
        _ => Vec::new(),
    }
}
