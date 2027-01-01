//! libinput's plugins: fixes for odd mice and keyboards that people put in `/etc/libinput/plugins`.
//! libinput runs them only when it is asked to, and knows them since 1.30.

use std::ffi::{CStr, c_int, c_void};
use std::io;

use ::input::{AsRaw, Libinput, ffi};
use tracing::{debug, warn};

type AppendDefaultPaths = unsafe extern "C" fn(*mut ffi::libinput);
type LoadPlugins = unsafe extern "C" fn(*mut ffi::libinput, c_int) -> c_int;

/// Only before libinput looks for devices.
pub(super) fn load(context: &Libinput) {
    let paths = function(c"libinput_plugin_system_append_default_paths");
    let load = function(c"libinput_plugin_system_load_plugins");
    let (Some(paths), Some(load)) = (paths, load) else {
        debug!("this libinput is older than plugins");
        return;
    };
    // SAFETY: libinput.h of 1.30 and later declares them like this, and the context is alive.
    let result = unsafe {
        let paths = std::mem::transmute::<*mut c_void, AppendDefaultPaths>(paths);
        let load = std::mem::transmute::<*mut c_void, LoadPlugins>(load);
        paths(context.as_raw_mut());
        load(context.as_raw_mut(), 0)
    };
    match -result {
        ..=0 => {}
        libc::ENOSYS => debug!("this libinput was built without plugins"),
        code => {
            let err = io::Error::from_raw_os_error(code);
            warn!("libinput cannot load its plugins: {err}");
        }
    }
}

/// A function of the libinput that this program is linked with, if it has it.
fn function(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: the name ends with a zero, and nothing is called here.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!found.is_null()).then_some(found)
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::path::Path;

    use ::input::{Libinput, LibinputInterface};

    use super::{function, load};

    struct NoDevices;

    impl LibinputInterface for NoDevices {
        fn open_restricted(&mut self, _: &Path, _: i32) -> Result<OwnedFd, i32> {
            Err(libc::ENODEV)
        }

        fn close_restricted(&mut self, _: OwnedFd) {}
    }

    /// That a plugin does something is in `dev/devices/test.py`.
    #[test]
    fn a_function_is_found_only_where_libinput_has_it() {
        // The linker leaves libinput out of a program that does not use it.
        load(&Libinput::new_from_path(NoDevices));
        assert!(function(c"libinput_udev_assign_seat").is_some());
        assert!(function(c"libinput_of_another_century").is_none());
    }
}
