//! A picture that an app hands over turned (`wl_surface.set_buffer_transform`) looks as the same one
//! that is not: in every place where Poise draws a client's picture, with both renderers.

use poise_golden::Golden as _;
use poise_harness::HeadlessCompositor;
use poise_harness::capture::CaptureClient;
use poise_harness::common::{flat_config, run};
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::{A, RawClient, Window};
use poise_render::{RendererPreference, RgbaFrame};
use wayland_client::protocol::wl_shm::Format;

const W: i32 = 320;
const H: i32 = 180;
const RENDERERS: [RendererPreference; 2] = [RendererPreference::Gles, RendererPreference::Vulkan];

/// Every pixel differs from its neighbours, and no two corners are alike.
fn colour(x: i32, y: i32, (w, h): (i32, i32)) -> u32 {
    let edge = if (x / 6 + y / 4) % 2 == 0 { 0xc0 } else { 0x20 };
    let (r, g) = (x * 255 / w, y * 255 / h);
    0xff00_0000 | (r as u32) << 16 | (g as u32) << 8 | edge
}

/// Where the app stores the pixel that shows at `(x, y)` of a picture of `w` times `h`. The words
/// of `wl_output.transform`: flipped around the vertical axis first, then turned against the clock.
fn stored_at(turn: i32, (x, y): (i32, i32), (w, h): (i32, i32)) -> (i32, i32) {
    let x = if turn >= 4 { w - 1 - x } else { x };
    match turn % 4 {
        0 => (x, y),
        1 => (y, w - 1 - x),
        2 => (w - 1 - x, h - 1 - y),
        _ => (h - 1 - y, x),
    }
}

/// The picture `of` as it is stored, and its size there.
fn stored(turn: i32, size: (i32, i32), of: impl Fn(i32, i32) -> u32) -> ((i32, i32), Vec<u32>) {
    let (w, h) = size;
    let to = if turn % 2 == 1 { (h, w) } else { (w, h) };
    let mut pixels = vec![0; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let (bx, by) = stored_at(turn, (x, y), size);
            pixels[(by * to.0 + bx) as usize] = of(x, y);
        }
    }
    (to, pixels)
}

fn attach(app: &mut RawClient, surface: u32, turn: i32, size: (i32, i32)) {
    let ((w, h), pixels) = stored(turn, size, |x, y| colour(x, y, size));
    app.call(surface, "set_buffer_transform", vec![A::I(turn)]);
    app.draw_pixels(surface, w, h, &pixels);
}

struct Desk {
    comp: HeadlessCompositor,
    app: RawClient,
    window: Window,
}

fn desk(renderer: RendererPreference) -> Desk {
    let comp = HeadlessCompositor::start_with_renderer(W as u32, H as u32, flat_config(), renderer);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("turned");
    app.draw(window.surface, W, H, 0xff30_3030);
    app.roundtrip();
    Desk { comp, app, window }
}

impl Desk {
    fn screen(&mut self) -> RgbaFrame {
        self.app.roundtrip();
        self.comp.tick_ms(1000.0);
        self.comp.capture()
    }

    fn part(&mut self, at: (i32, i32)) -> u32 {
        let manager = self.app.global("wl_subcompositor");
        let part = self.app.surface();
        let of = vec![A::O(part), A::O(self.window.surface)];
        let role = self.app.call(manager, "get_subsurface", of);
        let at = vec![A::I(at.0), A::I(at.1)];
        self.app.call(role, "set_position", at);
        self.app.call(role, "set_desync", vec![]);
        self.app.call(self.window.surface, "commit", vec![]);
        part
    }

    fn viewport(&mut self, surface: u32, source: Option<[f64; 4]>, to: (i32, i32)) {
        let manager = self.app.global("wp_viewporter");
        let port = self.app.call(manager, "get_viewport", vec![A::O(surface)]);
        if let Some(source) = source {
            let args = source.map(A::F).into();
            self.app.call(port, "set_source", args);
        }
        let to = vec![A::I(to.0), A::I(to.1)];
        self.app.call(port, "set_destination", to);
    }

