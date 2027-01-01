//! The GL context that Poise draws with, and what is made in it: textures, targets, fences.
//!
//! - here: the device, its frames and its fences
//! - [`textures`]: pictures in the memory of the GPU, and what is drawn into
//! - [`imports`]: the dmabufs of apps and screens
//! - [`uploads`]: pixels of apps that draw in shared memory
//! - [`window`]: a window of another desktop
//! - [`helper`]: a second context for another thread
//!
//! Parts are made from Smithay's `backend/renderer/gles`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

mod helper;
mod imports;
mod textures;
mod uploads;
mod window;

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

use poise_buffer::{Fence, FormatSet, GbmDevice};
use tracing::{debug, error, info, warn};

use self::ffi::types::GLint;
use self::imports::Imports;
use self::textures::{Gone, Into, gone};
use self::uploads::Uploads;
use super::egl::context::{Context, Priority};
use super::egl::display::{Device, Display};
use super::egl::fence::EglFence;
use super::egl::{EglError, Extensions, egl};
use crate::backend::RenderError;

pub use self::helper::{HelperContext, SpareContext};
pub use self::textures::{GlTarget, GlTexture};
pub use self::window::{GlWindow, OpenWindow};
pub(crate) use super::bindings::gles as ffi;

/// Draws with OpenGL ES. It stays on the thread that made it.
pub struct GlDevice {
    gl: ffi::Gles2,
    context: Context,
    /// Of GL. Those of EGL are the display's.
    extensions: Extensions,
    /// A frame's end can be handed to others.
    gives_fences: bool,
    /// The driver has given the context up. It says so once.
    lost: Cell<bool>,
    gone: Gone,
    imports: Imports,
    uploads: Uploads,
    name: String,
    version: String,
}

fn failed(what: &str) -> impl Fn(EglError) -> RenderError + '_ {
    move |e| RenderError::Backend(format!("{what}: {e}"))
}

impl GlDevice {
    /// On the GPU of `gbm`.
    pub fn on_gbm(gbm: GbmDevice) -> Result<Self, RenderError> {
        Self::on_display(&Display::on_gbm(gbm)?)
    }

    /// Without a GPU.
    pub fn software() -> Result<Self, RenderError> {
        let devices = Device::all()?;
        Self::on_first(devices.iter().filter(|device| device.is_software()))
    }

    /// On a GPU, or without one where there is none.
    pub fn auto() -> Result<Self, RenderError> {
        let devices = Device::all()?;
        let (software, gpus): (Vec<_>, Vec<_>) =
            (devices.iter()).partition(|device| device.is_software());
        Self::on_first(gpus.into_iter().chain(software))
    }

