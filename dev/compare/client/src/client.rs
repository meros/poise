//! The scene client: plain `wl_shm` windows that use only core Wayland, `xdg_shell` and
//! `wp_presentation`, so it runs the same on Poise, sway, niri and Hyprland. While a scene runs
//! it reads the compositor's counters from `/proc` and the battery once a second.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_output::{self, WlOutput},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::{self, WlSurface},
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

use crate::procfs;
use crate::stats::{self, Rng};
use crate::uinput;

pub const SCENES: &[&str] = &[
    "latency",
    "latency-video",
    "scroll",
    "video",
    "float-move",
    "callbacks",
    "blink",
    "static",
    "screen-off",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Changes its whole colour on each key press; the press-to-present time is the latency.
    Latency,
    /// A 60 fps animation in a 16:9 area, like a video player.
    Video,
    /// Text-like rows that scroll at the display rate, like a terminal flooded with output.
    Scroll,
    /// A fixed-size window, which every compositor opens floating; something moves it.
    Float,
    /// Asks only for frame callbacks and commits nothing new (gap 4 in docs/history/sota-gaps.md).
    Callbacks,
    /// A static terminal-like window with a blinking cursor (530 ms, as in GTK and foot).
    Blink,
    /// Draws once.
    Static,
}

#[derive(Debug, Clone)]
pub enum Mover {
    None,
    /// Super + left drag with the uinput pointer, in a circle.
    Uinput,
    /// `move position` over a sway-compatible IPC socket (Poise, sway) where uinput cannot be
    /// used (vkms).
    SwayIpc(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub scene: String,
    pub rep: u32,
    pub duration: Duration,
    pub settle: Duration,
    pub pid: Option<u32>,
    pub out: Option<PathBuf>,
    pub uinput: bool,
    pub mover: Mover,
    pub translucent: bool,
    pub battery: PathBuf,
    pub at_start: Option<String>,
    pub at_end: Option<String>,
    pub motion_hz: u32,
    pub seed: u64,
}

const FLOAT_W: i32 = 600;
const FLOAT_H: i32 = 400;
const VIDEO_PERIOD_NS: u64 = 16_666_667;
const BLINK: Duration = Duration::from_millis(530);
const MAX_BUFFERS: usize = 3;

fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid pointer to a timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

struct Buffer {
    id: u64,
    wl: WlBuffer,
    ptr: *mut u8,
    len: usize,
    w: i32,
    h: i32,
    busy: bool,
    fresh: bool,
}

impl Buffer {
    fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: ptr is a live MAP_SHARED mapping of len bytes, 4-byte aligned (page aligned),
        // owned by this Buffer until Drop.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast::<u32>(), self.len / 4) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
        // SAFETY: the mapping was made by mmap with this length and is not used after this.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

struct Window {
    kind: Kind,
    surface: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    configured: bool,
    /// Logical size from the last configure (0 = our choice).
    size: (i32, i32),
    pending_size: (i32, i32),
    preferred_scale: Option<i32>,
    scale: i32,
    buffers: Vec<Buffer>,
    first_drawn: bool,
    frame_pending: bool,
    /// Animation step (scroll offset, video frame) or colour state.
    step: u64,
    cursor_on: bool,
    next_due_ns: u64,
    presented: Vec<u64>,
    refresh_ns: Vec<u64>,
    discarded: u64,
    committed: u64,
    callbacks: u64,
    no_free_buffer: u64,
}

impl Window {
    fn logical(&self) -> (i32, i32) {
        match self.kind {
            Kind::Float => (FLOAT_W, FLOAT_H),
            _ if self.size.0 > 0 && self.size.1 > 0 => self.size,
            _ => (800, 600),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
struct Press {
    inject_ns: u64,
    recv_ns: Option<u64>,
    presented_ns: Option<u64>,
    discarded: bool,
}

struct FbData {
    win: usize,
    press: Option<usize>,
}

struct App {
    qh: QueueHandle<App>,
    compositor: WlCompositor,
    shm: WlShm,
    wm_base: XdgWmBase,
    presentation: Option<WpPresentation>,
    clock_id: Option<u32>,
    output_scale: i32,
    windows: Vec<Window>,
    keyboard: Option<WlKeyboard>,
    focused: Option<WlSurface>,
    presses: Vec<Press>,
    unmatched_keys: VecDeque<usize>,
    translucent: bool,
    next_buffer_id: u64,
    closed: bool,
    errors: Vec<String>,
}

impl App {
    fn create_buffer(&mut self, w: i32, h: i32) -> std::io::Result<Buffer> {
        let stride = w * 4;
        let len = (stride * h) as usize;
        // SAFETY: memfd_create with a valid C string; the fd is owned below.
        let fd = unsafe { libc::memfd_create(c"poise-compare".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd is a fresh descriptor we own.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let file = std::fs::File::from(fd);
        file.set_len(len as u64)?;
        // SAFETY: mapping a file of exactly len bytes, shared, read-write.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                std::os::fd::AsRawFd::as_raw_fd(&file),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let pool: WlShmPool = self.shm.create_pool(file.as_fd(), len as i32, &self.qh, ());
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let format = if self.translucent {
            wl_shm::Format::Argb8888
        } else {
            wl_shm::Format::Xrgb8888
        };
        let wl = pool.create_buffer(0, w, h, stride, format, &self.qh, id);
        pool.destroy();
        Ok(Buffer {
            id,
            wl,
            ptr: ptr.cast(),
            len,
            w,
            h,
            busy: false,
            fresh: true,
        })
    }

    /// A free buffer of the window's current pixel size, or `None` when all are with the
    /// compositor.
    fn free_buffer(&mut self, win: usize) -> Option<usize> {
        let (lw, lh) = self.windows[win].logical();
        let s = self.windows[win].scale;
        let (w, h) = (lw * s, lh * s);
        self.windows[win].buffers.retain(|b| b.w == w && b.h == h);
        if let Some(i) = self.windows[win].buffers.iter().position(|b| !b.busy) {
            return Some(i);
        }
        if self.windows[win].buffers.len() >= MAX_BUFFERS {
            self.windows[win].no_free_buffer += 1;
            return None;
        }
        match self.create_buffer(w, h) {
            Ok(b) => {
                self.windows[win].buffers.push(b);
                Some(self.windows[win].buffers.len() - 1)
            }
            Err(e) => {
                self.errors.push(format!("buffer: {e}"));
                None
            }
        }
    }

    /// Draw the window's current state into a free buffer and commit it. `feedback` asks for
    /// presentation feedback; `press` ties it to a key press.
    fn draw(&mut self, win: usize, feedback: bool, press: Option<usize>) -> bool {
        let Some(bi) = self.free_buffer(win) else {
            return false;
        };
        let alpha = if self.translucent { 0xE6 } else { 0xFF };
        let w = &mut self.windows[win];
        let scale = w.scale;
        let (kind, step, cursor_on) = (w.kind, w.step, w.cursor_on);
        let b = &mut w.buffers[bi];
        let (bw, bh, fresh) = (b.w as usize, b.h as usize, b.fresh);
        b.fresh = false;
        let damage = paint(
            b.pixels(),
            bw,
            bh,
            scale as usize,
            kind,
            step,
            cursor_on,
            fresh,
            alpha,
        );
        b.busy = true;
        let wl = b.wl.clone();
        let surface = w.surface.clone();
        surface.set_buffer_scale(scale);
        surface.attach(Some(&wl), 0, 0);
        match damage {
            Some((x, y, dw, dh)) if !fresh => {
                surface.damage_buffer(x as i32, y as i32, dw as i32, dh as i32);
            }
            _ => surface.damage_buffer(0, 0, i32::MAX, i32::MAX),
        }
        if feedback && let Some(p) = &self.presentation {
            p.feedback(&surface, &self.qh, FbData { win, press });
        }
        w.committed += 1;
        w.first_drawn = true;
        if matches!(kind, Kind::Scroll | Kind::Video | Kind::Callbacks) && !w.frame_pending {
            surface.frame(&self.qh, win);
            w.frame_pending = true;
        }
        surface.commit();
        true
    }
}

/// A `wl_shm` ARGB8888 pixel: premultiplied alpha.
fn argb(alpha: u32, rgb: u32) -> u32 {
    let ch = |shift: u32| ((rgb >> shift) & 0xFF) * alpha / 255;
    (alpha << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

fn fill(px: &mut [u32], stride: usize, x: usize, y: usize, w: usize, h: usize, c: u32) {
    for row in y..y + h {
        let start = row * stride + x;
        if let Some(s) = px.get_mut(start..start + w) {
            s.fill(c);
        }
    }
}

/// Paint one frame. Returns the damaged rectangle in buffer pixels, or `None` for the whole
/// buffer. `fresh` means the buffer holds nothing yet: everything is painted.
#[allow(clippy::too_many_arguments)]
fn paint(
    px: &mut [u32],
    w: usize,
    h: usize,
    s: usize,
    kind: Kind,
    step: u64,
    cursor_on: bool,
    fresh: bool,
    alpha: u32,
) -> Option<(usize, usize, usize, usize)> {
    let bg = argb(alpha, 0x1E2128);
    let line = 16 * s;
    let glyph = 8 * s;
    let text_rows = |px: &mut [u32], offset: usize| {
        px.fill(bg);
        let first = offset / line;
        let shift = offset % line;
        let mut y = 0usize;
        let mut li = first;
        while y < h + line {
            let mut r = stats::Rng::new(li as u64 ^ 0x5eed);
            let len = (r.below((w / glyph) as u64 * 3 / 4).max(4)) as usize;
            for g in 0..len {
                if r.below(6) == 0 {
                    continue;
                }
                let top = (y + 3 * s).saturating_sub(shift);
                let bottom = (y + line - 3 * s).saturating_sub(shift).min(h);
                if bottom > top {
                    fill(
                        px,
                        w,
                        g * glyph + s,
                        top,
                        glyph - 2 * s,
                        bottom - top,
                        argb(alpha, 0xC8CCD4),
                    );
                }
            }
            y += line;
            li += 1;
        }
    };
    match kind {
        Kind::Latency => {
            let c = if step % 2 == 0 { 0x202020 } else { 0xE0E0E0 };
            px.fill(argb(alpha, c));
            None
        }
        Kind::Float | Kind::Callbacks | Kind::Static => {
            px.fill(argb(alpha, 0x2E5E8E));
            None
        }
        Kind::Scroll => {
            text_rows(px, (step as usize) * 4 * s);
            None
        }
        Kind::Video => {
            if fresh {
                px.fill(bg);
            }
            let vw = (w * 3 / 4).max(16);
            let vh = (vw * 9 / 16).min(h);
            let (vx, vy) = ((w - vw) / 2, (h - vh) / 2);
            let shade = (step * 4 % 256) as u32;
            fill(
                px,
                w,
                vx,
                vy,
                vw,
                vh,
                argb(alpha, shade << 16 | (255 - shade) << 8 | 0x40),
            );
            let bar = vw / 10;
            let bx = vx + (step as usize * vw / 120) % (vw - bar);
            fill(px, w, bx, vy, bar, vh, argb(alpha, 0xF0F0F0));
            Some((vx, vy, vw, vh))
        }
        Kind::Blink => {
            if fresh {
                text_rows(px, 0);
                fill(px, w, 0, h.saturating_sub(2 * line), w, 2 * line, bg);
            }
            let (cx, cy) = (2 * glyph, h.saturating_sub(2 * line));
            fill(
                px,
                w,
                cx,
                cy,
                glyph,
                line,
                if cursor_on { argb(alpha, 0xC8CCD4) } else { bg },
            );
            Some((cx, cy, glyph, line))
        }
    }
}

// --- Wayland plumbing ---

impl Dispatch<WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(App: ignore WlCompositor);
delegate_noop!(App: ignore WlShmPool);
delegate_noop!(App: ignore WlShm);

impl Dispatch<WlBuffer, u64> for App {
    fn event(
        app: &mut Self,
        _: &WlBuffer,
        ev: wl_buffer::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            for w in &mut app.windows {
                if let Some(b) = w.buffers.iter_mut().find(|b| b.id == *id) {
                    b.busy = false;
                }
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlOutput,
        ev: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Scale { factor } = ev {
            app.output_scale = app.output_scale.max(factor);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for App {
    fn event(
        _: &mut Self,
        base: &XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            base.pong(serial);
        }
    }
}

impl Dispatch<WlSurface, usize> for App {
    fn event(
        app: &mut Self,
        _: &WlSurface,
        ev: wl_surface::Event,
        win: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::PreferredBufferScale { factor } = ev {
            app.windows[*win].preferred_scale = Some(factor);
        }
    }
}

impl Dispatch<XdgSurface, usize> for App {
    fn event(
        app: &mut Self,
        xdg: &XdgSurface,
        ev: xdg_surface::Event,
        win: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
            let w = &mut app.windows[*win];
            let scale = w.preferred_scale.unwrap_or(app.output_scale).max(1);
            let changed = !w.configured || w.pending_size != w.size || scale != w.scale;
            w.size = w.pending_size;
            w.scale = scale;
            w.configured = true;
            if changed {
                app.draw(*win, true, None);
            }
        }
    }
}

impl Dispatch<XdgToplevel, usize> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        ev: xdg_toplevel::Event,
        win: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                app.windows[*win].pending_size = (width, height);
            }
            xdg_toplevel::Event::Close => app.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, usize> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        ev: wl_callback::Event,
        win: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_callback::Event::Done { .. } = ev else {
            return;
        };
        let win = *win;
        let w = &mut app.windows[win];
        w.frame_pending = false;
        w.callbacks += 1;
        match w.kind {
            Kind::Scroll => {
                w.step += 1;
                if !app.draw(win, true, None) {
                    // All buffers busy: try again at the next frame.
                    let w = &mut app.windows[win];
                    w.surface.frame(&app.qh, win);
                    w.frame_pending = true;
                    w.surface.commit();
                }
            }
            Kind::Video => {
                let now = now_ns();
                if now + 2_000_000 >= w.next_due_ns {
                    w.step += 1;
                    w.next_due_ns = if now > w.next_due_ns + VIDEO_PERIOD_NS {
                        now + VIDEO_PERIOD_NS
                    } else {
                        w.next_due_ns + VIDEO_PERIOD_NS
                    };
                    if app.draw(win, true, None) {
                        return;
                    }
                }
                let w = &mut app.windows[win];
                w.surface.frame(&app.qh, win);
                w.frame_pending = true;
                w.surface.commit();
            }
            Kind::Callbacks => {
                // Gap 4: a client that asks for the next frame and commits nothing new.
                w.surface.frame(&app.qh, win);
                w.frame_pending = true;
                w.surface.commit();
            }
            _ => {}
        }
    }
}

impl Dispatch<WpPresentation, ()> for App {
    fn event(
        app: &mut Self,
        _: &WpPresentation,
        ev: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = ev {
            app.clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, FbData> for App {
    fn event(
        app: &mut Self,
        _: &WpPresentationFeedback,
        ev: wp_presentation_feedback::Event,
        d: &FbData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                let t = ((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo)) * 1_000_000_000
                    + u64::from(tv_nsec);
                let w = &mut app.windows[d.win];
                w.presented.push(t);
                if refresh > 0 {
                    w.refresh_ns.push(u64::from(refresh));
                }
                // A press from before the measured part was cleared with the list.
                if let Some(p) = d.press.and_then(|p| app.presses.get_mut(p)) {
                    p.presented_ns = Some(t);
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                app.windows[d.win].discarded += 1;
                if let Some(p) = d.press.and_then(|p| app.presses.get_mut(p)) {
                    p.discarded = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(
        app: &mut Self,
        seat: &WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(c),
        } = ev
            && c.contains(wl_seat::Capability::Keyboard)
            && app.keyboard.is_none()
        {
            app.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_keyboard::Event::Enter { surface, .. } => app.focused = Some(surface),
            wl_keyboard::Event::Leave { .. } => app.focused = None,
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } if key == u32::from(uinput::KEY_SPACE) => {
                let recv = now_ns();
                let press = app.unmatched_keys.pop_front();
                if let Some(p) = press.and_then(|p| app.presses.get_mut(p)) {
                    p.recv_ns = Some(recv);
                }
                if let Some(win) = app.windows.iter().position(|w| w.kind == Kind::Latency) {
                    app.windows[win].step += 1;
                    app.draw(win, true, press);
                }
            }
            _ => {}
        }
    }
}

// --- The scene ---

fn kinds(scene: &str) -> Option<Vec<Kind>> {
    Some(match scene {
        "latency" => vec![Kind::Latency],
        // The video first, so the latency window opens last and has the keyboard focus.
        "latency-video" => vec![Kind::Video, Kind::Latency],
        "scroll" => vec![Kind::Scroll],
        "video" => vec![Kind::Video],
        "float-move" => vec![Kind::Float],
        "callbacks" => vec![Kind::Callbacks],
        "blink" => vec![Kind::Blink],
        "static" | "screen-off" => vec![Kind::Static],
        _ => return None,
    })
}

fn run_hook(cmd: &Option<String>, errors: &mut Vec<String>) {
    if let Some(c) = cmd {
        match std::process::Command::new("sh")
            .arg("-c")
            .arg(c)
            .stdout(std::process::Stdio::null())
            .status()
        {
            Ok(s) if s.success() => {}
            Ok(s) => errors.push(format!("hook `{c}` exited with {s}")),
            Err(e) => errors.push(format!("hook `{c}`: {e}")),
        }
    }
}

fn sway_ipc_command(sock: &PathBuf, cmd: &str) -> std::io::Result<()> {
    let mut s = UnixStream::connect(sock)?;
    let mut msg = b"i3-ipc".to_vec();
    msg.extend_from_slice(&(cmd.len() as u32).to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(cmd.as_bytes());
    s.write_all(&msg)?;
    let mut head = [0u8; 14];
    s.read_exact(&mut head)?;
    let len = u32::from_ne_bytes([head[6], head[7], head[8], head[9]]) as usize;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    Ok(())
}

/// Send what is queued. A full socket is not an error: the rest goes at the next turn.
fn flush(queue: &wayland_client::EventQueue<App>) -> Result<(), String> {
    match queue.flush() {
        Ok(()) => Ok(()),
        Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Frames missed against a target interval: each gap of n targets counts n - 1.
fn missed(presented: &[u64], refresh_ns: u64, target_ns: u64) -> u64 {
    // Count in refreshes when the compositor tells the refresh: at 60 fps on 120 Hz a frame is
    // due every 2 refreshes, and one shown for 3 is a miss.
    let unit = if refresh_ns > 0 {
        refresh_ns
    } else {
        target_ns
    };
    if unit == 0 {
        return 0;
    }
    let due = ((target_ns as f64 / unit as f64).round() as u64).max(1);
    presented
        .windows(2)
        .map(|p| {
            let n = (p[1].saturating_sub(p[0]) as f64 / unit as f64).round() as u64;
            n.saturating_sub(due)
        })
        .sum()
}

#[allow(clippy::too_many_lines)]
pub fn run(o: &Opts) -> Result<serde_json::Value, String> {
    let kinds = kinds(&o.scene).ok_or_else(|| format!("unknown scene {}", o.scene))?;
    let latency_scene = kinds.contains(&Kind::Latency);
    // Devices first: the compositor needs a moment to open them.
    let mut keyboard = None;
    let mut pointer = None;
    if o.uinput {
        let drags = matches!(o.mover, Mover::Uinput) && kinds.contains(&Kind::Float);
        if latency_scene || drags {
            keyboard =
                Some(uinput::Device::keyboard().map_err(|e| format!("uinput keyboard: {e}"))?);
        }
        if drags {
            pointer =
                Some(uinput::Device::abs_pointer().map_err(|e| format!("uinput pointer: {e}"))?);
        }
    }
    let devices_at = Instant::now();

    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).map_err(|e| e.to_string())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
    let wm_base: XdgWmBase = globals.bind(&qh, 1..=5, ()).map_err(|e| e.to_string())?;
    let presentation: Option<WpPresentation> = globals.bind(&qh, 1..=1, ()).ok();
    let _seat: Option<WlSeat> = globals.bind(&qh, 1..=7, ()).ok();
    let _outputs: Vec<WlOutput> = globals
        .contents()
        .clone_list()
        .iter()
        .filter(|g| g.interface == "wl_output")
        .map(|g| {
            globals
                .registry()
                .bind(g.name, g.version.clamp(2, 4), &qh, ())
        })
        .collect();

    let mut app = App {
        qh: qh.clone(),
        compositor,
        shm,
        wm_base,
        presentation,
        clock_id: None,
        output_scale: 1,
        windows: Vec::new(),
        keyboard: None,
        focused: None,
        presses: Vec::new(),
        unmatched_keys: VecDeque::new(),
        translucent: o.translucent,
        next_buffer_id: 1,
        closed: false,
        errors: Vec::new(),
    };
    queue.roundtrip(&mut app).map_err(|e| e.to_string())?;

    for (i, &kind) in kinds.iter().enumerate() {
        let surface = app.compositor.create_surface(&qh, i);
        let xdg = app.wm_base.get_xdg_surface(&surface, &qh, i);
        let toplevel = xdg.get_toplevel(&qh, i);
        let (app_id, title) = match kind {
            Kind::Float => ("poise-compare-float", "poise-compare float"),
            _ => ("poise-compare", "poise-compare"),
        };
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(format!("{title} {:?}", kind));
        if kind == Kind::Float {
            toplevel.set_min_size(FLOAT_W, FLOAT_H);
            toplevel.set_max_size(FLOAT_W, FLOAT_H);
        }
        surface.commit();
        app.windows.push(Window {
            kind,
            surface,
            _xdg: xdg,
            _toplevel: toplevel,
            configured: false,
            size: (0, 0),
            pending_size: (0, 0),
            preferred_scale: None,
            scale: 1,
            buffers: Vec::new(),
            first_drawn: false,
            frame_pending: false,
            step: 0,
            cursor_on: true,
            next_due_ns: 0,
            presented: Vec::new(),
            refresh_ns: Vec::new(),
            discarded: 0,
            committed: 0,
            callbacks: 0,
            no_free_buffer: 0,
        });
        // One window at a time, so the order (and the focus) is the same everywhere.
        queue.roundtrip(&mut app).map_err(|e| e.to_string())?;
    }

    let mut rng = Rng::new(o.seed ^ u64::from(o.rep));
    // Phases: Ready (waiting for windows), Settling, Measuring.
    let start_wait = Instant::now();
    let mut measuring_since: Option<Instant> = None;
    let mut settle_until: Option<Instant> = None;
    let mut proc_start = None;
    let mut wall_start = 0u64;
    let stop = Arc::new(AtomicBool::new(false));
    let power: Arc<Mutex<Vec<procfs::Battery>>> = Arc::new(Mutex::new(Vec::new()));
    let mut sampler = None;
    let mut next_blink = Instant::now() + BLINK;
    let mut next_press = Instant::now() + Duration::from_millis(500);
    let mut release_at: Option<Instant> = None;
    let mut next_motion = Instant::now();
    let motion_period = Duration::from_secs_f64(1.0 / f64::from(o.motion_hz.max(1)));
    let mut motion_step = 0u64;
    let mut dragging = false;
    let mut focus_ok = false;

    loop {
        if app.closed {
            return Err("the compositor closed a window".into());
        }
        let now = Instant::now();
        // Phase changes.
        if settle_until.is_none() {
            let ready = app.windows.iter().all(|w| w.configured && w.first_drawn);
            let devices_ready = devices_at.elapsed() >= Duration::from_secs(1);
            if ready && devices_ready {
                run_hook(&o.at_start, &mut app.errors);
                settle_until = Some(now + o.settle);
            } else if start_wait.elapsed() > Duration::from_secs(20) {
                return Err("windows were not configured and drawn within 20 s".into());
            }
        } else if measuring_since.is_none() && settle_until.is_some_and(|t| now >= t) {
            measuring_since = Some(now);
            wall_start = now_ns();
            proc_start = o.pid.and_then(procfs::sample);
            if o.pid.is_some() && proc_start.is_none() {
                return Err(format!("cannot read /proc/{}", o.pid.unwrap_or(0)));
            }
            // A clean slate for the measured part.
            for w in &mut app.windows {
                w.presented.clear();
                w.refresh_ns.clear();
                w.discarded = 0;
                w.committed = 0;
                w.callbacks = 0;
                w.no_free_buffer = 0;
            }
            app.presses.clear();
            app.unmatched_keys.clear();
            let (stop2, power2, bat) = (stop.clone(), power.clone(), o.battery.clone());
            sampler = Some(std::thread::spawn(move || {
                while !stop2.load(Ordering::Relaxed) {
                    let b = procfs::battery(&bat);
                    power2.lock().map(|mut v| v.push(b)).ok();
                    std::thread::sleep(Duration::from_secs(1));
                }
            }));
        }
        if let Some(t) = measuring_since
            && now.duration_since(t) >= o.duration
        {
            break;
        }

        // Timers.
        let mut deadline = now + Duration::from_millis(250);
        if let Some(bi) = app.windows.iter().position(|w| w.kind == Kind::Blink) {
            if now >= next_blink {
                next_blink += BLINK;
                app.windows[bi].cursor_on = !app.windows[bi].cursor_on;
                app.draw(bi, false, None);
            }
            deadline = deadline.min(next_blink);
        }
        if latency_scene && let Some(kb) = keyboard.as_mut() {
            if let Some(r) = release_at
                && now >= r
            {
                let _ = kb.key(uinput::KEY_SPACE, false);
                release_at = None;
            }
            if settle_until.is_some() && now >= next_press && release_at.is_none() {
                if let Some(li) = app.windows.iter().position(|w| w.kind == Kind::Latency) {
                    focus_ok |= app.focused.as_ref() == Some(&app.windows[li].surface);
                }
                let idx = app.presses.len();
                app.presses.push(Press {
                    inject_ns: now_ns(),
                    ..Press::default()
                });
                app.unmatched_keys.push_back(idx);
                if let Err(e) = kb.key(uinput::KEY_SPACE, true) {
                    app.errors.push(format!("uinput key: {e}"));
                }
                release_at = Some(now + Duration::from_millis(30));
                // 200 to 300 ms apart, so presses do not lock to the refresh.
                next_press = now + Duration::from_millis(200 + rng.below(100));
            }
            deadline = deadline.min(next_press);
            if let Some(r) = release_at {
                deadline = deadline.min(r);
            }
        }
        if kinds.contains(&Kind::Float) && settle_until.is_some() && !matches!(o.mover, Mover::None)
        {
            if now >= next_motion {
                next_motion += motion_period;
                if next_motion < now {
                    next_motion = now + motion_period;
                }
                // One circle every 2 s.
                let a = motion_step as f64 / (2.0 * f64::from(o.motion_hz.max(1)))
                    * std::f64::consts::TAU;
                motion_step += 1;
                match &o.mover {
                    Mover::Uinput => {
                        if let (Some(p), Some(kb)) = (pointer.as_mut(), keyboard.as_mut()) {
                            let c = uinput::ABS_MAX / 2;
                            let r = f64::from(uinput::ABS_MAX) * 0.12;
                            if !dragging {
                                let _ = p.move_abs(c, c);
                                let _ = kb.key(uinput::KEY_LEFTMETA, true);
                                let _ = p.button_left(true);
                                dragging = true;
                            }
                            let x = c + (r * a.cos()) as i32 - r as i32;
                            let y = c + (r * a.sin()) as i32;
                            if let Err(e) = p.move_abs(x, y) {
                                app.errors.push(format!("uinput motion: {e}"));
                            }
                        }
                    }
                    Mover::SwayIpc(sock) => {
                        let x = 300 + (150.0 * a.cos()) as i32;
                        let y = 200 + (100.0 * a.sin()) as i32;
                        let cmd = format!("[app_id=\"poise-compare-float\"] move position {x} {y}");
                        if let Err(e) = sway_ipc_command(sock, &cmd) {
                            app.errors.push(format!("sway ipc: {e}"));
                        }
                    }
                    Mover::None => {}
                }
            }
            deadline = deadline.min(next_motion);
        }
        if let Some(t) = settle_until.filter(|_| measuring_since.is_none()) {
            deadline = deadline.min(t);
        }
        if let Some(t) = measuring_since {
            deadline = deadline.min(t + o.duration);
        }

        // Wait for events or the next timer.
        flush(&queue)?;
        queue
            .dispatch_pending(&mut app)
            .map_err(|e| e.to_string())?;
        flush(&queue)?;
        if let Some(guard) = queue.prepare_read() {
            let timeout = deadline.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd: std::os::fd::AsRawFd::as_raw_fd(&guard.connection_fd()),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            let r = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis().min(1000) as i32 + 1) };
            if r > 0 {
                match guard.read() {
                    Ok(_) => {}
                    // Woken without a whole message: read again next time.
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        queue
            .dispatch_pending(&mut app)
            .map_err(|e| e.to_string())?;
    }

    // End: counters first, then the cleanup that would add work.
    let wall_ns = now_ns() - wall_start;
    let proc_end = o.pid.and_then(procfs::sample);
    stop.store(true, Ordering::Relaxed);
    if let Some(s) = sampler {
        let _ = s.join();
    }
    if dragging {
        if let Some(p) = pointer.as_mut() {
            let _ = p.button_left(false);
        }
        if let Some(kb) = keyboard.as_mut() {
            let _ = kb.key(uinput::KEY_LEFTMETA, false);
        }
    }
    if let Some(kb) = keyboard.as_mut() {
        let _ = kb.key(uinput::KEY_SPACE, false);
    }
    run_hook(&o.at_end, &mut app.errors);
    let _ = queue.roundtrip(&mut app);

    let compositor = match (&proc_start, &proc_end) {
        (Some(a), Some(b)) => Some(procfs::delta(a, b, wall_ns, procfs::clock_ticks())),
        _ => None,
    };
    let power = power.lock().map(|v| v.clone()).unwrap_or_default();
    let watts: Vec<f64> = power.iter().filter_map(|b| b.watts).collect();
    let windows: Vec<_> = app
        .windows
        .iter()
        .map(|w| {
            let refresh = stats::median(&w.refresh_ns.iter().map(|&r| r as f64).collect::<Vec<_>>())
                .unwrap_or(0.0) as u64;
            let target = match w.kind {
                Kind::Video => VIDEO_PERIOD_NS,
                _ => refresh,
            };
            let intervals: Vec<f64> = w.presented.windows(2).map(|p| (p[1] - p[0]) as f64 / 1e6).collect();
            let measures_misses = matches!(w.kind, Kind::Scroll | Kind::Video);
            json!({
                "kind": format!("{:?}", w.kind),
                "logical_size": w.logical(),
                "buffer_scale": w.scale,
                "committed": w.committed,
                "presented": w.presented.len(),
                "discarded": w.discarded,
                "frame_callbacks": w.callbacks,
                "no_free_buffer": w.no_free_buffer,
                "refresh_ns": refresh,
                "missed": if measures_misses && app.presentation.is_some() && w.presented.len() >= 2 { Some(missed(&w.presented, refresh, target)) } else { None },
                "interval_ms_p50": stats::median(&intervals),
                "interval_ms_p95": stats::quantile(&intervals, 0.95),
            })
        })
        .collect();
    let monotonic = app.clock_id == Some(libc::CLOCK_MONOTONIC as u32);
    let latency_ms: Vec<f64> = app
        .presses
        .iter()
        .filter_map(|p| Some((p.presented_ns?.checked_sub(p.inject_ns)?) as f64 / 1e6))
        .filter(|_| monotonic)
        .collect();
    let delivery_ms: Vec<f64> = app
        .presses
        .iter()
        .filter_map(|p| Some((p.recv_ns?.checked_sub(p.inject_ns)?) as f64 / 1e6))
        .collect();
    Ok(json!({
        "scene": o.scene,
        "rep": o.rep,
        "duration_s": o.duration.as_secs_f64(),
        "wall_ns": wall_ns,
        "compositor_pid": o.pid,
        "compositor": compositor,
        "presentation_clock": app.clock_id,
        "presentation_clock_monotonic": monotonic,
        "windows": windows,
        "latency": if latency_scene { Some(json!({
            "uinput": o.uinput,
            "keyboard_focus": focus_ok,
            "presses": app.presses.len(),
            "received": app.presses.iter().filter(|p| p.recv_ns.is_some()).count(),
            "presented": latency_ms.len(),
            "discarded": app.presses.iter().filter(|p| p.discarded).count(),
            "press_to_present_ms": latency_ms,
            "press_to_client_ms": delivery_ms,
        })) } else { None },
        "power": {
            "samples": power.len(),
            "watts": watts,
            "status": power.iter().map(|b| b.status.clone()).collect::<std::collections::BTreeSet<_>>(),
            "capacity_start": power.first().and_then(|b| b.capacity),
            "capacity_end": power.last().and_then(|b| b.capacity),
        },
        "errors": app.errors,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_counts_skipped_refreshes() {
        let r = 8_333_333;
        let t: Vec<u64> = [0, 1, 2, 4, 5, 8].iter().map(|n| n * r).collect();
        assert_eq!(missed(&t, r, r), 1 + 2);
        assert_eq!(missed(&t, 0, 0), 0);
        // 60 fps on 120 Hz: two refreshes apart is on time, three is a miss.
        let v = [0, 2 * r, 4 * r, 7 * r];
        assert_eq!(missed(&v, r, VIDEO_PERIOD_NS), 1);
        // Without a refresh from the compositor, count in targets.
        assert_eq!(missed(&v, 0, VIDEO_PERIOD_NS), 0);
    }

    #[test]
    fn pixels_are_premultiplied() {
        assert_eq!(argb(0xFF, 0x12_34_56), 0xFF12_3456);
        assert_eq!(argb(0x80, 0xFF_FF_FF), 0x8080_8080);
        assert_eq!(argb(0, 0xFF_FF_FF), 0);
    }

    #[test]
    fn every_scene_has_windows() {
        for s in SCENES {
            assert!(kinds(s).is_some(), "{s}");
        }
        assert!(kinds("nope").is_none());
    }

    #[test]
    fn paint_damages_only_what_changes() {
        let (w, h) = (200, 120);
        let mut px = vec![0u32; w * h];
        assert_eq!(
            paint(&mut px, w, h, 1, Kind::Scroll, 3, true, true, 0xFF),
            None
        );
        let d = paint(&mut px, w, h, 1, Kind::Video, 1, true, false, 0xFF).unwrap();
        assert!(d.2 < w && d.3 < h);
        let d = paint(&mut px, w, h, 1, Kind::Blink, 0, false, true, 0xFF).unwrap();
        assert_eq!((d.2, d.3), (8, 16));
    }
}
