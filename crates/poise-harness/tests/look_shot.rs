//! Pictures of a whole Poise from a script, at the scale of its screens: to look at a look.
//!
//! Not a check: it runs only when asked, with a script and a folder for the PNGs.
//!
//! ```sh
//! POISE_SHOT_SCRIPT=scenes.txt POISE_SHOT_DIR=/tmp/shots \
//!   cargo nextest run -p poise-harness look_shot:: --run-ignored only
//! ```
//!
//! A line of the script is a command for Poise, or one of these:
//!
//! - `screen <w> <h> <scale> [<w> <h> <scale>]`: starts Poise anew with a config of `config` lines
//! - `config <line>`: for the next `screen`
//! - `open <title> [| <app id>]`: a window with lines like those of a text
//! - `panel`: a bar at the top
//! - `popup`: a popup of a new window
//! - `lock`, `unlock`
//! - `to <x> <y>`, `press`, `release`, `click`, `key <code>`, `wait <ms>`
//! - `settle`: until nothing moves; `now`: the next picture is taken at once
//! - `shot <name>`: a picture of the first screen; `shot2 <name>` of the second

use std::path::PathBuf;
use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::capture::CaptureClient;
use poise_harness::common::{lock, unlock};
use poise_harness::raw_client::RawClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<WaylandTestClient>,
    raw: Vec<RawClient>,
    locker: Option<WaylandTestClient>,
    _dir: tempfile::TempDir,
}

impl Desk {
    fn start(size: &[f32], config: &str) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("config");
        std::fs::write(&path, config).expect("write");
        let config = PoiseConfig::load_file(&path)
            .unwrap_or_else(|err| PoiseConfig::unreadable(Some(&path), &err));
        let comp = HeadlessCompositor::start_with_gles_from_file(
            size[0] as u32,
            size[1] as u32,
            config,
            path,
        );
        let desk = Self {
            comp,
            apps: Vec::new(),
            raw: Vec::new(),
            locker: None,
            _dir: dir,
        };
        desk.run(&format!("output HEADLESS-1 scale {} pos 0 0", size[2]));
        if let [_, _, scale, w, h, second] = *size {
            desk.run(&format!("poise_add_virtual_output DP-1 {w} {h}"));
            let x = (size[0] / scale).round();
            desk.run(&format!("output DP-1 scale {second} pos {x} 0"));
            desk.run("focus output HEADLESS-1");
        }
        desk
    }

    fn run(&self, line: &str) {
        let reply = self.comp.run_command(line);
        if !reply.contains("\"success\": true") || reply.contains("\"success\": false") {
            eprintln!("{line}: {reply}");
        }
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            for (i, app) in self.apps.iter_mut().enumerate() {
                app.pump(Duration::from_millis(15));
                draw_text(app, i);
            }
            self.comp.tick_ms(400.0);
        }
    }

    fn shot(&self, name: &str, second: bool) {
        let dir = PathBuf::from(std::env::var("POISE_SHOT_DIR").expect("POISE_SHOT_DIR"));
        std::fs::create_dir_all(&dir).expect("the folder for the pictures");
        let mut client = CaptureClient::connect(&self.comp.wayland_socket);
        if second {
            client.state.output = client.state.outputs.get(1).cloned();
        }
        let out = dir.join(format!("{name}.png"));
        match client.capture_wlr(None) {
            Ok(frame) => frame.save_png(&out).expect("save"),
            Err(err) => return eprintln!("{name}: {err}"),
        }
        eprintln!("{}", out.display());
    }
}

#[test]
#[ignore = "draws pictures from a script; see the module docs"]
fn a_script_of_pictures() {
    let script = std::env::var("POISE_SHOT_SCRIPT").expect("POISE_SHOT_SCRIPT");
    let script = std::fs::read_to_string(script).expect("the script");
    let mut config = String::from("xwayland disable\n");
    let mut desk: Option<Desk> = None;
    for line in script.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "config" => {
                config.push_str(rest);
                config.push('\n');
                continue;
            }
            "screen" => {
                drop(desk.take());
                let size: Vec<f32> = rest.split(' ').map(|n| n.parse().expect("size")).collect();
                desk = Some(Desk::start(&size, &config));
                config = String::from("xwayland disable\n");
                continue;
            }
            _ => {}
        }
        let desk = desk.as_mut().expect("`screen` comes first");
        match word {
            "open" => {
                let (title, app) = rest.split_once(" | ").unwrap_or((rest, rest));
                let mut client = WaylandTestClient::connect(&desk.comp.wayland_socket);
                client.open_toplevel_asking(title, app, poise_harness::AppBar::Server);
                desk.apps.push(client);
                desk.settle();
            }
            "panel" => {
                let mut client = WaylandTestClient::connect(&desk.comp.wayland_socket);
                let across = Anchor::Top | Anchor::Left | Anchor::Right;
                client.open_layer_surface_anchored("bar", across, 0, 28, 28);
                std::mem::forget(client);
            }
            "popup" => {
                let mut raw = RawClient::connect(&desk.comp.wayland_socket);
                let window = raw.window("With a popup");
                raw.popup(window.xdg);
                desk.raw.push(raw);
            }
            "lock" => desk.locker = Some(lock(&desk.comp)),
            "unlock" => unlock(desk.locker.as_mut().expect("locked")),
            "to" => {
                desk.run(&format!("poise_motion_abs {rest}"));
                desk.comp.tick_ms(16.0);
            }
            "press" => desk.run("poise_button 272 1"),
            "release" => desk.run("poise_button 272 0"),
            "click" => {
                desk.run("poise_button 272 1");
                desk.run("poise_button 272 0");
            }
            "key" => {
                desk.run(&format!("poise_key {rest} 1"));
                desk.run(&format!("poise_key {rest} 0"));
            }
            "wait" => std::thread::sleep(Duration::from_millis(rest.parse().expect("ms"))),
            "settle" => desk.settle(),
            "shot" | "shot2" => {
                desk.settle();
                desk.shot(rest, word == "shot2");
            }
            // As the frame is now: no client draws again before it.
            "now" => desk.shot(rest, false),
            _ => desk.run(line),
        }
    }
}

/// Lines like those of a text, at the size the client was last asked for.
fn draw_text(client: &mut WaylandTestClient, n: usize) {
    const COLORS: [([u8; 3], [u8; 3]); 4] = [
        ([255, 255, 255], [70, 70, 90]),
        ([40, 40, 40], [168, 153, 132]),
        ([242, 229, 188], [80, 73, 69]),
        ([29, 32, 33], [104, 157, 106]),
    ];
    let (paper, ink) = COLORS[n % 4];
    let (w, h) = client.state.last_configure_size.unwrap_or((480, 300));
    let or = |v: i32, d: usize| if v > 0 { v as usize } else { d };
    let (w, h) = (or(w, 480), or(h, 300));
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let line = y.saturating_sub(18) / 20;
        let end = 120 + line * 97 % 330;
        let written = y >= 18 && y % 20 < 7 && y + 24 < h && line % 7 != 5;
        for x in 0..w {
            let word = (x + line * 31) % 67 < 56;
            let on = written && x >= 20 + line % 3 * 16 && x < end.min(w - 1) && word;
            let [r, g, b] = if on { ink } else { paper };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    client.commit_rgba_shm_buffer(w as u32, h as u32, &rgba);
}
