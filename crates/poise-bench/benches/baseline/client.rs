//! The Wayland side of the benchmark: one client with many windows that answers configures the way
//! an application does, and one that has a virtual pointer and keyboard.

use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use smithay::input::keyboard::xkb;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, ZwlrLayerSurfaceV1},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use crate::screen;
use crate::window_view::poise_window_view_manager_v1::PoiseWindowViewManagerV1;
use crate::window_view::poise_window_view_v1::PoiseWindowViewV1;

#[derive(Default)]
struct Globals {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointers: Option<ZwlrVirtualPointerManagerV1>,
    keyboards: Option<ZwpVirtualKeyboardManagerV1>,
    layers: Option<ZwlrLayerShellV1>,
    views: Option<PoiseWindowViewManagerV1>,
}

/// A panel that shows windows of other clients (or, here, of this one).
pub struct Panel {
    surface: wl_surface::WlSurface,
    layer: ZwlrLayerSurfaceV1,
    views: Vec<PoiseWindowViewV1>,
}

struct Window {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    size: (i32, i32),
    mapped: bool,
}

#[derive(Default)]
pub struct State {
    globals: Globals,
    pool: Option<wl_shm_pool::WlShmPool>,
    buffers: HashMap<(i32, i32, u32), wl_buffer::WlBuffer>,
    windows: Vec<Window>,
    focus: Option<wl_surface::WlSurface>,
    commits: u32,
    pub configures: u64,
    panel_configured: bool,
    pub motions: u64,
    /// Every key press, with the index of the window that got it.
    pub presses: Vec<(u32, Option<usize>)>,
}

impl State {
    fn buffer(
        &mut self,
        (w, h): (i32, i32),
        variant: u32,
        qh: &QueueHandle<Self>,
    ) -> wl_buffer::WlBuffer {
        let pool = self.pool.as_ref().expect("shm pool");
        self.buffers
            .entry((w, h, variant))
            .or_insert_with(|| pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ()))
            .clone()
    }

    fn draw(&mut self, index: usize, variant: u32, frame_callback: bool, qh: &QueueHandle<Self>) {
        let size = self.windows[index].size;
        let buffer = self.buffer(size, variant, qh);
        let surface = &self.windows[index].surface;
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, size.0, size.1);
        if frame_callback {
            surface.frame(qh, ());
        }
        surface.commit();
        self.windows[index].mapped = true;
    }

    fn window_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.windows.iter().position(|w| &w.surface == surface)
    }

    pub fn focused(&self) -> Option<usize> {
        self.window_of(self.focus.as_ref()?)
    }
}

/// Send what is queued. When the compositor is stopped (a debugger, or the host freezing a job), its
/// socket fills up: wait for room instead of failing.
fn flush(conn: &Connection) {
    loop {
        match conn.flush() {
            Ok(()) => return,
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let mut fd = libc::pollfd {
                    fd: conn.as_fd().as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one valid pollfd.
                unsafe { libc::poll(&raw mut fd, 1, 1000) };
            }
            Err(e) => panic!("flush: {e}"),
        }
    }
}

/// One application with any number of windows.
pub struct App {
    conn: Connection,
    queue: EventQueue<State>,
    pub state: State,
}

impl App {
    pub fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("connect");
        let conn = Connection::from_socket(stream).expect("connection");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut state = State::default();
        queue.roundtrip(&mut state).expect("globals");

