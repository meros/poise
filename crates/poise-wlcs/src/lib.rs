//! The library that WLCS, the Wayland conformance suite, loads to test Poise. `dev/run-wlcs.sh`
//! builds it and runs WLCS with it; docs/internals/TESTING.md says more.
//!
//! For each test WLCS makes a server, and gets a headless Poise of its own ([`desk`]). WLCS calls from
//! one thread at a time.

mod abi;
mod desk;

use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;

use abi::{
    Descriptor, DisplayServer, Fixed, Pointer, ServerIntegration, Touch, WlDisplay, WlSurface,
    from_fixed,
};
use desk::Desk;

/// No list of protocols. With one, a test fails if Poise does not offer a protocol from the list.
/// Without one it is skipped, and the expected results say which tests are.
static DESCRIPTOR: Descriptor = Descriptor {
    version: 1,
    num_extensions: 0,
    supported_extensions: ptr::null(),
};

#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static wlcs_server_integration: ServerIntegration = ServerIntegration {
    version: 1,
    create_server,
    destroy_server,
};

/// WLCS sees the first field only, and gives us its address.
#[repr(C)]
struct Server {
    hooks: DisplayServer,
    desk: Option<Desk>,
}

#[repr(C)]
struct OurPointer {
    hooks: Pointer,
    server: *mut Server,
}

#[repr(C)]
struct OurTouch {
    hooks: Touch,
    server: *mut Server,
    slot: u32,
}

/// # Safety
/// `server` is from [`create_server`] and not destroyed, and nothing else uses its desk.
unsafe fn desk<'a>(server: *mut Server) -> &'a mut Desk {
    // SAFETY: as the caller promises.
    let desk = unsafe { &mut (*server).desk };
    desk.as_mut().expect("WLCS has started the server")
}

unsafe extern "C" fn create_server(_: c_int, _: *const *const c_char) -> *mut DisplayServer {
    let hooks = DisplayServer {
        version: 2,
        start,
        stop,
        create_client_socket,
        position_window_absolute,
        create_pointer,
        create_touch,
        get_descriptor,
    };
    Box::into_raw(Box::new(Server { hooks, desk: None })).cast()
}

unsafe extern "C" fn destroy_server(server: *mut DisplayServer) {
    // SAFETY: it is from `create_server`, and WLCS is done with it.
    drop(unsafe { Box::from_raw(server.cast::<Server>()) });
}

unsafe extern "C" fn get_descriptor(_: *const DisplayServer) -> *const Descriptor {
    &DESCRIPTOR
}

unsafe extern "C" fn start(server: *mut DisplayServer) {
    // SAFETY: it is from `create_server`.
    unsafe { (*server.cast::<Server>()).desk = Some(Desk::start()) };
}

unsafe extern "C" fn stop(server: *mut DisplayServer) {
    // SAFETY: it is from `create_server`. This waits for Poise to end.
    unsafe { (*server.cast::<Server>()).desk = None };
}

unsafe extern "C" fn create_client_socket(server: *mut DisplayServer) -> c_int {
    // SAFETY: a started server.
    let desk = unsafe { desk(server.cast()) };
    desk.new_app().unwrap_or_else(|error| {
        eprintln!("poise-wlcs: an app cannot connect: {error}");
        -1
    })
}

unsafe extern "C" fn position_window_absolute(
    server: *mut DisplayServer,
    display: *mut WlDisplay,
    surface: *mut WlSurface,
    x: c_int,
    y: c_int,
) {
    // SAFETY: a started server, and live objects of the libwayland-client that WLCS has loaded; the
    // two functions have these signatures there.
    let (desk, file, id) = unsafe {
        let get_fd: unsafe extern "C" fn(*mut WlDisplay) -> c_int =
            std::mem::transmute(of_wlcs(c"wl_display_get_fd"));
        let get_id: unsafe extern "C" fn(*mut WlSurface) -> u32 =
            std::mem::transmute(of_wlcs(c"wl_proxy_get_id"));
        (desk(server.cast()), get_fd(display), get_id(surface))
    };
    desk.place(file as RawFd, id, x, y);
}