    /// `draw` with each turn gives the same screen.
    fn alike(&mut self, what: &str, draw: impl Fn(&mut RawClient, i32)) {
        let shot = |desk: &mut Self| desk.screen();
        self.all_alike(what, draw, shot);
    }

    fn all_alike(
        &mut self,
        what: &str,
        draw: impl Fn(&mut RawClient, i32),
        shot: impl Fn(&mut Self) -> RgbaFrame,
    ) {
        let before = shot(self);
        draw(&mut self.app, 0);
        let plain = shot(self);
        assert!(worst(&before, &plain).0 > 60, "{what}: nothing is drawn");
        for turn in 1..8 {
            draw(&mut self.app, turn);
            let turned = shot(self);
            let (off, at) = worst(&plain, &turned);
            assert!(off <= 3, "{what}, turn {turn}: {off} off at {at:?}");
        }
    }
}

/// The largest difference, and where it is.
fn worst(a: &RgbaFrame, b: &RgbaFrame) -> (u8, (usize, usize)) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let off = a.data.iter().zip(&b.data).map(|(a, b)| a.abs_diff(*b));
    let (i, off) = off.enumerate().max_by_key(|(_, d)| *d).expect("pixels");
    let pixel = i / 4;
    (off, (pixel % a.width as usize, pixel / a.width as usize))
}

#[test]
fn a_window() {
    for renderer in RENDERERS {
        let mut desk = desk(renderer);
        let surface = desk.window.surface;
        desk.alike("a window", |app, turn| attach(app, surface, turn, (W, H)));
        // Its scale counts in the same pixels.
        let double = |app: &mut RawClient, turn| {
            app.call(surface, "set_buffer_scale", vec![A::I(2)]);
            attach(app, surface, turn, (2 * W, 2 * H));
        };
        double(&mut desk.app, 0);
        let plain = desk.screen();
        for turn in 1..8 {
            double(&mut desk.app, turn);
            let off = worst(&plain, &desk.screen());
            assert!(off.0 <= 3, "scale 2, turn {turn}: {off:?}");
        }
    }
}

/// `wp_viewport.set_source` counts in the picture as it shows, and not as it is stored.
#[test]
fn a_part_of_a_window_at_a_fractional_scale() {
    for renderer in RENDERERS {
        let mut desk = desk(renderer);
        run(&desk.comp, "output HEADLESS-1 scale 1.5");
        let surface = desk.window.surface;
        let size = (W, H);
        desk.viewport(surface, None, (213, 120));
        desk.alike("in device pixels", |app, turn| {
            attach(app, surface, turn, size);
        });
        let part = desk.part((20, 10));
        desk.viewport(part, Some([10.5, 20.0, 80.0, 40.0]), (120, 60));
        desk.alike("a part of a picture", |app, turn| {
            attach(app, part, turn, (140, 90));
        });
    }
}

#[test]
fn a_part_with_a_window_geometry() {
    for renderer in RENDERERS {
        let mut desk = desk(renderer);
        let (surface, xdg) = (desk.window.surface, desk.window.xdg);
        let inner = vec![A::I(12), A::I(7), A::I(W), A::I(H)];
        desk.app.call(xdg, "set_window_geometry", inner);
        desk.alike("a window with a shadow", |app, turn| {
            attach(app, surface, turn, (W + 40, H + 30));
        });
    }
}

#[test]
fn a_subsurface_a_layer_and_a_popup() {
    for renderer in RENDERERS {
        let mut desk = desk(renderer);
        let part = desk.part((30, 20));
        desk.alike("a subsurface", |app, turn| {
            attach(app, part, turn, (90, 50))
        });

        let shell = desk.app.global("zwlr_layer_shell_v1");
        let panel = desk.app.surface();
        let of = vec![A::O(panel), A::O(0), A::U(2), A::S("panel")];
        let role = desk.app.call(shell, "get_layer_surface", of);
        desk.app.call(role, "set_size", vec![A::U(100), A::U(40)]);
        desk.app.call(panel, "commit", vec![]);
        let serial = desk.app.expect(role, "configure").word(0);
        desk.app.call(role, "ack_configure", vec![A::U(serial)]);
        desk.alike("a layer", |app, turn| attach(app, panel, turn, (100, 40)));

        let menu = desk.app.popup(desk.window.xdg);
        desk.alike("a popup", |app, turn| {
            attach(app, menu.surface, turn, (60, 40))
        });
    }
}

