//! `lock-fader`: a lock client that stops in the middle of its fade.
//!
//! Locks the session on `WAYLAND_DISPLAY` with half-transparent surfaces on every output and says
//! `fading`. Says `locked` once the compositor confirms the lock, draws its first screen again for
//! each line on stdin, and unlocks when stdin ends.
//! `dev/run-vkms.sh` arms `lock_fade` first and pauses the session while this fades. Without
//! `lock_fade` this is a plain lock.

use std::io::BufRead;
use std::path::Path;
use std::sync::mpsc::{TryRecvError, channel};
use std::time::Duration;

use poise_harness::raw_client::{A, RawClient};

fn main() {
    let dir = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let name = std::env::var("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    let mut app = RawClient::connect(&Path::new(&dir).join(name));
    let manager = app.global("ext_session_lock_manager_v1");
    let modifier = app.global("wp_alpha_modifier_v1");
    let outputs = app.globals.get("wl_output").cloned().unwrap_or_default();
    let lock = app.call(manager, "lock", vec![]);
    let mut roles = Vec::new();
    for (global, version) in outputs {
        let output = app.bind("wl_output", global, version);
        let surface = app.surface();
        let alpha = app.call(modifier, "get_surface", vec![A::O(surface)]);
        app.call(alpha, "set_multiplier", vec![A::U(u32::MAX / 2)]);
        let args = vec![A::O(surface), A::O(output)];
        roles.push((app.call(lock, "get_lock_surface", args), surface));
    }
    let mut sizes = Vec::new();
    for &(role, surface) in &roles {
        let size = app.expect(role, "configure");
        let (w, h) = (size.word(1) as i32, size.word(2) as i32);
        app.draw(surface, w, h, 0xff20_2020);
        sizes.push((surface, w, h));
    }
    app.roundtrip();
    println!("fading");

    let (line, lines) = channel::<()>();
    std::thread::spawn(move || {
        for _ in std::io::stdin().lock().lines() {
            let _ = line.send(());
        }
    });
    let mut told = false;
    while !app.closed {
        match lines.try_recv() {
            Ok(()) => {
                if let Some(&(surface, w, h)) = sizes.first() {
                    app.draw(surface, w, h, 0xff40_2020);
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        app.pump(Duration::from_millis(20));
        if !told && app.count(lock, "locked") > 0 {
            told = true;
            println!("locked");
        }
    }
    if told && !app.closed {
        app.call(lock, "unlock_and_destroy", vec![]);
        app.roundtrip();
    }
}
