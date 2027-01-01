//! EGL: the library that gives OpenGL a GPU to draw with and a window to draw in.
//!
//! - here: the library itself, opened when it is asked for first, and its errors
//! - [`display`]: a GPU or another desktop, and what its driver can do
//! - [`context`]: what GL's functions are called on, and the surface of a window
//! - [`image`]: the picture in a dmabuf, for GL
//! - [`fence`]: a [`poise_buffer::Fence`] in and out of GL
//!
//! Made from Smithay's `backend/egl`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

pub mod context;
pub mod display;
pub mod fence;
pub mod image;

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::panic::catch_unwind;
use std::sync::OnceLock;

use libloading::Library;
use tracing::{debug, error, info, warn};

use super::bindings::egl as ffi;
use crate::backend::RenderError;
use ffi::types::EGLenum;

/// What EGL said of a call that did not work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EglError(u32);

impl EglError {
    pub const LOST: Self = Self(ffi::CONTEXT_LOST);
    const BAD_PARAMETER: Self = Self(ffi::BAD_PARAMETER);
}

impl fmt::Display for EglError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.0 {
            ffi::SUCCESS => "no reason given",
            ffi::NOT_INITIALIZED => "EGL_NOT_INITIALIZED",
            ffi::BAD_ACCESS => "EGL_BAD_ACCESS",
            ffi::BAD_ALLOC => "EGL_BAD_ALLOC",
            ffi::BAD_ATTRIBUTE => "EGL_BAD_ATTRIBUTE",
            ffi::BAD_CONFIG => "EGL_BAD_CONFIG",
            ffi::BAD_CONTEXT => "EGL_BAD_CONTEXT",
            ffi::BAD_CURRENT_SURFACE => "EGL_BAD_CURRENT_SURFACE",
            ffi::BAD_DISPLAY => "EGL_BAD_DISPLAY",
            ffi::BAD_MATCH => "EGL_BAD_MATCH",
            ffi::BAD_NATIVE_PIXMAP => "EGL_BAD_NATIVE_PIXMAP",
            ffi::BAD_NATIVE_WINDOW => "EGL_BAD_NATIVE_WINDOW",
            ffi::BAD_PARAMETER => "EGL_BAD_PARAMETER",
            ffi::BAD_SURFACE => "EGL_BAD_SURFACE",
            ffi::CONTEXT_LOST => "EGL_CONTEXT_LOST",
            other => return write!(f, "EGL error {other:#x}"),
        };
        f.write_str(name)
    }
}

/// What a library, a display or a device says that it can do besides the plain standard.
#[derive(Debug, Clone, Default)]
pub struct Extensions(HashSet<String>);

impl Extensions {
    /// # Safety
    ///
    /// `names` must be null or a string of C.
    pub unsafe fn read(names: *const c_char) -> Self {
        if names.is_null() {
            return Self::default();
        }
        // SAFETY: the caller's.
        let names = unsafe { CStr::from_ptr(names) }.to_string_lossy();
        Self(names.split_whitespace().map(str::to_owned).collect())
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains(name)
    }

    /// An error that names what is missing, and what it is for.
    pub fn need(&self, name: &str, what_for: &str) -> Result<(), RenderError> {
        if self.has(name) {
            return Ok(());
        }
        Err(RenderError::Backend(format!(
            "the graphics driver lacks {name}, which {what_for} needs"
        )))
    }

    #[cfg(test)]
    pub fn forget(&mut self, name: &str) {
        assert!(self.0.remove(name), "the driver here has no {name}");
    }
}

/// `libEGL`, which stays open until the program ends.
pub struct Egl {
    pub api: ffi::Egl,
    /// Of the library, for no display.
    pub extensions: Extensions,
    get_proc_address: GetProcAddress,
    _library: Library,
}

// SAFETY: pointers to functions, which any thread may call, and nothing that changes.
unsafe impl Send for Egl {}
// SAFETY: as above.
unsafe impl Sync for Egl {}

type GetProcAddress = unsafe extern "system" fn(*const c_char) -> *const c_void;

/// The library. What is wrong when there is none is the same each time.
pub fn egl() -> Result<&'static Egl, RenderError> {
    static EGL: OnceLock<Result<Egl, String>> = OnceLock::new();
    let egl = EGL.get_or_init(|| Egl::open("libEGL.so.1"));
    egl.as_ref().map_err(|e| RenderError::Backend(e.clone()))
}

