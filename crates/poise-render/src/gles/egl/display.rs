//! A display of EGL: a GPU, a window system, or Mesa's software driver.

use std::any::Any;
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};

use poise_buffer::gbm::AsRaw;
use poise_buffer::{Format, FormatSet, Fourcc, GbmDevice, Modifier};
use tracing::{debug, info};

use super::{Egl, EglError, Extensions, egl, ffi};
use crate::backend::RenderError;
use ffi::types::{EGLDeviceEXT, EGLenum};

/// One way to ask for a display.
pub struct Platform {
    pub kind: EGLenum,
    /// The extension of the library that has it.
    pub extension: &'static str,
    /// What the platform takes for a display: a connection, a device, or null for its default.
    pub native: *mut c_void,
}

/// How often each display is open. EGL gives the same one for the same native display, and the first
/// `eglTerminate` ends it for all.
static OPEN: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

/// An open display, for as long as anything of it is there.
pub struct Display {
    pub egl: &'static Egl,
    pub handle: ffi::types::EGLDisplay,
    pub extensions: Extensions,
    /// The dmabufs that can be shown.
    pub shows: FormatSet,
    /// The dmabufs that can be drawn into.
    pub draws: FormatSet,
    /// What the display was made of. It goes after the display.
    _native: Box<dyn Any + Send>,
}

// SAFETY: EGL locks a display itself, and what it was made of is only kept.
unsafe impl Send for Display {}
// SAFETY: as above.
unsafe impl Sync for Display {}

impl Drop for Display {
    fn drop(&mut self) {
        close(self.egl, self.handle);
    }
}

fn close(egl: &Egl, handle: ffi::types::EGLDisplay) {
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    let open = open.get_or_insert_default();
    let Some(count) = open.get_mut(&(handle as usize)) else {
        return;
    };
    *count -= 1;
    if *count == 0 {
        open.remove(&(handle as usize));
        // SAFETY: nothing of this display is left. Under the lock, so that nobody opens it now.
        unsafe { egl.api.Terminate(handle) };
    }
}

impl Display {
    /// On the GPU of `gbm`.
    pub fn on_gbm(gbm: GbmDevice) -> Result<Arc<Self>, RenderError> {
        let native = gbm.as_raw().cast_mut().cast();
        let with = |kind, extension| Platform {
            kind,
            extension,
            native,
        };
        let ways = [
            with(ffi::PLATFORM_GBM_KHR, "EGL_KHR_platform_gbm"),
            with(ffi::PLATFORM_GBM_MESA, "EGL_MESA_platform_gbm"),
        ];
        // SAFETY: an open GBM device, which the display keeps.
        unsafe { Self::open(&ways, gbm) }
    }

    /// On what Mesa chooses when it is asked for no window system.
    pub fn surfaceless() -> Result<Arc<Self>, RenderError> {
        let way = Platform {
            kind: ffi::PLATFORM_SURFACELESS_MESA,
            extension: "EGL_MESA_platform_surfaceless",
            native: ptr::null_mut(),
        };
        // SAFETY: this display needs nothing to be alive.
        unsafe { Self::open(&[way], ()) }
    }

    /// The first of `ways` that the library has.
    ///
    /// # Safety
    ///
    /// Each `native` must be what its platform takes, and live as long as `keeps`.
    pub unsafe fn open(
        ways: &[Platform],
        keeps: impl Send + 'static,
    ) -> Result<Arc<Self>, RenderError> {
        let egl = egl()?;
        let mut why = Vec::new();
        for way in ways {
            if !egl.extensions.has(way.extension) {
                why.push(format!("no {}", way.extension));
                continue;
            }
            // SAFETY: the caller's, and a list that ends with `NONE`.
            let handle = unsafe {
                let attributes = [ffi::NONE as i32];
                (egl.api).GetPlatformDisplayEXT(way.kind, way.native, attributes.as_ptr())
            };
            if handle == ffi::NO_DISPLAY {
                why.push(format!("{}: {}", way.extension, egl.error()));
                continue;
            }
            debug!("EGL display with {}", way.extension);
            return Self::start(egl, handle, Box::new(keeps));
        }
        Err(RenderError::Backend(format!(
            "the graphics driver gives OpenGL no display ({})",
            why.join(", ")
        )))
    }