#[test]
fn the_pointer_and_the_icon_of_a_drag() {
    for renderer in RENDERERS {
        let mut desk = desk(renderer);
        let seat = desk.app.global("wl_seat");
        let pointer = desk.app.call(seat, "get_pointer", vec![]);
        let mut hand = InputTestClient::connect(&desk.comp.wayland_socket);
        hand.create_virtual_pointer();
        run(&desk.comp, "poise_motion_abs 100 60");
        let enter = desk.app.expect(pointer, "enter").word(0);
        let own = desk.app.surface();
        let args = vec![A::U(enter), A::O(own), A::I(3), A::I(2)];
        desk.app.call(pointer, "set_cursor", args);
        let with_pointer = |desk: &mut Desk| {
            desk.app.roundtrip();
            let mut taker = CaptureClient::connect(&desk.comp.wayland_socket);
            taker.capture_wlr_with_pointer().expect("a picture")
        };
        let draw = |app: &mut RawClient, turn| attach(app, own, turn, (30, 18));
        desk.all_alike("the pointer", draw, with_pointer);

        hand.virtual_pointer_button(0x110, true);
        let press = desk.app.expect(pointer, "button").word(0);
        let manager = desk.app.global("wl_data_device_manager");
        let device = desk.app.call(manager, "get_data_device", vec![A::O(seat)]);
        let source = desk.app.call(manager, "create_data_source", vec![]);
        let icon = desk.app.surface();
        let window = A::O(desk.window.surface);
        let args = vec![A::O(source), window, A::O(icon), A::U(press)];
        desk.app.call(device, "start_drag", args);
        desk.alike("a drag icon", |app, turn| attach(app, icon, turn, (50, 24)));
    }
}

/// Without a new buffer too: the state counts from the commit.
#[test]
fn a_turn_that_comes_after_its_picture() {
    let mut desk = desk(RendererPreference::Gles);
    let surface = desk.window.surface;
    attach(&mut desk.app, surface, 0, (W, H));
    let plain = desk.screen();
    let ((w, h), pixels) = stored(2, (W, H), |x, y| colour(x, y, (W, H)));
    desk.app
        .call(surface, "set_buffer_transform", vec![A::I(0)]);
    desk.app.draw_pixels(surface, w, h, &pixels);
    assert!(worst(&plain, &desk.screen()).0 > 60, "it is upside down");
    desk.app
        .call(surface, "set_buffer_transform", vec![A::I(2)]);
    desk.app.call(surface, "commit", vec![]);
    let off = worst(&plain, &desk.screen());
    assert!(off.0 <= 3, "{off:?}");
}