    fn on_first<'a>(mut devices: impl Iterator<Item = &'a Device>) -> Result<Self, RenderError> {
        let display = devices.find_map(|device| device.open().ok());
        Self::on_display(&display.map_or_else(Display::surfaceless, Ok)?)
    }

    fn on_display(display: &Arc<Display>) -> Result<Self, RenderError> {
        Self::around(Context::new(display, None, Priority::High)?)
    }

    fn around(context: Context) -> Result<Self, RenderError> {
        context.use_here().map_err(failed("GL context"))?;
        let egl = context.display.egl;
        let gl = ffi::Gles2::load_with(|name| egl.function(name));
        // SAFETY: the context is current. GL gives null, or a string that lives as long as it.
        let read = |what| unsafe {
            let text = gl.GetString(what);
            if text.is_null() {
                return "unknown".to_string();
            }
            CStr::from_ptr(text.cast()).to_string_lossy().into_owned()
        };
        let (name, version) = (read(ffi::RENDERER), read(ffi::VERSION));
        info!(name, version, maker = read(ffi::VENDOR), "OpenGL ES");
        // SAFETY: as above.
        let extensions = unsafe { Extensions::read(gl.GetString(ffi::EXTENSIONS).cast()) };
        debug!(?extensions, "OpenGL ES");
        let apps = "a picture of an app in shared memory";
        extensions.need("GL_EXT_texture_format_BGRA8888", apps)?;
        if extensions.has("GL_KHR_debug") {
            // SAFETY: the context is current, and the function is there as long as the program.
            unsafe {
                gl.Enable(ffi::DEBUG_OUTPUT);
                // While the call runs that they are about.
                gl.Enable(ffi::DEBUG_OUTPUT_SYNCHRONOUS);
                gl.DebugMessageCallback(Some(log), ptr::null());
            }
        }
        let gives_fences =
            EglFence::is_known_to(&context.display) && extensions.has("GL_OES_EGL_sync");
        if !gives_fences {
            info!("the graphics driver has no fences for others: each frame is waited for");
        }
        Ok(Self {
            gl,
            context,
            extensions,
            gives_fences,
            lost: Cell::new(false),
            gone: gone(),
            imports: Imports::default(),
            uploads: Uploads::default(),
            name,
            version,
        })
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
        self.context.display.render_node()
    }

    /// The dmabufs that this can show.
    #[must_use]
    pub fn dmabuf_formats(&self) -> FormatSet {
        self.context.display.shows.clone()
    }

    /// The dmabufs that this can draw into, such as the screens'.
    #[must_use]
    pub fn dmabuf_render_formats(&self) -> FormatSet {
        self.context.display.draws.clone()
    }

    /// The driver has given this context up, as after a reset of the GPU. Nothing works from then
    /// on, and only a new device helps.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        if self.lost.get() {
            return true;
        }
        let lost = match self.context.use_here() {
            Err(EglError::LOST) => Some("EGL says so".to_string()),
            // A driver that was not asked to tell has nothing more to say.
            Ok(()) if self.context.tells_of_reset => {
                // SAFETY: the context is current.
                match unsafe { self.gl.GetGraphicsResetStatus() } {
                    ffi::NO_ERROR => None,
                    ffi::GUILTY_CONTEXT_RESET => Some("what Poise drew made it hang".into()),
                    ffi::INNOCENT_CONTEXT_RESET => Some("another program made it hang".into()),
                    _ => Some("nobody knows why".into()),
                }
            }
            _ => None,
        };
        if let Some(why) = &lost {
            error!("the GPU was reset, and OpenGL works no more here: {why}");
            self.lost.set(true);
        }
        lost.is_some()
    }

    /// Calls GL with the context current.
    pub(crate) fn with_gl<R>(
        &mut self,
        call: impl FnOnce(&ffi::Gles2) -> R,
    ) -> Result<R, RenderError> {
        self.context.use_here().map_err(failed("GL context"))?;
        Ok(call(&self.gl))
    }

    /// Starts a frame of `size` in `target`: the context is current, and draws there.
    pub(crate) fn begin<'f>(
        &'f mut self,
        target: &'f mut GlTarget<'_>,
        (width, height): (i32, i32),
    ) -> Result<GlFrame<'f>, RenderError> {
        let framebuffer = match target.into {
            Into::Framebuffer(framebuffer) => self.context.use_here().map(|()| framebuffer),
            Into::Window(surface) => self.context.use_on(surface).map(|()| 0),
        };
        let framebuffer = framebuffer.map_err(failed("starting a frame"))?;
        // SAFETY: the context is current, and the target is made in it.
        unsafe {
            self.gl.BindFramebuffer(ffi::FRAMEBUFFER, framebuffer);
            self.gl.Viewport(0, 0, width, height);
            self.gl.Scissor(0, 0, width, height);
            self.gl.Enable(ffi::SCISSOR_TEST);
            self.gl.Enable(ffi::BLEND);
            self.gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
        Ok(GlFrame {
            device: self,
            ended: false,
        })
    }

    /// What is drawn from here on waits for `fence`, on the GPU where it can.
    pub fn wait(&mut self, fence: &Fence) -> Result<(), RenderError> {
        self.context.use_here().map_err(failed("GL context"))?;
        let display = &*self.context.display;
        if EglFence::is_known_to(display)
            && let Ok(fence) = fence.try_clone()
            && EglFence::of(display, fence).is_ok_and(|fence| fence.wait().is_ok())
        {
            return Ok(());
        }
        // The GPU does not take it, so the CPU waits.
        let waited = fence.wait();
        waited.map_err(|e| RenderError::Backend(format!("waiting for a fence: {e}")))
    }

    /// Frees what was made from buffers that are gone, and textures that nobody has. Each frame
    /// does that too.
    pub fn free_unused(&mut self) -> Result<(), RenderError> {
        self.context
            .use_here()
            .map_err(failed("freeing textures"))?;
        self.free();
        Ok(())
    }

    /// The context must be current.
    fn free(&mut self) {
        self.imports.forget_gone(&self.gl);
        self.gone.free(&self.gl);
    }

    /// Makes Mesa give freed buffers back to the kernel ([`trim_freed_buffers`]).
    pub fn trim_freed_buffers(&mut self) -> Result<(), RenderError> {
        // SAFETY: the context is current.
        self.with_gl(|gl| unsafe { trim_freed_buffers(gl) })
    }

    /// Another context on the same GPU, for another thread.
    pub fn spare_context(&self) -> Result<SpareContext, RenderError> {
        SpareContext::on(&self.context.display)
    }
}

