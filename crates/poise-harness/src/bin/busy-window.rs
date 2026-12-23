//! `busy-window`: a window that draws all the time, whether anybody sees it or not.
//!
//! Commits a new red buffer 20 times a second and waits for no frame callback, as a client that
//! runs its own clock does. A line on stdin makes it draw one green buffer and stop; it then says
//! how many buffers it committed and how many came back. Ends with stdin.
//! `dev/run-vkms.sh` runs it behind the lock.

use std::io::BufRead;
use std::path::Path;
use std::sync::mpsc::{TryRecvError, channel};
use std::time::Duration;

use poise_harness::raw_client::RawClient;

const SIZE: (i32, i32) = (400, 300);

fn main() {
    let dir = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let name = std::env::var("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    let mut app = RawClient::connect(&Path::new(&dir).join(name));
    let window = app.window("busy");
    let (line, lines) = channel::<()>();
    std::thread::spawn(move || {
        for _ in std::io::stdin().lock().lines() {
            let _ = line.send(());
        }
    });
    let mut buffers = Vec::new();
    let mut stopped = false;
    while !app.closed {
        match lines.try_recv() {
            Ok(()) => {
                stopped = true;
                buffers.push(app.draw(window.surface, SIZE.0, SIZE.1, 0xff10_e020));
                app.roundtrip();
                let back = buffers.iter().filter(|&&b| app.count(b, "release") > 0);
                println!("committed {} released {}", buffers.len(), back.count());
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        if !stopped {
            let red = 0xffe0_1000 | (buffers.len() as u32 & 0x1f);
            buffers.push(app.draw(window.surface, SIZE.0, SIZE.1, red));
        }
        app.idle(Duration::from_millis(50));
    }
}
