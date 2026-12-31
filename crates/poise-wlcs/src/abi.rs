//! What WLCS and a compositor's library agree on, written from the documentation of its interface
//! (`wlcs/display_server.h`, `pointer.h` and `touch.h` of WLCS 1.8). Nothing of WLCS is copied here.

use std::ffi::{c_char, c_int};

/// `wl_fixed_t`: 24 bits before the point and 8 after it.
pub type Fixed = i32;

pub fn from_fixed(value: Fixed) -> f64 {
    f64::from(value) / 256.0
}

/// A `wl_display` of libwayland-client.
#[repr(C)]
pub struct WlDisplay {
    _private: [u8; 0],
}

/// A `wl_surface` of libwayland-client.
#[repr(C)]
pub struct WlSurface {
    _private: [u8; 0],
}

/// What the library exports under the name `wlcs_server_integration`.
#[repr(C)]
pub struct ServerIntegration {
    pub version: u32,
    pub create_server: unsafe extern "C" fn(c_int, *const *const c_char) -> *mut DisplayServer,
    pub destroy_server: unsafe extern "C" fn(*mut DisplayServer),
}

/// Version 2: version 3 adds a way to run on WLCS's own thread, which we do not need.
#[repr(C)]
pub struct DisplayServer {
    pub version: u32,
    pub start: unsafe extern "C" fn(*mut DisplayServer),
    pub stop: unsafe extern "C" fn(*mut DisplayServer),
    pub create_client_socket: unsafe extern "C" fn(*mut DisplayServer) -> c_int,
    pub position_window_absolute:
        unsafe extern "C" fn(*mut DisplayServer, *mut WlDisplay, *mut WlSurface, c_int, c_int),
    pub create_pointer: unsafe extern "C" fn(*mut DisplayServer) -> *mut Pointer,
    pub create_touch: unsafe extern "C" fn(*mut DisplayServer) -> *mut Touch,
    pub get_descriptor: unsafe extern "C" fn(*const DisplayServer) -> *const Descriptor,
}

#[repr(C)]
pub struct Extension {
    pub name: *const c_char,
    pub version: u32,
}

#[repr(C)]
pub struct Descriptor {
    pub version: u32,
    pub num_extensions: usize,
    pub supported_extensions: *const Extension,
}

// SAFETY: nothing writes to it, and it points to constants only.
unsafe impl Sync for Descriptor {}

#[repr(C)]
pub struct Pointer {
    pub version: u32,
    pub move_absolute: unsafe extern "C" fn(*mut Pointer, Fixed, Fixed),
    pub move_relative: unsafe extern "C" fn(*mut Pointer, Fixed, Fixed),
    pub button_up: unsafe extern "C" fn(*mut Pointer, c_int),
    pub button_down: unsafe extern "C" fn(*mut Pointer, c_int),
    pub destroy: unsafe extern "C" fn(*mut Pointer),
}

/// The documentation says that places are [`Fixed`], as those of a pointer. WLCS 1.8.1 gives whole pixels.
#[repr(C)]
pub struct Touch {
    pub version: u32,
    pub touch_down: unsafe extern "C" fn(*mut Touch, c_int, c_int),
    pub touch_move: unsafe extern "C" fn(*mut Touch, c_int, c_int),
    pub touch_up: unsafe extern "C" fn(*mut Touch),
    pub destroy: unsafe extern "C" fn(*mut Touch),
}