/// A frame that is being drawn.
pub(crate) struct GlFrame<'f> {
    device: &'f mut GlDevice,
    ended: bool,
}

impl GlFrame<'_> {
    pub fn with_gl<R>(&mut self, call: impl FnOnce(&ffi::Gles2) -> R) -> Result<R, RenderError> {
        self.device.with_gl(call)
    }

    /// Hands the frame to the GPU. The fence signals when it is drawn; `None` when it is already.
    pub fn finish(mut self) -> Result<Option<Fence>, RenderError> {
        self.end()
    }

    fn end(&mut self) -> Result<Option<Fence>, RenderError> {
        if std::mem::replace(&mut self.ended, true) {
            return Ok(None);
        }
        let device = &mut *self.device;
        device
            .context
            .use_here()
            .map_err(failed("ending a frame"))?;
        // SAFETY: the context is current.
        unsafe {
            device.gl.Disable(ffi::SCISSOR_TEST);
            device.gl.Disable(ffi::BLEND);
        }
        device.free();
        if device.gives_fences
            && let Ok(here) = EglFence::here(&device.context.display)
        {
            // SAFETY: as above. The fence has no file before this.
            unsafe { device.gl.Flush() };
            if let Ok(fence) = here.export() {
                return Ok(Some(fence));
            }
        }
        // Without a file nobody else can wait for it, so this does.
        // SAFETY: as above.
        unsafe { device.gl.Finish() };
        Ok(None)
    }
}

impl Drop for GlFrame<'_> {
    /// One that was broken off is still seen to its end, before its target is used for more.
    fn drop(&mut self) {
        match self.end() {
            Ok(Some(fence)) => drop(fence.wait()),
            Ok(None) => {}
            Err(e) => warn!("a frame that was broken off does not end: {e}"),
        }
    }
}

/// The function `name` of the driver, or null. Only with a context that is current.
pub(super) fn function(name: &str) -> *const c_void {
    egl().map_or(ptr::null(), |egl| egl.function(name))
}