        // One opaque picture, as large as the output. Every buffer is a view of its start.
        let mut file = tempfile::tempfile().expect("shm file");
        let (width, height) = screen();
        let size = width * height * 4;
        // In pieces: the heap of this process is measured, and the clients' share must stay small.
        let row = vec![0xFF; width as usize * 4];
        for _ in 0..height {
            file.write_all(&row).expect("fill shm file");
        }
        file.seek(SeekFrom::Start(0)).expect("rewind");
        let shm = state.globals.shm.as_ref().expect("wl_shm");
        state.pool = Some(shm.create_pool(file.as_fd(), size as i32, &qh, ()));
        let seat = state.globals.seat.as_ref().expect("wl_seat");
        seat.get_pointer(&qh, ());
        seat.get_keyboard(&qh, ());
        queue.roundtrip(&mut state).expect("seat");
        Self { conn, queue, state }
    }

    /// Open a window titled `w<index>` and wait until it has its first buffer.
    pub fn open(&mut self) -> usize {
        let qh = self.queue.handle();
        let index = self.state.windows.len();
        let globals = &self.state.globals;
        let surface = globals
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        let wm_base = globals.wm_base.as_ref().expect("xdg_wm_base");
        let xdg = wm_base.get_xdg_surface(&surface, &qh, index);
        let toplevel = xdg.get_toplevel(&qh, index);
        toplevel.set_title(format!("w{index}"));
        toplevel.set_app_id("baseline".to_string());
        surface.commit();
        self.state.windows.push(Window {
            surface,
            xdg,
            toplevel,
            size: (640, 480),
            mapped: false,
        });
        let mapped = self.pump_until(Duration::from_secs(5), |s| s.windows[index].mapped);
        assert!(mapped, "window {index} got no configure");
        self.queue.roundtrip(&mut self.state).expect("map window");
        index
    }

    /// Close the window opened last, as an application does: role, then surface.
    pub fn close_last(&mut self) {
        let window = self.state.windows.pop().expect("a window to close");
        window.toplevel.destroy();
        window.xdg.destroy();
        window.surface.destroy();
        flush(&self.conn);
    }

    /// A panel with pictures of `size`, `columns` in a row, one for each window named.
    pub fn open_panel(
        &mut self,
        columns: usize,
        size: (i32, i32),
        identifiers: &[String],
    ) -> Panel {
        let qh = self.queue.handle();
        let globals = &self.state.globals;
        let compositor = globals.compositor.as_ref().expect("wl_compositor");
        let surface = compositor.create_surface(&qh, ());
        let layers = globals.layers.as_ref().expect("layer shell");
        let layer =
            layers.get_layer_surface(&surface, None, Layer::Top, "baseline".into(), &qh, ());
        let rows = identifiers.len().div_ceil(columns);
        let (w, h) = (size.0 * columns as i32, size.1 * rows as i32);
        layer.set_size(w as u32, h as u32);
        layer.set_anchor(Anchor::Bottom | Anchor::Right);
        surface.commit();
        self.state.panel_configured = false;
        let configured = self.pump_until(Duration::from_secs(5), |s| s.panel_configured);
        assert!(configured, "the panel got no configure");
        let manager = self.state.globals.views.as_ref().expect("window views");
        let mut views = Vec::with_capacity(identifiers.len());
        for (i, identifier) in identifiers.iter().enumerate() {
            let view = manager.get_view(&surface, identifier.clone(), &qh, ());
            let (x, y) = (i % columns * size.0 as usize, i / columns * size.1 as usize);
            view.set_destination(
                x as f64 + 4.0,
                y as f64 + 4.0,
                f64::from(size.0) - 8.0,
                f64::from(size.1) - 8.0,
            );
            view.set_corner_radii(10.0, 10.0, 10.0, 10.0);
            views.push(view);
        }
        let buffer = self.state.buffer((w, h), 0, &qh);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.queue.roundtrip(&mut self.state).expect("map panel");
        Panel {
            surface,
            layer,
            views,
        }
    }

    pub fn close_panel(&mut self, panel: Panel) {
        panel.views.iter().for_each(PoiseWindowViewV1::destroy);
        panel.layer.destroy();
        panel.surface.destroy();
        self.queue.roundtrip(&mut self.state).expect("close panel");
    }

    /// Draw new content in one window and ask for a frame callback, as a video or a game does.
    pub fn commit(&mut self, index: usize) {
        self.state.commits += 1;
        let variant = self.state.commits % 2;
        self.state.draw(index, variant, true, &self.queue.handle());
        flush(&self.conn);
    }

    /// The same from one of two buffers that only this window has.
    pub fn commit_own(&mut self, index: usize, round: usize) {
        let variant = (2 + 2 * index + round % 2) as u32;
        self.state.draw(index, variant, true, &self.queue.handle());
        flush(&self.conn);
    }

    /// Handle events until `done` or the timeout, and return whether it was `done`.
    pub fn pump_until(&mut self, timeout: Duration, mut done: impl FnMut(&State) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.queue
                .dispatch_pending(&mut self.state)
                .expect("dispatch");
            flush(&self.conn);
            if done(&self.state) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut fd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ts = libc::timespec {
                tv_sec: left.as_secs() as libc::time_t,
                tv_nsec: libc::c_long::from(left.subsec_nanos() as i32),
            };
            // SAFETY: one valid pollfd, a valid timeout, and no signal mask.
            let ready = unsafe { libc::ppoll(&raw mut fd, 1, &raw const ts, std::ptr::null()) };
            if ready > 0 {
                guard.read().expect("read events");
            }
        }
    }

    pub fn pump_to(&mut self, deadline: Instant) {
        self.pump_until(deadline.saturating_duration_since(Instant::now()), |_| {
            false
        });
    }
}

