//! Tier 3: Chrome's menus and its omnibox dropdown appear the way Chrome draws them, frame by
//! frame, as SwayFX shows them: no fade, flash or blink of Poise's own.
//!
//! Chrome fades a menu in itself: it commits the menu several times with a rising alpha. SwayFX
//! blends those translucent pixels in sRGB, so a white menu over a white page stays white the
//! whole way. Poise composites in linear light and used an sRGB-blend stand-in that is exact
//! only when the source or the destination is black; a white menu over a white page went grey
//! halfway through its fade.
//!
//! Each step commits one frame of the client and captures what the output shows through
//! `zwlr_screencopy`, as a recording of the screen would.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::capture::CaptureClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;

/// The menu, in the window's logical coordinates.
const MENU: (i32, i32, i32, i32) = (200, 120, 240, 160);

fn flat_config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.appearance.look = poise_config::LookKind::Fx;
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.corner_radius = 0.0;
    config.appearance.animate_layout = false;
    config
}

/// A desk at the owner's scale, 1.5.
fn desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start_with_gles(1280, 720, flat_config(), true);
    let reply = comp.run_command("output HEADLESS-1 scale 1.5");
    assert!(reply.contains("\"success\":true"), "{reply}");
    wait::wait_for("the output to take its scale", || {
        comp.get_outputs()
            .iter()
            .any(|o| (f64::from(o.scale) - 1.5).abs() < 0.01)
    });
    comp
}

/// Premultiplied ARGB8888 of `rgb` (0..=255 each, the same) at alpha `a`.
fn premul(grey: u32, a: u32) -> u32 {
    let c = grey * a / 255;
    (a << 24) | (c << 16) | (c << 8) | c
}

/// What SwayFX shows for `src` grey at alpha `a` over an opaque `dst` grey: sRGB-encoded values
/// blended as they are.
fn srgb_over(src: u32, a: u32, dst: u32) -> f64 {
    let a = f64::from(a) / 255.0;
    f64::from(src) * a + f64::from(dst) * (1.0 - a)
}

/// A Chrome-like window filling the output, opaque `page` grey.
fn open_page(comp: &HeadlessCompositor, page: u32) -> WaylandTestClient {
    let mut chrome = WaylandTestClient::connect(&comp.wayland_socket);
    chrome.open_toplevel("chrome", "chrome");
    chrome.pump(Duration::from_millis(100));
    repaint(&mut chrome, page);
    // Let the window finish opening.
    comp.tick_ms(2000.0);
    chrome
}

fn repaint(chrome: &mut WaylandTestClient, page: u32) {
    let size = chrome.state.last_configure_size.expect("configured");
    let surface = chrome.state.surface.clone().unwrap();
    let xdg = chrome.state.xdg_surface.clone().unwrap();
    chrome.commit_framed_buffer(&surface, &xdg, size, 0, 1, premul(page, 255));
}

/// Open an `xdg_popup` at `MENU` in the window, unmapped (no buffer yet).
fn open_menu(chrome: &mut WaylandTestClient) -> (WlSurface, XdgSurface) {
    let qh = chrome.queue.handle();
    let wm_base = chrome.state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    let (x, y, w, h) = MENU;
    positioner.set_size(w, h);
    positioner.set_anchor_rect(x, y, 1, 1);
    positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    let surface = chrome
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let popup = xdg.get_popup(chrome.state.xdg_surface.as_ref(), &positioner, &qh, ());
    surface.commit();
    assert!(chrome.pump_until(|s| s.popup_configures.iter().any(|(p, _)| p == &popup)));
    (surface, xdg)
}

/// Where the window's content is on the output, in logical pixels.
fn window_origin(comp: &HeadlessCompositor) -> (i32, i32) {
    fn find(n: &poise_ipc::IpcTreeNode) -> Option<poise_ipc::IpcRect> {
        if n.app_id.as_deref() == Some("chrome") {
            return Some(n.rect);
        }
        n.nodes.iter().chain(&n.floating_nodes).find_map(find)
    }
    let r = find(&comp.get_tree()).expect("chrome in the tree");
    (r.x, r.y)
}