    fn start(
        egl: &'static Egl,
        handle: ffi::types::EGLDisplay,
        native: Box<dyn Any + Send>,
    ) -> Result<Arc<Self>, RenderError> {
        let (mut major, mut minor) = (0, 0);
        {
            let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
            // SAFETY: a display that EGL gave. Starting one that runs changes nothing.
            let started = unsafe { egl.api.Initialize(handle, &raw mut major, &raw mut minor) };
            egl.done(started)
                .map_err(|e| RenderError::Backend(format!("EGL does not start: {e}")))?;
            *(open.get_or_insert_default())
                .entry(handle as usize)
                .or_default() += 1;
        }
        // SAFETY: the display runs.
        let extensions =
            unsafe { Extensions::read(egl.api.QueryString(handle, ffi::EXTENSIONS as i32)) };
        info!("EGL {major}.{minor}");
        debug!(?extensions, "EGL display");
        // From here on its drop closes the display.
        let mut display = Self {
            egl,
            handle,
            extensions,
            shows: FormatSet::default(),
            draws: FormatSet::default(),
            _native: native,
        };
        (display.shows, display.draws) = display
            .dmabufs()
            .map_err(|e| RenderError::Backend(format!("the formats of dmabufs: {e}")))?;
        Ok(Arc::new(display))
    }

    /// The dmabufs that the driver can show, and those that it can draw into.
    fn dmabufs(&self) -> Result<(FormatSet, FormatSet), EglError> {
        let (mut shows, mut draws) = (Vec::new(), Vec::new());
        if !self.extensions.has("EGL_EXT_image_dma_buf_import") {
            return Ok(Default::default());
        }
        let lists = (self.extensions).has("EGL_EXT_image_dma_buf_import_modifiers");
        let codes = if lists {
            self.fourccs()?
        } else {
            // Without that there is no list, and nearly every driver has these.
            vec![Fourcc::Argb8888, Fourcc::Xrgb8888]
        };
        for code in codes {
            let layouts = if lists {
                self.layouts(code)?
            } else {
                Vec::new()
            };
            let as_format = |modifier| Format { code, modifier };
            shows.extend(layouts.iter().map(|(modifier, _)| as_format(*modifier)));
            let drawn = layouts.iter().filter(|(_, external_only)| !external_only);
            let before = draws.len();
            draws.extend(drawn.map(|(modifier, _)| as_format(*modifier)));
            shows.push(as_format(Modifier::Invalid));
            // Without a layout that can be drawn into, the one that the driver chooses cannot be
            // either. A driver that names no layouts says nothing about it.
            if layouts.is_empty() || draws.len() > before {
                draws.push(as_format(Modifier::Invalid));
            }
        }
        Ok((shows.into_iter().collect(), draws.into_iter().collect()))
    }

    fn fourccs(&self) -> Result<Vec<Fourcc>, EglError> {
        let (egl, api) = (self.egl, &self.egl.api);
        let mut count = 0;
        // SAFETY: asked for the number, and then with room for so many.
        let codes = unsafe {
            let none = ptr::null_mut();
            egl.done(api.QueryDmaBufFormatsEXT(self.handle, 0, none, &raw mut count))?;
            let mut codes = vec![0; count as usize];
            let to = codes.as_mut_ptr();
            egl.done(api.QueryDmaBufFormatsEXT(self.handle, count, to, &raw mut count))?;
            codes.truncate(count as usize);
            codes
        };
        let known = codes
            .into_iter()
            .map(|code: i32| Fourcc::try_from(code as u32));
        Ok(known.filter_map(Result::ok).collect())
    }

    /// The layouts of `code`, each with whether it can only be read, with a sampler of its own.
    fn layouts(&self, code: Fourcc) -> Result<Vec<(Modifier, bool)>, EglError> {
        let (egl, api) = (self.egl, &self.egl.api);
        let ask = |room: usize, to: *mut u64, external: *mut u32| {
            let mut count = 0;
            let code = code as u32 as i32;
            // SAFETY: both lists have `room`.
            let answer = unsafe {
                let room = room as i32;
                api.QueryDmaBufModifiersEXT(self.handle, code, room, to, external, &raw mut count)
            };
            egl.done(answer).map(|()| count as usize)
        };
        let count = match ask(0, ptr::null_mut(), ptr::null_mut()) {
            // NVIDIA's driver says so since 520 of formats that it has itself named. They have no
            // layouts by name then.
            Err(EglError::BAD_PARAMETER) => 0,
            other => other?,
        };
        if count == 0 {
            return Ok(Vec::new());
        }
        let (mut modifiers, mut external) = (vec![0; count], vec![0; count]);
        let count = ask(count, modifiers.as_mut_ptr(), external.as_mut_ptr())?;
        let both = modifiers.into_iter().zip(external).take(count);
        Ok((both.map(|(modifier, only)| (Modifier::from(modifier), only != ffi::FALSE))).collect())
    }