/// A virtual pointer and a virtual keyboard with a US keymap.
pub struct Input {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
}

/// The Mod4 bit of the XKB modifier mask.
const LOGO: u32 = 64;

impl Input {
    pub fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("connect");
        let conn = Connection::from_socket(stream).expect("connection");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut state = State::default();
        queue.roundtrip(&mut state).expect("globals");
        let seat = state.globals.seat.as_ref().expect("wl_seat");
        let pointers = state.globals.pointers.as_ref().expect("virtual pointer");
        let pointer = pointers.create_virtual_pointer(Some(seat), &qh, ());
        let keyboards = state.globals.keyboards.as_ref().expect("virtual keyboard");
        let keyboard = keyboards.create_virtual_keyboard(seat, &qh, ());

        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
        let keymap = xkb::Keymap::new_from_names(&context, "", "", "us", "", None, flags)
            .expect("keymap")
            .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let mut file = tempfile::tempfile().expect("keymap file");
        file.write_all(keymap.as_bytes()).expect("write keymap");
        file.write_all(&[0]).expect("end keymap");
        let size = u32::try_from(keymap.len() + 1).expect("keymap size");
        keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1.into(), file.as_fd(), size);
        queue.roundtrip(&mut state).expect("create devices");
        Self {
            conn,
            queue,
            state,
            pointer,
            keyboard,
        }
    }

    /// Send one motion event without waiting.
    pub fn motion(&self, x: u32, y: u32) {
        let (width, height) = screen();
        self.pointer.motion_absolute(1, x, y, width, height);
        self.pointer.frame();
        flush(&self.conn);
    }

    fn tap(&self, key: u32, modifiers: u32) {
        self.keyboard.modifiers(modifiers, 0, 0, 0);
        self.keyboard.key(0, key, 1);
        self.keyboard.key(1, key, 0);
        self.keyboard.modifiers(0, 0, 0, 0);
    }

    /// Press and release Mod4 with `key` without waiting.
    pub fn binding(&self, key: u32) {
        self.tap(key, LOGO);
        flush(&self.conn);
    }

    /// Press and release `key` without waiting.
    pub fn key(&self, key: u32) {
        self.tap(key, 0);
        flush(&self.conn);
    }

    /// A binding and directly after it, in the same message, a plain key.
    pub fn binding_then_key(&self, binding: u32, key: u32) {
        self.tap(binding, LOGO);
        self.tap(key, 0);
        flush(&self.conn);
    }

    /// Wait until the compositor has handled everything that was sent.
    pub fn sync(&mut self) {
        self.queue.roundtrip(&mut self.state).expect("sync input");
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name, interface, ..
        } = event
        else {
            return;
        };
        let g = &mut state.globals;
        match interface.as_str() {
            "wl_compositor" => g.compositor = Some(registry.bind(name, 4, qh, ())),
            "wl_shm" => g.shm = Some(registry.bind(name, 1, qh, ())),
            "xdg_wm_base" => g.wm_base = Some(registry.bind(name, 1, qh, ())),
            "wl_seat" => g.seat = Some(registry.bind(name, 5, qh, ())),
            "zwlr_virtual_pointer_manager_v1" => g.pointers = Some(registry.bind(name, 1, qh, ())),
            "zwp_virtual_keyboard_manager_v1" => g.keyboards = Some(registry.bind(name, 1, qh, ())),
            "zwlr_layer_shell_v1" => g.layers = Some(registry.bind(name, 1, qh, ())),
            "poise_window_view_manager_v1" => g.views = Some(registry.bind(name, 1, qh, ())),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
            state.panel_configured = true;
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, usize> for State {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        &index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // `close_last` may have removed the window while its events were on the way.
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && width > 0
            && height > 0
            && index < state.windows.len()
        {
            let (most_wide, most_high) = screen();
            state.windows[index].size = (width.min(most_wide as i32), height.min(most_high as i32));
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, usize> for State {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        &index: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && index < state.windows.len()
        {
            state.configures += 1;
            xdg.ack_configure(serial);
            state.draw(index, 0, false, qh);
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Motion { .. } = event {
            state.motions += 1;
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => state.focus = Some(surface),
            wl_keyboard::Event::Leave { surface, .. }
                if state.focus.as_ref().is_some_and(|f| f.id() == surface.id()) =>
            {
                state.focus = None;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                let window = state.focused();
                state.presses.push((key, window));
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_callback::WlCallback);
delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ZwlrLayerShellV1);
delegate_noop!(State: PoiseWindowViewManagerV1);
delegate_noop!(State: PoiseWindowViewV1);
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);
