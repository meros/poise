//! `picture-taker <wayland socket>`: a program that takes pictures of the screen and of windows, for
//! tests of who may have them. Poise goes by the process that asks and by the name of its program,
//! so this is a program of its own; a copy called `xdg-desktop-portal-…` is a portal.
//!
//! Each line on stdin is one order, and each gets `ok` or `failed <why>` as its answer:
//!
//! - `screen <file>`: `wlr-screencopy`, as `grim` did it
//! - `change <file>`: the same with `copy_with_damage`, as `wf-recorder` does it
//! - `session <file>`: the next picture of an `ext-image-copy-capture` session of the screen
//! - `window <file> <title>`: the same of a window
//! - `panel <namespace> <argb> <x> <y> <w> <h>`: open or draw again a layer surface
//! - `menu <argb> <x> <y> <w> <h>`: open a menu of it, at a place in it
//!
//! A picture is written as its width and height (`u32`) and its RGBA bytes.

use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;

use poise_harness::WaylandTestClient;
use poise_harness::capture::CaptureClient;
use poise_render::RgbaFrame;
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

struct Taker {
    socket: std::path::PathBuf,
    screens: CaptureClient,
    /// Each session has a connection of its own: the client keeps the events of one.
    sessions: HashMap<String, (CaptureClient, ExtImageCopyCaptureSessionV1)>,
    panel: Option<WaylandTestClient>,
}

impl Taker {
    fn change(&mut self) -> Result<RgbaFrame, String> {
        let c = &mut self.screens;
        let frame = c.wlr_request(false, None);
        let (format, w, h, _) = c.state.events.wlr_buffer.ok_or("no buffer event")?;
        let format = Format::try_from(format).map_err(|_| "bad format")?;
        let target = c.create_shm_target(w, h, format);
        frame.copy_with_damage(&target.buffer);
        let came = c.wait_until(|e| e.ready || e.failed);
        frame.destroy();
        if !came || c.state.events.failed {
            return Err("no picture".into());
        }
        Ok(target.read_frame())
    }

    fn session(&mut self, title: Option<&str>) -> Result<RgbaFrame, String> {
        let (client, session) = self
            .sessions
            .entry(title.unwrap_or_default().to_string())
            .or_insert_with(|| {
                let mut client = CaptureClient::connect(&self.socket);
                let session = match title {
                    Some(title) => client.ext_toplevel_session(title),
                    None => client.ext_output_session(),
                };
                (client, session)
            });
        if client.state.events.session_stopped {
            return Err("stopped".into());
        }
        Ok(client.capture_ext(session, Format::Argb8888)?.0)
    }

    fn panel(&mut self, words: &[&str]) -> Result<(), String> {
        let [namespace, argb, x, y, w, h] = words else {
            return Err("panel <namespace> <argb> <x> <y> <w> <h>".into());
        };
        let number = |s: &str| s.parse::<i32>().map_err(|e| e.to_string());
        let (x, y, w, h) = (number(x)?, number(y)?, number(w)?, number(h)?);
        let argb = u32::from_str_radix(argb, 16).map_err(|e| e.to_string())?;
        let panel = self.panel.get_or_insert_with(|| {
            let mut panel = WaylandTestClient::connect(&self.socket);
            panel.open_layer_surface_configured(
                zwlr_layer_shell_v1::Layer::Overlay,
                namespace,
                zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left,
                (y, 0, 0, x),
                (w as u32, h as u32),
                -1,
                zwlr_layer_surface_v1::KeyboardInteractivity::None,
                None,
            );
            panel
        });
        panel.commit_solid_shm_buffer(argb);
        panel.pump(std::time::Duration::from_millis(30));
        Ok(())
    }

    fn menu(&mut self, words: &[&str]) -> Result<(), String> {
        let ([argb, x, y, w, h], Some(panel)) = (words, &mut self.panel) else {
            return Err("menu <argb> <x> <y> <w> <h>, of a panel".into());
        };
        let number = |s: &str| s.parse::<i32>().map_err(|e| e.to_string());
        let (x, y, w, h) = (number(x)?, number(y)?, number(w)?, number(h)?);
        let argb = u32::from_str_radix(argb, 16).map_err(|e| e.to_string())?;
        let qh = panel.queue.handle();
        let shell = panel.state.wm_base.clone().ok_or("no xdg_wm_base")?;
        let positioner = shell.create_positioner(&qh, ());
        positioner.set_size(w, h);
        positioner.set_anchor_rect(x, y, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        let compositor = panel.state.compositor.clone().ok_or("no wl_compositor")?;
        let surface = compositor.create_surface(&qh, ());
        let xdg = shell.get_xdg_surface(&surface, &qh, ());
        let popup = xdg.get_popup(None, &positioner, &qh, ());
        let layer = panel.state.layer_surface.as_ref().ok_or("no panel")?;
        layer.get_popup(&popup);
        surface.commit();
        if !panel.pump_until(|s| s.popup_configures.iter().any(|(p, _)| *p == popup)) {
            return Err("the menu got no configure".into());
        }
        panel.commit_framed_buffer(&surface, &xdg, (w, h), 0, 1, argb);
        panel.pump(std::time::Duration::from_millis(30));
        Ok(())
    }

    fn obey(&mut self, line: &str) -> Result<(), String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (file, picture) = match words.as_slice() {
            ["screen", file] => (file, self.screens.capture_wlr(None)?),
            ["change", file] => (file, self.change()?),
            ["session", file] => (file, self.session(None)?),
            ["window", file, title] => (file, self.session(Some(title))?),
            ["panel", rest @ ..] => return self.panel(rest),
            ["menu", rest @ ..] => return self.menu(rest),
            _ => return Err(format!("what is {line:?}?")),
        };
        let mut bytes = Vec::with_capacity(picture.data.len() + 8);
        bytes.extend(picture.width.to_ne_bytes());
        bytes.extend(picture.height.to_ne_bytes());
        bytes.extend(&picture.data);
        std::fs::write(file, bytes).map_err(|e| e.to_string())
    }
}

fn main() {
    let socket = std::env::args().nth(1).expect("the wayland socket");
    let mut taker = Taker {
        screens: CaptureClient::connect(Path::new(&socket)),
        socket: socket.into(),
        sessions: HashMap::new(),
        panel: None,
    };
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        match taker.obey(&line) {
            Ok(()) => println!("ok"),
            Err(why) => println!("failed {}", why.replace('\n', " ")),
        }
    }
}