/// What the driver has to say of GL, in our log.
extern "system" fn log(
    _source: u32,
    kind: u32,
    _id: u32,
    _severity: u32,
    _length: i32,
    message: *const ffi::types::GLchar,
    _ours: *mut c_void,
) {
    // A panic must not go through the driver.
    let _ = catch_unwind(|| {
        if message.is_null() {
            return;
        }
        // SAFETY: a string of C, for as long as this runs.
        let message = unsafe { CStr::from_ptr(message.cast()) }.to_string_lossy();
        match kind {
            ffi::DEBUG_TYPE_ERROR | ffi::DEBUG_TYPE_UNDEFINED_BEHAVIOR => error!("GL: {message}"),
            ffi::DEBUG_TYPE_DEPRECATED_BEHAVIOR => warn!("GL: {message}"),
            _ => debug!("GL: {message}"),
        }
    });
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

#[cfg(test)]
mod tests {
    use std::fs::File;

    use poise_buffer::dmabuf::{DmabufFlags, Plane};
    use poise_buffer::{Dmabuf, Format, Fourcc, Modifier};
    use poise_math::YuvCoding;

    use super::*;

    /// A buffer that is in no graphics card's memory.
    fn no_buffer(modifier: Modifier) -> Dmabuf {
        let plane = Plane {
            fd: File::open("/dev/null").expect("/dev/null").into(),
            offset: 0,
            stride: 256,
        };
        let format = Format {
            code: Fourcc::Argb8888,
            modifier,
        };
        Dmabuf::new(vec![plane], (64, 64), format, DmabufFlags::empty(), None).expect("a dmabuf")
    }

    fn software() -> GlDevice {
        GlDevice::software().expect("llvmpipe")
    }

    #[test]
    fn llvmpipe_a_reset_of_the_gpu_is_seen_once_and_for_good() {
        extern "system" fn reset() -> u32 {
            ffi::INNOCENT_CONTEXT_RESET
        }
        let mut gl = software();
        assert!(!gl.is_lost());
        let real = gl.gl;
        gl.gl = ffi::Gles2::load_with(|name| match name {
            "glGetGraphicsResetStatus" => reset as *const c_void,
            name => function(name),
        });
        gl.context.tells_of_reset = false;
        assert!(!gl.is_lost(), "a driver that does not tell is not asked");
        gl.context.tells_of_reset = true;
        assert!(gl.is_lost());
        gl.gl = real;
        assert!(gl.is_lost(), "the driver says it once");
        assert!(!software().is_lost(), "a new one works");
    }

    #[test]
    fn llvmpipe_a_buffer_that_the_driver_refuses_is_an_error_that_names_it() {
        let mut gl = software();
        // In a layout that only some graphics cards have.
        let mut buffer = no_buffer(Modifier::I915_x_tiled);
        let shown = gl.import(&buffer, YuvCoding::default(), false);
        let drawn = gl.target_in(&mut buffer).err();
        for why in [shown.err(), drawn] {
            let why = why.expect("no buffer").to_string();
            assert!(why.contains("refuses a buffer of 64x64 AR24"), "{why}");
        }
        // And it goes on.
        let texture = gl.new_target((8, 8)).expect("a target");
        assert_eq!(gl.read(&texture).len(), 8 * 8 * 4);
    }

    #[test]
    fn llvmpipe_what_the_driver_lacks_is_named() {
        let mut gl = software();
        let display = Arc::get_mut(&mut gl.context.display).expect("the only one");
        (display.extensions).forget("EGL_EXT_image_dma_buf_import_modifiers");
        let tiled = no_buffer(Modifier::I915_x_tiled);
        let why = gl.import(&tiled, YuvCoding::default(), false).err();
        assert_eq!(
            why.expect("no layouts").to_string(),
            "render backend error: the graphics driver lacks EGL_EXT_image_dma_buf_import_modifiers, \
             which a buffer with a layout of its own needs"
        );
        gl.extensions.forget("GL_OES_EGL_image");
        let why = gl.import(&tiled, YuvCoding::default(), false).err();
        assert!((why.expect("no images").to_string()).contains("lacks GL_OES_EGL_image, which"));
    }

    #[test]
    fn llvmpipe_textures_go_with_the_last_clone_whatever_goes_first() {
        let mut gl = software();
        let is_there = |gl: &mut GlDevice, id| {
            // SAFETY: the context is current.
            gl.with_gl(|gl| unsafe { gl.IsTexture(id) == ffi::TRUE })
        };
        let texture = gl.new_target((8, 8)).expect("a target");
        let id = texture.id();
        let clone = texture.clone();
        drop(texture);
        gl.free_unused().expect("free");
        assert!(is_there(&mut gl, id).unwrap());
        // On another thread, and while another device is current.
        std::thread::spawn(move || drop(clone)).join().unwrap();
        let mut other = software();
        let others = other.new_target((8, 8)).expect("a target");
        gl.free_unused().expect("free");
        assert!(!is_there(&mut gl, id).unwrap());
        assert!(is_there(&mut other, others.id()).unwrap());
        drop(other);
        drop(others);
        assert!(!gl.is_lost());
    }

    #[test]
    fn llvmpipe_a_frame_ends_in_a_fence_that_the_next_one_can_wait_for() {
        let mut gl = software();
        let mut texture = gl.new_target((8, 8)).expect("a target");
        let mut target = gl.target(&mut texture).expect("a target");
        let mut frame = gl.begin(&mut target, (8, 8)).expect("a frame");
        // SAFETY: the context is current.
        let clear = frame.with_gl(|gl| unsafe {
            gl.ClearColor(1.0, 0.0, 0.0, 1.0);
            gl.Clear(ffi::COLOR_BUFFER_BIT);
        });
        clear.expect("a context");
        let fence = frame.finish().expect("an end");
        assert_eq!(fence.is_some(), gl.gives_fences);
        if let Some(fence) = fence {
            gl.wait(&fence).expect("wait");
            fence.wait().expect("signalled");
        }
        assert_eq!(gl.read(&texture), [255, 0, 0, 255].repeat(64));
    }
}