/// A function of a library that WLCS brings along.
fn of_wlcs(name: &CStr) -> *mut c_void {
    // SAFETY: a name that ends in zero.
    let function = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    assert!(!function.is_null(), "WLCS has no {name:?}");
    function
}

unsafe extern "C" fn create_pointer(server: *mut DisplayServer) -> *mut Pointer {
    let hooks = Pointer {
        version: 1,
        move_absolute,
        move_relative,
        button_up,
        button_down,
        destroy: destroy_pointer,
    };
    let server = server.cast();
    Box::into_raw(Box::new(OurPointer { hooks, server })).cast()
}

/// Run a command for `pointer`.
///
/// # Safety
/// `pointer` is from [`create_pointer`], and its server runs.
unsafe fn with_pointer(pointer: *mut Pointer, command: &str) {
    // SAFETY: as the caller promises.
    unsafe { desk((*pointer.cast::<OurPointer>()).server) }.point(command);
}

unsafe extern "C" fn move_absolute(pointer: *mut Pointer, x: Fixed, y: Fixed) {
    let command = format!("poise_motion_abs {} {}", from_fixed(x), from_fixed(y));
    // SAFETY: WLCS uses a pointer while its server runs.
    unsafe { with_pointer(pointer, &command) };
}

unsafe extern "C" fn move_relative(pointer: *mut Pointer, dx: Fixed, dy: Fixed) {
    let command = format!("poise_motion_rel {} {}", from_fixed(dx), from_fixed(dy));
    // SAFETY: as in `move_absolute`.
    unsafe { with_pointer(pointer, &command) };
}

unsafe extern "C" fn button_up(pointer: *mut Pointer, button: c_int) {
    // SAFETY: as in `move_absolute`.
    unsafe { with_pointer(pointer, &format!("poise_button {button} 0")) };
}

unsafe extern "C" fn button_down(pointer: *mut Pointer, button: c_int) {
    // SAFETY: as in `move_absolute`.
    unsafe { with_pointer(pointer, &format!("poise_button {button} 1")) };
}

unsafe extern "C" fn destroy_pointer(pointer: *mut Pointer) {
    // SAFETY: it is from `create_pointer`, and WLCS is done with it.
    drop(unsafe { Box::from_raw(pointer.cast::<OurPointer>()) });
}

unsafe extern "C" fn create_touch(server: *mut DisplayServer) -> *mut Touch {
    let hooks = Touch {
        version: 1,
        touch_down,
        touch_move,
        touch_up,
        destroy: destroy_touch,
    };
    let server: *mut Server = server.cast();
    // SAFETY: a started server.
    let slot = unsafe { desk(server) }.new_touch();
    let touch = OurTouch {
        hooks,
        server,
        slot,
    };
    Box::into_raw(Box::new(touch)).cast()
}

/// # Safety
/// `touch` is from [`create_touch`], and its server runs.
unsafe fn with_touch(touch: *mut Touch, what: &str, place: Option<(c_int, c_int)>) {
    let place = place.map(|(x, y)| (f64::from(x), f64::from(y)));
    // SAFETY: as the caller promises.
    unsafe {
        let touch = touch.cast::<OurTouch>();
        desk((*touch).server).touch(what, (*touch).slot, place);
    }
}

unsafe extern "C" fn touch_down(touch: *mut Touch, x: c_int, y: c_int) {
    // SAFETY: WLCS uses a touch while its server runs.
    unsafe { with_touch(touch, "down", Some((x, y))) };
}

unsafe extern "C" fn touch_move(touch: *mut Touch, x: c_int, y: c_int) {
    // SAFETY: as in `touch_down`.
    unsafe { with_touch(touch, "motion", Some((x, y))) };
}

unsafe extern "C" fn touch_up(touch: *mut Touch) {
    // SAFETY: as in `touch_down`.
    unsafe { with_touch(touch, "up", None) };
}

unsafe extern "C" fn destroy_touch(touch: *mut Touch) {
    // SAFETY: it is from `create_touch`, and WLCS is done with it.
    drop(unsafe { Box::from_raw(touch.cast::<OurTouch>()) });
}