    /// The device file of the GPU: its render node, if it has one.
    pub fn render_node(&self) -> Option<PathBuf> {
        if !self.egl.extensions.has("EGL_EXT_device_query")
            && !self.egl.extensions.has("EGL_EXT_device_base")
        {
            return None;
        }
        let mut device = 0;
        // SAFETY: the display runs.
        let found = unsafe {
            let what = ffi::DEVICE_EXT as i32;
            (self.egl.api).QueryDisplayAttribEXT(self.handle, what, &raw mut device)
        };
        let device = device as EGLDeviceEXT;
        if found != ffi::TRUE || device == ffi::NO_DEVICE_EXT {
            return None;
        }
        // SAFETY: the device of a display.
        unsafe { Device::new(self.egl, device) }.file()
    }
}

/// A GPU that EGL knows of by itself, or Mesa's software driver.
pub struct Device {
    egl: &'static Egl,
    handle: EGLDeviceEXT,
    extensions: Extensions,
}

impl Device {
    /// All of them; none where EGL cannot tell.
    pub fn all() -> Result<Vec<Self>, RenderError> {
        let egl = egl()?;
        let tells = egl.extensions.has("EGL_EXT_device_base")
            || (egl.extensions.has("EGL_EXT_device_enumeration")
                && egl.extensions.has("EGL_EXT_device_query"));
        if !tells {
            return Ok(Vec::new());
        }
        let mut count = 0;
        // SAFETY: asked for the number, and then with room for so many.
        unsafe {
            let none = ptr::null_mut();
            if egl.api.QueryDevicesEXT(0, none, &raw mut count) != ffi::TRUE {
                return Ok(Vec::new());
            }
            let mut devices = vec![ptr::null(); count as usize];
            let to = devices.as_mut_ptr();
            if egl.api.QueryDevicesEXT(count, to, &raw mut count) != ffi::TRUE {
                return Ok(Vec::new());
            }
            devices.truncate(count as usize);
            Ok((devices.into_iter().map(|device| Self::new(egl, device))).collect())
        }
    }

    /// # Safety
    ///
    /// A device that EGL has named, where it can be asked about devices.
    unsafe fn new(egl: &'static Egl, handle: EGLDeviceEXT) -> Self {
        // SAFETY: the caller's.
        let extensions = unsafe {
            Extensions::read(egl.api.QueryDeviceStringEXT(handle, ffi::EXTENSIONS as i32))
        };
        Self {
            egl,
            handle,
            extensions,
        }
    }

    pub fn is_software(&self) -> bool {
        self.extensions.has("EGL_MESA_device_software")
    }

    fn file(&self) -> Option<PathBuf> {
        let ways = [
            (
                "EGL_EXT_device_drm_render_node",
                ffi::DRM_RENDER_NODE_FILE_EXT,
            ),
            ("EGL_EXT_device_drm", ffi::DRM_DEVICE_FILE_EXT),
        ];
        ways.into_iter().find_map(|(extension, what)| {
            if !self.extensions.has(extension) {
                return None;
            }
            // SAFETY: the device has the extension, and its strings stay.
            unsafe {
                let path = (self.egl.api).QueryDeviceStringEXT(self.handle, what as i32);
                (!path.is_null()).then(|| CStr::from_ptr(path).to_string_lossy().as_ref().into())
            }
        })
    }

    pub fn open(&self) -> Result<Arc<Display>, RenderError> {
        let way = Platform {
            kind: ffi::PLATFORM_DEVICE_EXT,
            extension: "EGL_EXT_platform_device",
            native: self.handle.cast_mut(),
        };
        // SAFETY: a device that EGL has named, and those stay.
        unsafe { Display::open(&[way], ()) }
    }
}