/// What the app says has changed is where it shows: also when it counts in the window
/// (`wl_surface.damage`) and stores that part somewhere else.
#[test]
fn a_change_in_a_turned_picture() {
    const RED: u32 = 0xffff_0000;
    // Off every line of symmetry.
    let (x, y, w, h) = (40, 20, 32, 16);
    for renderer in RENDERERS {
        for (turn, in_buffer) in (0..8).flat_map(|t| [(t, false), (t, true)]) {
            let mut desk = desk(renderer);
            let surface = desk.window.surface;
            attach(&mut desk.app, surface, turn, (W, H));
            desk.screen();
            let mut taker = CaptureClient::connect(&desk.comp.wayland_socket);
            let session = taker.ext_output_session();
            taker.capture_ext(&session, Format::Argb8888).expect("one");

            let size = (W, H);
            let changed = |px: i32, py: i32| {
                let inside = (x..x + w).contains(&px) && (y..y + h).contains(&py);
                if inside { RED } else { colour(px, py, size) }
            };
            let ((bw, bh), pixels) = stored(turn, size, changed);
            let buffer = desk.app.buffer_of(bw, bh, &pixels);
            let attach = vec![A::O(buffer), A::I(0), A::I(0)];
            desk.app.call(surface, "attach", attach);
            if in_buffer {
                let a = stored_at(turn, (x, y), size);
                let b = stored_at(turn, (x + w - 1, y + h - 1), size);
                let (l, t) = (a.0.min(b.0), a.1.min(b.1));
                let part = [l, t, a.0.max(b.0) - l + 1, a.1.max(b.1) - t + 1];
                desk.app
                    .call(surface, "damage_buffer", part.map(A::I).into());
            } else {
                let part = [x, y, w, h].map(A::I).into();
                desk.app.call(surface, "damage", part);
            }
            desk.app.call(surface, "commit", vec![]);
            desk.app.roundtrip();
            desk.comp.tick_ms(100.0);
            let what = format!("turn {turn}, in the buffer: {in_buffer}");
            let (frame, events) = taker.capture_ext(&session, Format::Argb8888).expect("two");
            for (px, py) in [(x + 2, y + 2), (x + w - 3, y + h - 3)] {
                let [r, g, b, _] = frame.pixel(px as u32, py as u32);
                assert!(r > 240 && g < 15 && b < 15, "{what}: old at {px},{py}");
            }
            let all = events.damage.iter().copied();
            let all = all.map(|(x, y, w, h)| (x, y, x + w, y + h));
            let (l, t, r, b) = all
                .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
                .expect("damage");
            assert!(
                l <= x && t <= y && r >= x + w && b >= y + h,
                "{what}: the change is not in {:?}",
                events.damage
            );
            assert!(
                (r - l) * (b - t) < 4 * w * h,
                "{what}: far more than the change: {:?}",
                events.damage
            );
        }
    }
}

/// A window by itself, as a call shares it and an agent sees it.
#[test]
fn a_picture_of_the_window() {
    for renderer in RENDERERS {
        let mut desk = desk(renderer);
        let surface = desk.window.surface;
        let draw = |app: &mut RawClient, turn| attach(app, surface, turn, (W, H));
        desk.all_alike("a shared window", draw, |desk| {
            desk.app.roundtrip();
            let mut taker = CaptureClient::connect(&desk.comp.wayland_socket);
            let session = taker.ext_toplevel_session("turned");
            let picture = taker.capture_ext(&session, Format::Argb8888);
            picture.expect("a picture").0
        });
        let upright = vec![A::I(0)];
        desk.app.call(surface, "set_buffer_transform", upright);
        desk.app.draw(surface, W, H, 0xff30_3030);
        desk.all_alike("what an agent sees", draw, |desk| {
            desk.app.roundtrip();
            let mut ai = desk.comp.ai();
            let window = ai.get_desktop().expect("the desktop").windows[0].id;
            let seen = ai.capture_window(window, None).expect("a picture");
            let png = poise_ai::base64::decode(&seen.png_base64).expect("base64");
            RgbaFrame::decode_png(&png).expect("a PNG")
        });
    }
}

/// The app gives its regions in the window as it shows.
#[test]
fn clicks_go_where_the_app_wants_them() {
    let mut desk = desk(RendererPreference::Gles);
    let part = desk.part((100, 40));
    let compositor = desk.app.global("wl_compositor");
    let region = desk.app.call(compositor, "create_region", vec![]);
    let right = vec![A::I(60), A::I(0), A::I(30), A::I(50)];
    desk.app.call(region, "add", right);
    desk.app.call(part, "set_input_region", vec![A::O(region)]);
    attach(&mut desk.app, part, 1, (90, 50));
    desk.app.roundtrip();
    let seat = desk.app.global("wl_seat");
    let pointer = desk.app.call(seat, "get_pointer", vec![]);
    let mut hand = InputTestClient::connect(&desk.comp.wayland_socket);
    hand.create_virtual_pointer();
    let mut over = |x: i32, y: i32| {
        run(&desk.comp, &format!("poise_motion_abs {x} {y}"));
        desk.app.roundtrip();
        desk.app.expect(pointer, "enter").word(1)
    };
    assert_eq!(over(110, 50), desk.window.surface, "outside of the region");
    assert_eq!(over(185, 85), part, "in the far corner of the part");
}
