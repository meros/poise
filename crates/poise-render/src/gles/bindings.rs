//! The functions and constants of EGL and OpenGL ES, written by `build.rs`.

/// EGL. A function that the driver lacks panics when it is called, so its extension is asked for
/// first.
#[allow(warnings, clippy::all, clippy::pedantic, clippy::nursery)]
pub mod egl {
    use std::ffi::{c_long, c_void};

    // The types that `eglplatform.h` and `khrplatform.h` have, by the names that the bindings use.
    pub type khronos_utime_nanoseconds_t = khronos_uint64_t;
    pub type khronos_uint64_t = u64;
    pub type khronos_ssize_t = c_long;
    pub type EGLint = i32;
    pub type EGLNativeDisplayType = *const c_void;
    pub type EGLNativePixmapType = *const c_void;
    pub type EGLNativeWindowType = *const c_void;
    pub type NativeDisplayType = EGLNativeDisplayType;
    pub type NativePixmapType = EGLNativePixmapType;
    pub type NativeWindowType = EGLNativeWindowType;

    include!(concat!(env!("OUT_DIR"), "/egl.rs"));

    /// `EGL_EXT_device_drm_render_node`, which is younger than the registry here.
    pub const DRM_RENDER_NODE_FILE_EXT: types::EGLenum = 0x3377;
}

/// OpenGL ES.
#[allow(warnings, clippy::all, clippy::pedantic, clippy::nursery)]
pub mod gles {
    include!(concat!(env!("OUT_DIR"), "/gles.rs"));
}
