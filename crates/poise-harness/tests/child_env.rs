//! Apps launched by Poise get the library environment from before Poise's wrapper changed it.
//!
//! Keep this the only test in the file: it edits the process environment.

use std::time::{Duration, Instant};

use poise_harness::HeadlessCompositor;

#[test]
fn exec_restores_library_environment() {
    // SAFETY: the only test in this binary, and no compositor thread runs yet.
    unsafe {
        std::env::set_var("LD_LIBRARY_PATH", "/poise/lib:/caller/lib");
        std::env::set_var("POISE_ORIG_LD_LIBRARY_PATH", "=/caller/lib");
        std::env::set_var("__EGL_VENDOR_LIBRARY_FILENAMES", "/poise/egl.json");
        std::env::set_var("POISE_ORIG___EGL_VENDOR_LIBRARY_FILENAMES", "");
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let out = dir.path().join("env");
    let compositor = HeadlessCompositor::start(640, 480);
    compositor.run_command(&format!(
        "exec env > {0}.tmp && mv {0}.tmp {0}",
        out.display()
    ));

    let deadline = Instant::now() + Duration::from_secs(10);
    while !out.exists() {
        assert!(Instant::now() < deadline, "exec'd command never ran");
        std::thread::sleep(Duration::from_millis(20));
    }
    let env = std::fs::read_to_string(&out).expect("read env dump");
    assert!(
        env.lines().any(|l| l == "LD_LIBRARY_PATH=/caller/lib"),
        "{env}"
    );
    assert!(!env.contains("__EGL_VENDOR_LIBRARY_FILENAMES"), "{env}");
    assert!(!env.contains("POISE_ORIG_"), "{env}");
    assert!(env.contains("WAYLAND_DISPLAY="), "{env}");
}