/// The mean grey of the output pixels inside the logical rect `(x, y, w, h)` of the window at
/// `origin`, inset by 2 pixels.
fn grey_in(
    frame: &poise_render::RgbaFrame,
    origin: (i32, i32),
    (x, y, w, h): (i32, i32, i32, i32),
) -> f64 {
    let s = 1.5;
    let (x, y) = (x + origin.0, y + origin.1);
    let (x0, y0) = ((f64::from(x) * s) as u32 + 2, (f64::from(y) * s) as u32 + 2);
    let (x1, y1) = (
        (f64::from(x + w) * s) as u32 - 2,
        (f64::from(y + h) * s) as u32 - 2,
    );
    let mut sum = 0.0;
    let mut n = 0.0;
    for py in y0..y1 {
        for px in x0..x1 {
            let [r, g, b, _] = frame.pixel(px, py);
            sum += (f64::from(r) + f64::from(g) + f64::from(b)) / 3.0;
            n += 1.0;
        }
    }
    sum / n
}

/// Chrome's menu fade: the same white menu committed at a rising alpha over `page`. Every frame
/// must show what SwayFX shows.
fn fade_in_over(page: u32) {
    let comp = desk();
    let mut chrome = open_page(&comp, page);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let origin = window_origin(&comp);
    let (menu, xdg) = open_menu(&mut chrome);
    let (_, _, w, h) = MENU;
    let mut wrong = Vec::new();
    for alpha in [0x20, 0x40, 0x80, 0xC0, 0xFF] {
        chrome.commit_framed_buffer(&menu, &xdg, (w, h), 0, 1, premul(255, alpha));
        chrome.pump(Duration::from_millis(30));
        let frame = cap.capture_wlr(None).expect("capture");
        let got = grey_in(&frame, origin, MENU);
        let want = srgb_over(255, alpha, page);
        if (got - want).abs() > 3.0 {
            wrong.push(format!("alpha {alpha:#04x}: {got:.1}, SwayFX {want:.1}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "a white menu fading in over a page of grey {page} must look as in SwayFX: {wrong:?}"
    );
}

/// An SDR output shows an opaque client's sRGB values as they are, as SwayFX does: full white is
/// 255, not rolled off by a highlight shoulder.
#[test]
fn an_opaque_page_reaches_the_screen_as_it_is_full_white_included() {
    let comp = desk();
    let mut chrome = open_page(&comp, 255);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let origin = window_origin(&comp);
    let mut wrong = Vec::new();
    for page in [255, 250, 240, 200, 128, 0] {
        repaint(&mut chrome, page);
        chrome.pump(Duration::from_millis(30));
        let frame = cap.capture_wlr(None).expect("capture");
        let got = grey_in(&frame, origin, MENU);
        if (got - f64::from(page)).abs() > 1.0 {
            wrong.push(format!("page {page}: {got:.1}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "client greys must reach the screen unchanged: {wrong:?}"
    );
}

#[test]
fn a_menu_fading_in_over_a_white_page_stays_white() {
    fade_in_over(255);
}

#[test]
fn a_menu_fading_in_over_a_grey_page_blends_as_in_srgb() {
    fade_in_over(128);
}

// ---------------------------------------------------------------------------------------------
// The omnibox dropdown: a desync `wl_subsurface` with a `wp_viewport`, opened, closed and opened
// again exactly as Chrome does it (from its `WAYLAND_DEBUG` log):
//
// - open: `get_subsurface`, `set_position`, a commit of the window, `set_desync`; then buffers
//   of the physical size with `set_destination` of the logical size, growing as results come;
// - close: `attach(nil)`, `commit`, `wl_subsurface.destroy`; the `wl_surface` and its viewport
//   stay;
// - reopen: a new `wl_subsurface` for the same surface, and a first buffer with
//   `set_source(-1, …)` and no new destination, so the old destination holds.
//
// SwayFX shows exactly the committed state at each step. Poise drew a window that has a
// subsurface through an offscreen group, so the window changed when the dropdown came.

use std::io::Write as _;
use std::os::fd::AsFd;

use wayland_client::protocol::{wl_buffer::WlBuffer, wl_shm, wl_subsurface::WlSubsurface};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;

/// The dropdown below the address bar, in the window's logical coordinates.
const DROPDOWN_AT: (i32, i32) = (60, 36);

/// The owner's look: rounded windows (SwayFX `corner_radius 14`), at a window origin that is
/// not on a whole output pixel at scale 1.5.
fn rounded_config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.appearance.look = poise_config::LookKind::Fx;
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 1.0;
    config.appearance.border_width = 0.0;
    config.appearance.corner_radius = 14.0;
    config.appearance.animate_layout = false;
    config
}

fn rounded_desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start_with_gles(1280, 720, rounded_config(), true);
    let reply = comp.run_command("output HEADLESS-1 scale 1.5");
    assert!(reply.contains("\"success\":true"), "{reply}");
    wait::wait_for("the output to take its scale", || {
        comp.get_outputs()
            .iter()
            .any(|o| (f64::from(o.scale) - 1.5).abs() < 0.01)
    });
    comp
}

/// An ARGB8888 `wl_shm` buffer of `(w, h)` pixels, `fill(x, y)` each.
fn shm_buffer(
    client: &mut WaylandTestClient,
    files: &mut Vec<tempfile::NamedTempFile>,
    (w, h): (i32, i32),
    fill: impl Fn(i32, i32) -> u32,
) -> WlBuffer {
    let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
    let bytes: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| fill(x, y).to_ne_bytes())
        .collect();
    file.write_all(&bytes).expect("write shm");
    file.flush().expect("flush shm");
    let qh = client.queue.handle();
    let shm = client.state.shm.as_ref().expect("wl_shm");
    let pool = shm.create_pool(file.as_file().as_fd(), w * h * 4, &qh, ());
    let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
    pool.destroy();
    files.push(file);
    buffer
}

/// Physical pixels of `logical` at scale 1.5, rounded up, as Chrome sizes its buffers.
fn phys(logical: i32) -> i32 {
    (f64::from(logical) * 1.5).ceil() as i32
}

/// A Chrome window filling its tile: a buffer of one-pixel black and white columns (text-like
/// detail any resampling would smear) at physical size, with a viewport to the logical size.
fn open_striped_window(
    comp: &HeadlessCompositor,
    files: &mut Vec<tempfile::NamedTempFile>,
) -> WaylandTestClient {
    let mut chrome = WaylandTestClient::connect(&comp.wayland_socket);
    chrome.open_toplevel("chrome", "chrome");
    chrome.pump(Duration::from_millis(100));
    let (w, h) = chrome.state.last_configure_size.expect("configured");
    let qh = chrome.queue.handle();
    let surface = chrome.state.surface.clone().unwrap();
    let vp = chrome
        .state
        .viewporter
        .as_ref()
        .expect("wp_viewporter")
        .get_viewport(&surface, &qh, ());
    vp.set_destination(w, h);
    chrome.state.viewport = Some(vp);
    let buffer = shm_buffer(&mut chrome, files, (phys(w), phys(h)), |x, _| {
        if x % 2 == 0 { 0xFF00_0000 } else { 0xFFFF_FFFF }
    });
    let xdg = chrome.state.xdg_surface.clone().unwrap();
    if let Some(serial) = chrome.state.pending_configure_serial.take() {
        xdg.ack_configure(serial);
    }
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    surface.commit();
    chrome.pump(Duration::from_millis(60));
    comp.tick_ms(2000.0);
    chrome
}

struct Dropdown {
    surface: WlSurface,
    viewport: WpViewport,
    sub: Option<WlSubsurface>,
}

impl Dropdown {
    /// `get_subsurface`, `set_position`, a commit of the window, `set_desync`: no buffer yet.
    fn attach_to(chrome: &mut WaylandTestClient, surface: WlSurface, viewport: WpViewport) -> Self {
        let qh = chrome.queue.handle();
        let parent = chrome.state.surface.clone().unwrap();
        let sub = chrome
            .state
            .subcompositor
            .as_ref()
            .expect("wl_subcompositor")
            .get_subsurface(&surface, &parent, &qh, ());
        sub.set_position(DROPDOWN_AT.0, DROPDOWN_AT.1);
        parent.commit();
        sub.set_desync();
        let _ = chrome.queue.roundtrip(&mut chrome.state);
        Self {
            surface,
            viewport,
            sub: Some(sub),
        }
    }

    fn open(chrome: &mut WaylandTestClient) -> Self {
        let qh = chrome.queue.handle();
        let surface = chrome
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let viewport = chrome
            .state
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&surface, &qh, ());
        Self::attach_to(chrome, surface, viewport)
    }

    /// One frame of the dropdown: `rows` logical pixels of it, grey `grey`, drawn from the top
    /// of a buffer `buffer_rows` logical pixels tall; `destination` false keeps the old one and
    /// unsets the source, as Chrome's first frame after a reopen does.
    fn frame(
        &self,
        chrome: &mut WaylandTestClient,
        files: &mut Vec<tempfile::NamedTempFile>,
        (w, rows): (i32, i32),
        buffer_rows: i32,
        grey: u32,
        destination: bool,
    ) {
        let buffer = shm_buffer(chrome, files, (phys(w), phys(buffer_rows)), |_, _| {
            premul(grey, 255)
        });
        self.surface.attach(Some(&buffer), 0, 0);
        if destination {
            self.viewport
                .set_source(0.0, 0.0, f64::from(phys(w)), f64::from(phys(rows)));
            self.viewport.set_destination(w, rows);
        } else {
            self.viewport.set_source(-1.0, -1.0, -1.0, -1.0);
        }
        self.surface.damage(0, 0, w, rows);
        self.surface.commit();
        chrome.pump(Duration::from_millis(30));
    }

    /// `attach(nil)`, `commit`, `wl_subsurface.destroy`; the surface and viewport stay.
    fn close(mut self, chrome: &mut WaylandTestClient) -> (WlSurface, WpViewport) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        if let Some(sub) = self.sub.take() {
            sub.destroy();
        }
        let parent = chrome.state.surface.clone().unwrap();
        parent.commit();
        chrome.pump(Duration::from_millis(30));
        (self.surface, self.viewport)
    }
}

/// Output pixels (at scale 1.5) of the logical rect `(x, y, w, h)` of the window at `origin`.
fn phys_rect(origin: (i32, i32), (x, y, w, h): (i32, i32, i32, i32)) -> (u32, u32, u32, u32) {
    let s = 1.5;
    let x0 = (f64::from(origin.0 + x) * s).floor() as u32;
    let y0 = (f64::from(origin.1 + y) * s).floor() as u32;
    let x1 = (f64::from(origin.0 + x + w) * s).ceil() as u32;
    let y1 = (f64::from(origin.1 + y + h) * s).ceil() as u32;
    (x0, y0, x1, y1)
}

/// Pixels of `a` and `b` that differ by more than 2 in a channel, inside `area` but outside
/// every rect of `except` (output pixels, grown by 2): `(count, first)`.
/// A pixel that differs: where, and its two values.
type Mismatch = (u32, u32, [u8; 4], [u8; 4]);

fn differing(
    a: &poise_render::RgbaFrame,
    b: &poise_render::RgbaFrame,
    area: (u32, u32, u32, u32),
    except: &[(u32, u32, u32, u32)],
) -> (usize, Option<Mismatch>) {
    let mut count = 0;
    let mut first = None;
    for y in area.1..area.3.min(a.height) {
        for x in area.0..area.2.min(a.width) {
            if except
                .iter()
                .any(|&(x0, y0, x1, y1)| x + 2 >= x0 && x < x1 + 2 && y + 2 >= y0 && y < y1 + 2)
            {
                continue;
            }
            let (pa, pb) = (a.pixel(x, y), b.pixel(x, y));
            if pa.iter().zip(pb).any(|(&p, q)| p.abs_diff(q) > 2) {
                count += 1;
                first.get_or_insert((x, y, pa, pb));
            }
        }
    }
    (count, first)
}

#[test]
fn chromes_dropdown_appears_without_touching_the_window_and_shows_each_commit_as_it_is() {
    let comp = rounded_desk();
    let mut files = Vec::new();
    let mut chrome = open_striped_window(&comp, &mut files);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let origin = window_origin(&comp);
    let (win_w, win_h) = chrome.state.last_configure_size.unwrap();
    // The window, less the rounded corners (14) and a pixel for their edge.
    let inner = phys_rect(origin, (0, 16, win_w, win_h - 32));
    let before = cap.capture_wlr(None).expect("capture");

    let width = 400;
    let (dx, dy) = DROPDOWN_AT;
    let mut wrong = Vec::new();
    let mut check = |what: &str, cap: &mut CaptureClient, rows: Option<(i32, u32)>| {
        let frame = cap.capture_wlr(None).expect("capture");
        if let Some(dir) = std::env::var_os("POPUP_ARRIVAL_FRAMES") {
            let dir = std::path::PathBuf::from(dir);
            let _ = before.save_png(dir.join("before.png"));
            let _ = frame.save_png(dir.join(format!("{}.png", what.replace([' ', ','], "_"))));
        }
        let shown = rows.map(|(r, _)| phys_rect(origin, (dx, dy, width, r)));
        // Nothing of the window changes but where the dropdown is.
        let (n, first) = differing(&before, &frame, inner, shown.as_slice());
        if n > 0 {
            wrong.push(format!(
                "{what}: {n} window pixels changed outside the dropdown, first {first:?}"
            ));
        }
        // The dropdown shows its committed size and colour, and no more.
        if let (Some((r, grey)), Some(rect)) = (rows, shown) {
            let at = |x: u32, y: u32| frame.pixel(x, y)[0];
            let mid_x = (rect.0 + rect.2) / 2;
            let inside = at(mid_x, rect.3 - 3);
            if u32::from(inside).abs_diff(grey) > 3 {
                wrong.push(format!(
                    "{what}: dropdown bottom row is {inside}, committed {grey}"
                ));
            }
            let below = phys_rect(origin, (dx, dy + r + 2, width, 4));
            if below.3 < inner.3 {
                let (n, first) = differing(&before, &frame, below, &[]);
                if n > 0 {
                    wrong.push(format!(
                        "{what}: {n} pixels below the {r}-row dropdown differ, first {first:?}"
                    ));
                }
            }
        }
    };

    // Open: no buffer yet, then three frames as results come in.
    let dropdown = Dropdown::open(&mut chrome);
    check("subsurface without a buffer", &mut cap, None);
    dropdown.frame(&mut chrome, &mut files, (width, 60), 60, 0xE0, true);
    check("first frame", &mut cap, Some((60, 0xE0)));
    dropdown.frame(&mut chrome, &mut files, (width, 120), 512, 0xD0, true);
    check("grown in a larger buffer", &mut cap, Some((120, 0xD0)));
    dropdown.frame(&mut chrome, &mut files, (width, 330), 512, 0xC0, true);
    check("full", &mut cap, Some((330, 0xC0)));

    // Close, and open again on the same surface.
    let (surface, viewport) = dropdown.close(&mut chrome);
    check("closed", &mut cap, None);
    let dropdown = Dropdown::attach_to(&mut chrome, surface, viewport);
    check("reopened, before its first buffer", &mut cap, None);
    dropdown.frame(&mut chrome, &mut files, (width, 330), 330, 0xB0, false);
    check("reopened, old destination", &mut cap, Some((330, 0xB0)));
    dropdown.frame(&mut chrome, &mut files, (width, 60), 330, 0xA0, true);
    check("reopened, one row", &mut cap, Some((60, 0xA0)));

    assert!(
        wrong.is_empty(),
        "frames SwayFX would not show:\n{}",
        wrong.join("\n")
    );
}