impl Egl {
    fn open(name: &str) -> Result<Self, String> {
        // SAFETY: what libEGL does when it is opened is its own affair.
        let library = unsafe { Library::new(name) }.map_err(|e| {
            format!("OpenGL cannot be used, since {name} of the graphics driver does not open: {e}")
        })?;
        // SAFETY: the type that the standard gives this function.
        let get_proc_address = unsafe { library.get::<GetProcAddress>(b"eglGetProcAddress\0") };
        let get_proc_address =
            *get_proc_address.map_err(|e| format!("OpenGL cannot be used: {name}: {e}"))?;
        let api = ffi::Egl::load_with(|name| {
            let name = CString::new(name).expect("a name from the registry");
            // SAFETY: only looked up. What the library does not export, EGL may know.
            unsafe {
                let exported = library.get::<*const c_void>(name.as_bytes_with_nul());
                exported.map_or_else(|_| get_proc_address(name.as_ptr()), |function| *function)
            }
        });
        // SAFETY: this may be asked without a display; older libraries answer null.
        let extensions =
            unsafe { Extensions::read(api.QueryString(ffi::NO_DISPLAY, ffi::EXTENSIONS as i32)) };
        debug!(?extensions, "EGL is open");
        let egl = Self {
            api,
            extensions,
            get_proc_address,
            _library: library,
        };
        egl.take_messages();
        Ok(egl)
    }

    /// The function `name` of EGL or GL, or null.
    pub fn function(&self, name: &str) -> *const c_void {
        let Ok(name) = CString::new(name) else {
            return std::ptr::null();
        };
        // SAFETY: EGL only looks the name up.
        unsafe { (self.get_proc_address)(name.as_ptr()) }
    }

    /// Why the last call of this thread did not work.
    pub fn error(&self) -> EglError {
        // SAFETY: always allowed.
        EglError(unsafe { self.api.GetError() } as u32)
    }

    /// The answer of a call that says whether it worked.
    pub fn done(&self, answer: ffi::types::EGLBoolean) -> Result<(), EglError> {
        if answer == ffi::TRUE {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    /// The answer of a call that gives something, or null.
    pub fn given(&self, answer: *const c_void) -> Result<*const c_void, EglError> {
        if answer.is_null() {
            Err(self.error())
        } else {
            Ok(answer)
        }
    }

    /// Writes what the driver has to say to our log.
    fn take_messages(&self) {
        // `EGL_KHR_debug`, whose callback the registry here cannot describe.
        const CRITICAL: isize = 0x33B9;
        const ERROR: isize = 0x33BA;
        const WARN: isize = 0x33BB;
        const INFO: isize = 0x33BC;
        type Callback = extern "system" fn(
            EGLenum,
            *const c_char,
            i32,
            *const c_void,
            *const c_void,
            *const c_char,
        );
        type Control = unsafe extern "system" fn(Option<Callback>, *const isize) -> i32;

        extern "system" fn log(
            error: EGLenum,
            command: *const c_char,
            kind: i32,
            _thread: *const c_void,
            _object: *const c_void,
            message: *const c_char,
        ) {
            let text = |text: *const c_char| {
                // SAFETY: EGL gives null or a string of C, for as long as this runs.
                (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy())
            };
            // A panic must not go through the driver.
            let _ = catch_unwind(|| {
                let (command, message) = (text(command), text(message));
                let command = command.as_deref().unwrap_or("EGL");
                let message = message.as_deref().unwrap_or("");
                let error = EglError(error);
                match kind as isize {
                    CRITICAL | ERROR => error!("{command}: {error}: {message}"),
                    WARN => warn!("{command}: {error}: {message}"),
                    _ => info!("{command}: {message}"),
                }
            });
        }

        if !self.extensions.has("EGL_KHR_debug") {
            return;
        }
        let control = self.function("eglDebugMessageControlKHR");
        if control.is_null() {
            return;
        }
        let on = ffi::TRUE as isize;
        let none = ffi::NONE as isize;
        let wanted = [CRITICAL, on, ERROR, on, WARN, on, INFO, on, none];
        // SAFETY: the type that the extension gives this function, and a list that ends with `NONE`.
        // Without the messages everything else still works.
        unsafe {
            let control: Control = std::mem::transmute(control);
            control(Some(log), wanted.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_library_the_reason_is_said() {
        let why = Egl::open("libEGL-of-nobody.so.1")
            .err()
            .expect("no such library");
        assert!(
            why.starts_with("OpenGL cannot be used, since libEGL-of-nobody.so.1 of the graphics"),
            "{why}"
        );
    }

    #[test]
    fn a_missing_extension_is_named_with_what_needs_it() {
        let some = CString::new("EGL_one  EGL_two ").unwrap();
        // SAFETY: a string of C.
        let extensions = unsafe { Extensions::read(some.as_ptr()) };
        assert!(extensions.need("EGL_two", "nothing").is_ok());
        let why = extensions.need("EGL_three", "a window").unwrap_err();
        assert_eq!(
            why.to_string(),
            "render backend error: the graphics driver lacks EGL_three, which a window needs"
        );
        // SAFETY: null is allowed.
        assert!(!unsafe { Extensions::read(std::ptr::null()) }.has(""));
    }
}
