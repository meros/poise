//! Record every frame a compositor draws, for comparing how two compositors show the same thing
//! frame by frame (Poise against SwayFX, for example).
//!
//! `cargo run -p poise-harness --example frame_recorder -- <out dir> <seconds> [x,y,w,h]`
//!
//! Connects to `$WAYLAND_DISPLAY`, asks `zwlr_screencopy_manager_v1` for the first output (or a
//! logical region of it) with `copy_with_damage`, so each capture returns at the next frame that
//! changed something, and writes it as `NNNN.rgba` (raw RGBA8) with a line in `index.tsv`:
//! frame number, milliseconds since start, width, height and the damage rectangles. `ffmpeg -f
//! rawvideo -pix_fmt rgba -s WxH -i NNNN.rgba NNNN.png` turns one into a picture.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use poise_harness::capture::CaptureClient;
use wayland_client::protocol::wl_shm;

fn main() {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().expect("out dir"));
    let secs: f64 = args.next().map_or(10.0, |s| s.parse().expect("seconds"));
    let region = args.next().map(|r| {
        let v: Vec<i32> = r.split(',').map(|n| n.parse().expect("x,y,w,h")).collect();
        (v[0], v[1], v[2], v[3])
    });
    std::fs::create_dir_all(&out).expect("out dir");
    let runtime = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let display = std::env::var("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    let socket = if display.starts_with('/') {
        PathBuf::from(display)
    } else {
        PathBuf::from(runtime).join(display)
    };
    let mut client = CaptureClient::connect(&socket);
    let mut index = std::fs::File::create(out.join("index.tsv")).expect("index");
    let start = Instant::now();
    let end = start + Duration::from_secs_f64(secs);
    let mut n = 0u32;
    // The first capture is a full one, so later frames have a picture to compare with.
    let mut with_damage = false;
    let mut target = None;
    while Instant::now() < end {
        let frame = client.wlr_request(false, region);
        let Some((format, w, h, _)) = client.state.events.wlr_buffer else {
            eprintln!("no shm buffer offered");
            return;
        };
        let t = target.get_or_insert_with(|| {
            client.create_shm_target(w, h, wl_shm::Format::try_from(format).expect("format"))
        });
        if with_damage {
            frame.copy_with_damage(&t.buffer);
        } else {
            frame.copy(&t.buffer);
        }
        with_damage = true;
        while !(client.state.events.ready || client.state.events.failed) {
            client
                .queue
                .blocking_dispatch(&mut client.state)
                .expect("dispatch");
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        frame.destroy();
        if client.state.events.failed {
            eprintln!("frame {n} failed");
            continue;
        }
        let rgba = t.read_frame();
        std::fs::write(out.join(format!("{n:04}.rgba")), &rgba.data).expect("write frame");
        let damage: Vec<String> = client
            .state
            .events
            .damage
            .iter()
            .map(|(x, y, w, h)| format!("{x},{y},{w},{h}"))
            .collect();
        writeln!(index, "{n}\t{ms:.1}\t{w}\t{h}\t{}", damage.join(" ")).expect("index");
        n += 1;
    }
    eprintln!("{n} frames in {}", out.display());
}
