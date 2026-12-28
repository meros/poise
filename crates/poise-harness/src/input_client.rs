//! Tier 3 input-protocol client: a minimal real Wayland client that binds `wl_seat` plus the
//! dogfood input protocols (`zwp_relative_pointer_v1`, `zwp_pointer_constraints_v1`,
//! `zwp_text_input_v3`, `zwp_input_method_v2`, `zwp_keyboard_shortcuts_inhibit_v1`,
//! `zwp_pointer_gestures_v1`, `zwlr_virtual_pointer_v1`) and records the events it receives.

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{Mode, ZxdgToplevelDecorationV1},
};

/// Recorded protocol state of an [`InputTestClient`].
#[derive(Default)]
pub struct InputClientState {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub seat: Option<wl_seat::WlSeat>,
    pub relative_mgr: Option<ZwpRelativePointerManagerV1>,
    pub constraints: Option<ZwpPointerConstraintsV1>,
    pub text_input_mgr: Option<ZwpTextInputManagerV3>,
    pub input_method_mgr: Option<ZwpInputMethodManagerV2>,
    pub inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    pub gestures_mgr: Option<ZwpPointerGesturesV1>,
    pub virtual_pointer_mgr: Option<ZwlrVirtualPointerManagerV1>,
    pub security_context_mgr: Option<WpSecurityContextManagerV1>,
    pub decoration_mgr: Option<ZxdgDecorationManagerV1>,
    pub data_device_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    /// Every global interface name the registry advertised to this client.
    pub advertised: Vec<String>,

    pub surface: Option<wl_surface::WlSurface>,
    pub xdg_surface: Option<xdg_surface::XdgSurface>,
    pub toplevel: Option<xdg_toplevel::XdgToplevel>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub relative_pointer: Option<ZwpRelativePointerV1>,
    pub locked_pointer: Option<ZwpLockedPointerV1>,
    pub confined_pointer: Option<ZwpConfinedPointerV1>,
    pub text_input: Option<ZwpTextInputV3>,
    pub input_method: Option<ZwpInputMethodV2>,
    pub ime_popup_surface: Option<wl_surface::WlSurface>,
    pub ime_popup: Option<ZwpInputPopupSurfaceV2>,
    pub inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    pub swipe_gesture: Option<ZwpPointerGestureSwipeV1>,
    pub virtual_pointer: Option<ZwlrVirtualPointerV1>,

    pub pending_configure_serial: Option<u32>,
    pub configure_size: Option<(i32, i32)>,
    pub configure_count: usize,
    /// The last configure had the `fullscreen` state.
    pub fullscreen: bool,
    /// Every `wl_output` by name.
    pub outputs: Vec<(String, wl_output::WlOutput)>,
    pub mapped: bool,

    pub pointer_inside: bool,
    pub pointer_motions: Vec<(f64, f64)>,
    pub relative_motions: Vec<(f64, f64)>,
    pub constraint_events: Vec<&'static str>,
    pub keyboard_focused: bool,
    pub keys: Vec<(u32, bool)>,
    pub buttons: Vec<(u32, bool)>,
    /// How many scrolls it got.
    pub axis_events: usize,
    pub swipe_begins: Vec<u32>,
    /// Every swipe update `(dx, dy)`, in order.
    pub swipe_updates: Vec<(f64, f64)>,
    /// Every swipe end: whether it was cancelled.
    pub swipe_ends: Vec<bool>,

    pub text_input_entered: bool,
    pub committed_text: Vec<String>,
    pub text_input_done: u32,

    pub im_active: bool,
    pub im_done: u32,
    pub im_content_purpose: Option<u32>,
    pub ime_popup_cursor_rects: Vec<(i32, i32, i32, i32)>,

    pub inhibitor_active: Option<bool>,

    pub last_button_serial: Option<u32>,
    /// What happened to a drag: `enter`, `action`, `leave`, `drop`, `cancelled`, `performed`.
    pub drag_events: Vec<&'static str>,
}

/// Keeps a security-context listener alive (dropping the close fd ends it).
pub struct SandboxListener {
    _context: WpSecurityContextV1,
    _listener: std::os::unix::net::UnixListener,
    _close_keep: UnixStream,
    _close_fd: UnixStream,
}

/// Minimal real Wayland client for input-protocol round-trips.
pub struct InputTestClient {
    pub conn: Connection,
    pub queue: EventQueue<InputClientState>,
    pub state: InputClientState,
    shm_files: Vec<tempfile::NamedTempFile>,
}

impl InputTestClient {
    pub fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path).expect("connect wayland socket");
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue::<InputClientState>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = InputClientState::default();
        queue
            .roundtrip(&mut state)
            .expect("initial registry roundtrip");
        // Second roundtrip delivers wl_seat capabilities.
        queue.roundtrip(&mut state).expect("seat roundtrip");
        Self {
            conn,
            queue,
            state,
            shm_files: Vec::new(),
        }
    }

    fn qh(&self) -> QueueHandle<InputClientState> {
        self.queue.handle()
    }

    /// Map an `xdg_toplevel` with a solid buffer at the configured size.
    pub fn open_toplevel(&mut self, title: &str) {
        self.map_toplevel(title, None, |_| {});
    }

    /// Map a toplevel that leaves its title bar to Poise.
    pub fn open_with_bar_of_poise(&mut self, title: &str) {
        let (mgr, qh) = (self.state.decoration_mgr.clone(), self.qh());
        self.open_with(title, |t| {
            let mgr = mgr.expect("zxdg_decoration_manager_v1");
            let decoration = mgr.get_toplevel_decoration(t, &qh, ());
            decoration.set_mode(Mode::ServerSide);
        });
    }

    /// Map a toplevel that asks for fullscreen (on `output`) before its first commit.
    pub fn open_fullscreen(&mut self, title: &str, output: Option<&str>) {
        let output = output.map(|name| self.output(name));
        self.open_with(title, |t| t.set_fullscreen(output.as_ref()));
    }

    /// Map a toplevel after `before_commit` sent its requests ahead of the first commit.
    pub fn open_with(
        &mut self,
        title: &str,
        before_commit: impl FnOnce(&xdg_toplevel::XdgToplevel),
    ) {
        self.map_toplevel(title, None, before_commit);
    }

    /// The `wl_output` called `name`.
    pub fn output(&self, name: &str) -> wl_output::WlOutput {
        let found = self.state.outputs.iter().find(|(n, _)| n == name);
        found
            .unwrap_or_else(|| panic!("no output {name}"))
            .1
            .clone()
    }

    /// Send requests on the toplevel and return how many configures answered them.
    pub fn request(&mut self, send: impl FnOnce(&xdg_toplevel::XdgToplevel)) -> usize {
        self.roundtrip();
        let before = self.state.configure_count;
        send(self.state.toplevel.as_ref().expect("toplevel"));
        self.roundtrip();
        self.state.configure_count - before
    }

    /// Map a second toplevel with the current one as its parent.
    pub fn open_dialog(&mut self, title: &str) {
        let parent = self.state.toplevel.clone();
        self.state.configure_count = 0;
        self.map_toplevel(title, parent.as_ref(), |_| {});
    }

    fn map_toplevel(
        &mut self,
        title: &str,
        parent: Option<&xdg_toplevel::XdgToplevel>,
        before_commit: impl FnOnce(&xdg_toplevel::XdgToplevel),
    ) {
        let qh = self.qh();
        let surface = self
            .state
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        let xdg = self
            .state
            .wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(title.to_string());
        toplevel.set_parent(parent);
        before_commit(&toplevel);
        surface.commit();
        self.state.surface = Some(surface);
        self.state.xdg_surface = Some(xdg);
        self.state.toplevel = Some(toplevel);
        self.wait_until(|s| s.configure_count > 0);
        self.commit_buffer();
    }

    fn commit_buffer(&mut self) {
        let (w, h) = self.state.configure_size.unwrap_or((256, 256));
        self.commit_buffer_with_margin(w, h, 0);
    }

    /// Redraw like a client with its own shadow: `margin` see-through pixels around an opaque
    /// white window of the configured size, declared with `xdg_surface.set_window_geometry`.
    pub fn redraw_with_shadow_margin(&mut self, margin: i32) {
        let (w, h) = self.state.configure_size.expect("configured");
        self.state
            .xdg_surface
            .as_ref()
            .expect("xdg_surface")
            .set_window_geometry(margin, margin, w, h);
        self.commit_buffer_with_margin(w, h, margin);
    }

    /// Commit an opaque ARGB8888 buffer of arbitrary logical size `(w, h)` painted by `pixel_bgra`.
    pub fn commit_custom_buffer(
        &mut self,
        w: i32,
        h: i32,
        pixel_bgra: impl Fn(i32, i32) -> [u8; 4],
    ) {
        let (w, h) = (w.max(1), h.max(1));
        let stride = w * 4;
        let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
        for y in 0..h {
            let row: Vec<u8> = (0..w).flat_map(|x| pixel_bgra(x, y)).collect();
            file.write_all(&row).expect("write shm");
        }
        file.flush().expect("flush shm");
        let qh = self.qh();
        let pool = self.state.shm.as_ref().expect("wl_shm").create_pool(
            file.as_file().as_fd(),
            stride * h,
            &qh,
            (),
        );
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
        if let (Some(serial), Some(xdg)) = (
            self.state.pending_configure_serial.take(),
            self.state.xdg_surface.as_ref(),
        ) {
            xdg.ack_configure(serial);
        }
        let surface = self.state.surface.as_ref().expect("surface");
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        pool.destroy();
        self.shm_files.push(file);
        self.state.mapped = true;
        self.roundtrip();
    }

    /// Promise that the surface is opaque there. Takes effect with the next commit.
    pub fn set_opaque_region(&self, x: i32, y: i32, w: i32, h: i32) {
        let compositor = self.state.compositor.as_ref().expect("wl_compositor");
        let region = compositor.create_region(&self.qh(), ());
        region.add(x, y, w, h);
        let surface = self.state.surface.as_ref().expect("surface");
        surface.set_opaque_region(Some(&region));
        region.destroy();
    }

    fn commit_buffer_with_margin(&mut self, w: i32, h: i32, margin: i32) {
        let (w, h) = (w.max(1) + 2 * margin, h.max(1) + 2 * margin);
        let stride = w * 4;
        let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
        for y in 0..h {
            let row: Vec<u8> = (0..w)
                .flat_map(|x| {
                    let inside =
                        (margin..w - margin).contains(&x) && (margin..h - margin).contains(&y);
                    match (margin, inside) {
                        (0, _) => [0x80; 4],
                        (_, true) => [0xff; 4],
                        (_, false) => [0; 4],
                    }
                })
                .collect();
            file.write_all(&row).expect("write shm");
        }
        file.flush().expect("flush shm");
        let qh = self.qh();
        let pool = self.state.shm.as_ref().expect("wl_shm").create_pool(
            file.as_file().as_fd(),
            stride * h,
            &qh,
            (),
        );
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
        if let (Some(serial), Some(xdg)) = (
            self.state.pending_configure_serial.take(),
            self.state.xdg_surface.as_ref(),
        ) {
            xdg.ack_configure(serial);
        }
        let surface = self.state.surface.as_ref().expect("surface");
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        pool.destroy();
        self.shm_files.push(file);
        self.state.mapped = true;
        self.roundtrip();
    }

    pub fn bind_pointer(&mut self) {
        let qh = self.qh();
        let seat = self.state.seat.as_ref().expect("wl_seat");
        self.state.pointer = Some(seat.get_pointer(&qh, ()));
        self.roundtrip();
    }

    pub fn bind_keyboard(&mut self) {
        let qh = self.qh();
        let seat = self.state.seat.as_ref().expect("wl_seat");
        self.state.keyboard = Some(seat.get_keyboard(&qh, ()));
        self.roundtrip();
    }

    pub fn bind_relative_pointer(&mut self) {
        let qh = self.qh();
        let mgr = self
            .state
            .relative_mgr
            .as_ref()
            .expect("relative pointer mgr");
        let pointer = self.state.pointer.as_ref().expect("wl_pointer");
        self.state.relative_pointer = Some(mgr.get_relative_pointer(pointer, &qh, ()));
        self.roundtrip();
    }

    pub fn lock_pointer(&mut self) {
        let qh = self.qh();
        let c = self
            .state
            .constraints
            .as_ref()
            .expect("pointer constraints");
        let locked = c.lock_pointer(
            self.state.surface.as_ref().expect("surface"),
            self.state.pointer.as_ref().expect("wl_pointer"),
            None,
            Lifetime::Persistent,
            &qh,
            (),
        );
        self.state.locked_pointer = Some(locked);
        self.state.surface.as_ref().expect("surface").commit();
        self.roundtrip();
    }

    pub fn confine_pointer(&mut self) {
        let qh = self.qh();
        let c = self
            .state
            .constraints
            .as_ref()
            .expect("pointer constraints");
        let confined = c.confine_pointer(
            self.state.surface.as_ref().expect("surface"),
            self.state.pointer.as_ref().expect("wl_pointer"),
            None,
            Lifetime::Persistent,
            &qh,
            (),
        );
        self.state.confined_pointer = Some(confined);
        self.state.surface.as_ref().expect("surface").commit();
        self.roundtrip();
    }

    pub fn bind_swipe_gestures(&mut self) {
        let qh = self.qh();
        let mgr = self.state.gestures_mgr.as_ref().expect("pointer gestures");
        let pointer = self.state.pointer.as_ref().expect("wl_pointer");
        self.state.swipe_gesture = Some(mgr.get_swipe_gesture(pointer, &qh, ()));
        self.roundtrip();
    }

    pub fn create_text_input(&mut self) {
        let qh = self.qh();
        let mgr = self.state.text_input_mgr.as_ref().expect("text input mgr");
        let seat = self.state.seat.as_ref().expect("wl_seat");
        self.state.text_input = Some(mgr.get_text_input(seat, &qh, ()));
        self.roundtrip();
    }

    /// `enable` + content type + `commit` on the text input (as a GTK entry does on focus).
    pub fn enable_text_input(&mut self) {
        let ti = self.state.text_input.as_ref().expect("text input");
        ti.enable();
        ti.set_content_type(
            zwp_text_input_v3::ContentHint::None,
            zwp_text_input_v3::ContentPurpose::Email,
        );
        ti.commit();
        self.roundtrip();
    }

    pub fn disable_text_input(&mut self) {
        let ti = self.state.text_input.as_ref().expect("text input");
        ti.disable();
        ti.commit();
        self.roundtrip();
    }

    pub fn set_text_input_cursor_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let ti = self.state.text_input.as_ref().expect("text input");
        ti.set_cursor_rectangle(x, y, w, h);
        ti.commit();
        self.roundtrip();
    }

    pub fn create_input_method(&mut self) {
        let qh = self.qh();
        let mgr = self
            .state
            .input_method_mgr
            .as_ref()
            .expect("input method mgr");
        let seat = self.state.seat.as_ref().expect("wl_seat");
        self.state.input_method = Some(mgr.get_input_method(seat, &qh, ()));
        self.roundtrip();
    }

    /// IME side: create a `zwp_input_popup_surface_v2` and attach a `(w, h)` SHM buffer.
    pub fn create_ime_popup(&mut self, w: i32, h: i32) {
        let qh = self.qh();
        let surface = self
            .state
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        let im = self.state.input_method.as_ref().expect("input method");
        let popup = im.get_input_popup_surface(&surface, &qh, ());
        let stride = w * 4;
        let mut file = tempfile::NamedTempFile::new().expect("ime shm");
        let row = vec![0xffu8; stride as usize];
        for _ in 0..h {
            file.write_all(&row).expect("write ime shm");
        }
        file.flush().expect("flush ime shm");
        let pool = self.state.shm.as_ref().expect("wl_shm").create_pool(
            file.as_file().as_fd(),
            stride * h,
            &qh,
            (),
        );
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        pool.destroy();
        self.shm_files.push(file);
        self.state.ime_popup_surface = Some(surface);
        self.state.ime_popup = Some(popup);
        self.roundtrip();
    }

    /// IME side: commit a string for the active text input.
    pub fn ime_commit_string(&mut self, text: &str) {
        let im = self.state.input_method.as_ref().expect("input method");
        im.commit_string(text.to_string());
        im.commit(self.state.im_done);
        self.roundtrip();
    }

    pub fn inhibit_shortcuts(&mut self) {
        let qh = self.qh();
        let mgr = self.state.inhibit_mgr.as_ref().expect("inhibit mgr");
        let inhibitor = mgr.inhibit_shortcuts(
            self.state.surface.as_ref().expect("surface"),
            self.state.seat.as_ref().expect("wl_seat"),
            &qh,
            (),
        );
        self.state.inhibitor = Some(inhibitor);
        self.roundtrip();
    }

    pub fn create_virtual_pointer(&mut self) {
        let qh = self.qh();
        let mgr = self
            .state
            .virtual_pointer_mgr
            .as_ref()
            .expect("virtual pointer mgr");
        self.state.virtual_pointer =
            Some(mgr.create_virtual_pointer(self.state.seat.as_ref(), &qh, ()));
        self.roundtrip();
    }

    pub fn virtual_pointer_motion(&mut self, dx: f64, dy: f64) {
        let vp = self
            .state
            .virtual_pointer
            .as_ref()
            .expect("virtual pointer");
        vp.motion(1, dx, dy);
        vp.frame();
        self.roundtrip();
    }

    pub fn virtual_pointer_motion_absolute(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let vp = self
            .state
            .virtual_pointer
            .as_ref()
            .expect("virtual pointer");
        vp.motion_absolute(1, x, y, w, h);
        vp.frame();
        self.roundtrip();
    }

    pub fn virtual_pointer_button(&mut self, button: u32, pressed: bool) {
        let vp = self
            .state
            .virtual_pointer
            .as_ref()
            .expect("virtual pointer");
        let state = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        vp.button(1, button, state);
        vp.frame();
        self.roundtrip();
    }

    /// Turn the wheel down by `amount`.
    pub fn virtual_pointer_scroll(&mut self, amount: f64) {
        let vp = self
            .state
            .virtual_pointer
            .as_ref()
            .expect("virtual pointer");
        vp.axis(1, wl_pointer::Axis::VerticalScroll, amount);
        vp.frame();
        self.roundtrip();
    }

    /// Issue `xdg_toplevel.move(seat, serial)` for client-side-decorated interactive move.
    pub fn request_toplevel_move(&mut self, serial: u32) {
        let seat = self.state.seat.clone().expect("wl_seat");
        let toplevel = self.state.toplevel.as_ref().expect("xdg_toplevel");
        toplevel._move(&seat, serial);
        self.roundtrip();
    }

    /// Start a drag-and-drop with the last button press. The client takes any drop on itself.
    pub fn start_drag(&mut self) {
        let qh = self.qh();
        let seat = self.state.seat.clone().expect("wl_seat");
        let mgr = self.state.data_device_mgr.as_ref().expect("wl_data_device");
        let source = mgr.create_data_source(&qh, ());
        source.offer("text/plain".to_string());
        source.set_actions(wl_data_device_manager::DndAction::Copy);
        let serial = self.state.last_button_serial.expect("a button press");
        let surface = self.state.surface.as_ref().expect("wl_surface");
        mgr.get_data_device(&seat, &qh, ())
            .start_drag(Some(&source), surface, None, serial);
        self.roundtrip();
    }

    /// Issue `xdg_toplevel.resize(seat, serial, edges)` for client-side-decorated interactive resize.
    pub fn request_toplevel_resize(&mut self, serial: u32, edges: xdg_toplevel::ResizeEdge) {
        let seat = self.state.seat.clone().expect("wl_seat");
        let toplevel = self.state.toplevel.as_ref().expect("xdg_toplevel");
        toplevel.resize(&seat, serial, edges);
        self.roundtrip();
    }

    /// Create a Flatpak-style `wp_security_context_v1` listener at `socket_path`. Clients that
    /// connect there are sandboxed. The listener lives until the returned guard is dropped.
    pub fn create_sandbox_listener(&mut self, socket_path: &Path) -> SandboxListener {
        let listener = std::os::unix::net::UnixListener::bind(socket_path).expect("bind sandbox");
        let (close_keep, close_fd) = UnixStream::pair().expect("close fd pair");
        let qh = self.qh();
        let ctx = self
            .state
            .security_context_mgr
            .as_ref()
            .expect("wp_security_context_manager_v1")
            .create_listener(listener.as_fd(), close_fd.as_fd(), &qh, ());
        ctx.set_sandbox_engine("org.flatpak".to_string());
        ctx.set_app_id("org.example.Untrusted".to_string());
        ctx.set_instance_id("1".to_string());
        ctx.commit();
        self.roundtrip();
        SandboxListener {
            _context: ctx,
            _listener: listener,
            _close_keep: close_keep,
            _close_fd: close_fd,
        }
    }

    pub fn roundtrip(&mut self) {
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Pump events until `pred` holds; returns false only once the hang guard
    /// ([`crate::wait::guard`]) runs out.
    pub fn wait_until(&mut self, mut pred: impl FnMut(&InputClientState) -> bool) -> bool {
        let mut patience = crate::wait::Patience::new();
        loop {
            self.roundtrip();
            if pred(&self.state) {
                return true;
            }
            if patience.exhausted() {
                return false;
            }
            std::thread::sleep(crate::wait::POLL);
        }
    }

    /// Pump events for at least `duration` and [`crate::wait::min_roundtrips`] roundtrips, to
    /// see that something does not happen. Load makes such a check weaker, never false.
    pub fn pump_for(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut left = crate::wait::min_roundtrips(duration);
        while left > 0 || Instant::now() < deadline {
            left = left.saturating_sub(1);
            self.roundtrip();
            std::thread::sleep(crate::wait::POLL);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for InputClientState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        state.advertised.push(interface.clone());
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(5), qh, ())),
            "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
            "xdg_wm_base" => state.wm_base = Some(registry.bind(name, version.min(5), qh, ())),
            "wl_seat" => state.seat = Some(registry.bind(name, version.min(7), qh, ())),
            "wl_output" => {
                let _: wl_output::WlOutput = registry.bind(name, version.min(4), qh, ());
            }
            "zwp_relative_pointer_manager_v1" => {
                state.relative_mgr = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_pointer_constraints_v1" => {
                state.constraints = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_text_input_manager_v3" => {
                state.text_input_mgr = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_input_method_manager_v2" => {
                state.input_method_mgr = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                state.inhibit_mgr = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_pointer_gestures_v1" => {
                state.gestures_mgr = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "wp_security_context_manager_v1" => {
                state.security_context_mgr = Some(registry.bind(name, 1, qh, ()));
            }
            "zxdg_decoration_manager_v1" => {
                state.decoration_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_data_device_manager" => {
                state.data_device_mgr = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "zwlr_virtual_pointer_manager_v1" => {
                state.virtual_pointer_mgr = Some(registry.bind(name, version.min(2), qh, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for InputClientState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for InputClientState {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configure_count += 1;
            if state.mapped {
                // Already mapped: ack and commit the (resizable) shm buffer straight away.
                xdg.ack_configure(serial);
                if let Some(surface) = &state.surface {
                    surface.commit();
                }
            } else {
                state.pending_configure_serial = Some(serial);
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            if width > 0 && height > 0 {
                state.configure_size = Some((width, height));
            }
            let fullscreen = xdg_toplevel::State::Fullscreen as u32;
            state.fullscreen = states
                .chunks_exact(4)
                .any(|s| s == fullscreen.to_ne_bytes());
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for InputClientState {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.outputs.push((name, output.clone()));
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for InputClientState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { .. } => state.pointer_inside = true,
            wl_pointer::Event::Leave { .. } => state.pointer_inside = false,
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state.pointer_motions.push((surface_x, surface_y)),
            wl_pointer::Event::Axis { .. } => state.axis_events += 1,
            wl_pointer::Event::Button {
                serial,
                button,
                state: pressed,
                ..
            } => {
                state.last_button_serial = Some(serial);
                state.buttons.push((
                    button,
                    pressed == WEnum::Value(wl_pointer::ButtonState::Pressed),
                ));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { serial, id, .. } => {
                if let Some(offer) = id {
                    offer.accept(serial, Some("text/plain".to_string()));
                    let copy = wl_data_device_manager::DndAction::Copy;
                    offer.set_actions(copy, copy);
                }
                state.drag_events.push("enter");
            }
            wl_data_device::Event::Leave => state.drag_events.push("leave"),
            wl_data_device::Event::Drop => state.drag_events.push("drop"),
            _ => {}
        }
    }

    wayland_client::event_created_child!(InputClientState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_source::WlDataSource, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Action { .. } => state.drag_events.push("action"),
            wl_data_source::Event::Cancelled => state.drag_events.push("cancelled"),
            wl_data_source::Event::DndDropPerformed => state.drag_events.push("performed"),
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => state.keyboard_focused = true,
            wl_keyboard::Event::Leave { .. } => state.keyboard_focused = false,
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => state.keys.push((
                key,
                key_state == WEnum::Value(wl_keyboard::KeyState::Pressed),
            )),
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event {
            state.relative_motions.push((dx, dy));
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => state.constraint_events.push("locked"),
            zwp_locked_pointer_v1::Event::Unlocked => state.constraint_events.push("unlocked"),
            _ => {}
        }
    }
}

impl Dispatch<ZwpConfinedPointerV1, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_confined_pointer_v1::Event::Confined => state.constraint_events.push("confined"),
            zwp_confined_pointer_v1::Event::Unconfined => {
                state.constraint_events.push("unconfined");
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureSwipeV1,
        event: zwp_pointer_gesture_swipe_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                state.swipe_begins.push(fingers);
            }
            zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                state.swipe_updates.push((dx, dy));
            }
            zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                state.swipe_ends.push(cancelled != 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => state.text_input_entered = true,
            zwp_text_input_v3::Event::Leave { .. } => state.text_input_entered = false,
            zwp_text_input_v3::Event::CommitString { text: Some(t) } => {
                state.committed_text.push(t);
            }
            zwp_text_input_v3::Event::Done { .. } => state.text_input_done += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => state.im_active = true,
            zwp_input_method_v2::Event::Deactivate => state.im_active = false,
            zwp_input_method_v2::Event::ContentType { purpose, .. } => {
                state.im_content_purpose = Some(u32::from(purpose));
            }
            zwp_input_method_v2::Event::Done => state.im_done += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpInputPopupSurfaceV2,
        event: zwp_input_popup_surface_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            state.ime_popup_cursor_rects.push((x, y, width, height));
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for InputClientState {
    fn event(
        state: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                state.inhibitor_active = Some(true);
            }
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                state.inhibitor_active = Some(false);
            }
            _ => {}
        }
    }
}

delegate_noop!(InputClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(InputClientState: ignore wl_region::WlRegion);
delegate_noop!(InputClientState: ignore ZxdgDecorationManagerV1);
delegate_noop!(InputClientState: ignore ZxdgToplevelDecorationV1);
delegate_noop!(InputClientState: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(InputClientState: ignore wl_data_offer::WlDataOffer);
delegate_noop!(InputClientState: ignore wl_surface::WlSurface);
delegate_noop!(InputClientState: ignore wl_shm::WlShm);
delegate_noop!(InputClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(InputClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(InputClientState: ignore ZwpRelativePointerManagerV1);
delegate_noop!(InputClientState: ignore ZwpPointerConstraintsV1);
delegate_noop!(InputClientState: ignore ZwpTextInputManagerV3);
delegate_noop!(InputClientState: ignore ZwpInputMethodManagerV2);
delegate_noop!(InputClientState: ignore ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(InputClientState: ignore ZwpPointerGesturesV1);
delegate_noop!(InputClientState: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(InputClientState: ignore ZwlrVirtualPointerV1);
delegate_noop!(InputClientState: ignore WpSecurityContextManagerV1);
delegate_noop!(InputClientState: ignore WpSecurityContextV1);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HeadlessCompositor;
    use poise_config::PoiseConfig;
    use poise_config::{GestureBinding, InputAction};
    use poise_input::parse_gesture_spec;
    use poise_wm::WmCommand;

    fn inspect(comp: &HeadlessCompositor) -> serde_json::Value {
        serde_json::from_str(&comp.inspect("input")).expect("inspect json")
    }

    fn test_config() -> PoiseConfig {
        let mut config = PoiseConfig::default();
        config.layout.inner_gap = 0.0;
        config.layout.outer_gap = 0.0;
        config.appearance.border_width = 0.0;
        config.appearance.animate_layout = false;
        config.focus_follows_mouse = poise_config::FocusFollowsMouse::No;
        config
    }

    #[test]
    fn relative_pointer_and_pointer_lock_follow_focus() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut game = InputTestClient::connect(&comp.wayland_socket);
        game.open_toplevel("game");
        game.bind_pointer();
        game.bind_keyboard();
        game.bind_relative_pointer();
        assert!(game.wait_until(|s| s.keyboard_focused));

        // Unconstrained: relative motion moves the cursor and is reported raw.
        let _ = comp.run_command("poise_motion_abs 640 360");
        assert!(game.wait_until(|s| s.pointer_inside));
        let _ = comp.run_command("poise_motion_rel 15 -5");
        assert!(game.wait_until(|s| s.relative_motions.contains(&(15.0, -5.0))));
        let v = inspect(&comp);
        assert_eq!(v["pointer"]["x"].as_f64(), Some(655.0));
        assert!(v["constraint"].is_null());

        // Lock: activated immediately (pointer + keyboard focus), cursor frozen.
        game.lock_pointer();
        assert!(game.wait_until(|s| s.constraint_events == ["locked"]));
        let before = inspect(&comp)["pointer"].clone();
        let _ = comp.run_command("poise_motion_rel 400 300");
        assert!(game.wait_until(|s| s.relative_motions.contains(&(400.0, 300.0))));
        let v = inspect(&comp);
        assert_eq!(v["pointer"], before, "locked pointer must not move");
        assert_eq!(v["constraint"]["kind"], "locked");

        // Focus moves to another window: the lock is released.
        let mut other = InputTestClient::connect(&comp.wayland_socket);
        other.open_toplevel("terminal");
        other.bind_keyboard();
        assert!(other.wait_until(|s| s.keyboard_focused));
        // The terminal now tiles under the cursor, so the game also gets a pointer leave. The
        // lock is already off by then: the leave must not send a second `unlocked`.
        assert!(game.wait_until(|s| s.constraint_events == ["locked", "unlocked"]));
        assert!(inspect(&comp)["constraint"].is_null());

        // Focus returns (click on the game's tile): persistent lock is re-activated. An exact
        // sequence here also catches a late duplicate `unlocked` from the leave.
        let _ = comp.run_command("poise_click 100 360");
        assert!(game.wait_until(|s| s.keyboard_focused));
        let mut seen = Vec::new();
        assert!(game.wait_until(|s| {
            seen = s.constraint_events.clone();
            seen.len() >= 3
        }));
        assert_eq!(seen, ["locked", "unlocked", "locked"]);
    }

    /// Chrome draws an invisible shadow margin around its window and declares the real window with
    /// `set_window_geometry`. The margin must not show, and pointer coordinates must include it.
    #[test]
    fn client_shadow_margin_is_cropped_and_pointer_coordinates_include_it() {
        let mut config = test_config();
        config.appearance.corner_radius = 0.0;
        let comp = HeadlessCompositor::start_with_gles(1280, 720, config, false);
        let mut chrome = InputTestClient::connect(&comp.wayland_socket);
        chrome.open_toplevel("chrome");
        assert!(chrome.wait_until(|s| s.configure_size == Some((1280, 720))));
        chrome.redraw_with_shadow_margin(16);
        chrome.bind_pointer();

        let mut capture = crate::capture::CaptureClient::connect(&comp.wayland_socket);
        let frame = capture.capture_wlr(None).expect("screencopy");
        for (x, y) in [(1, 1), (1278, 1), (1, 718), (1278, 718), (640, 360)] {
            let px = frame.pixel(x, y);
            assert!(
                px[0] > 240 && px[1] > 240 && px[2] > 240,
                "window must reach ({x},{y}), got {px:?}"
            );
        }

        let _ = comp.run_command("poise_motion_abs 100 50");
        assert!(chrome.wait_until(|s| s.pointer_inside));
        let _ = comp.run_command("poise_motion_abs 200 80");
        assert!(
            chrome.wait_until(|s| s.pointer_motions.last() == Some(&(216.0, 96.0))),
            "{:?}",
            chrome.state.pointer_motions
        );
    }

    /// Only a window that can show something behind it costs a blur. Chrome's buffers have an
    /// alpha channel, and the opaque region says that the window inside the margin is solid.
    #[test]
    fn opaque_region_tells_a_solid_window_from_a_translucent_one() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let translucent = || {
            let json = comp.inspect("glass");
            let v: serde_json::Value = serde_json::from_str(&json).expect("inspect json");
            v["surfaces"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["translucent"] == true)
        };
        let mut chrome = InputTestClient::connect(&comp.wayland_socket);
        chrome.open_toplevel("chrome");
        assert!(chrome.wait_until(|s| s.configure_size == Some((1280, 720))));
        chrome.redraw_with_shadow_margin(16);
        assert!(chrome.wait_until(|_| translucent()));
        chrome.set_opaque_region(16, 16, 1280, 720);
        chrome.redraw_with_shadow_margin(16);
        assert!(chrome.wait_until(|_| !translucent()));
    }

    #[test]
    fn confined_pointer_is_clamped_to_surface() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut left = InputTestClient::connect(&comp.wayland_socket);
        left.open_toplevel("left");
        let mut right = InputTestClient::connect(&comp.wayland_socket);
        right.open_toplevel("vm-viewer");
        right.bind_pointer();
        right.bind_keyboard();
        assert!(right.wait_until(|s| s.keyboard_focused));
        let _ = comp.run_command("poise_motion_abs 900 360");
        assert!(right.wait_until(|s| s.pointer_inside));
        right.confine_pointer();
        assert!(right.wait_until(|s| s.constraint_events == ["confined"]));

        // Try to leave towards the left tile: clamped to the right tile's left edge (x = 640).
        let _ = comp.run_command("poise_motion_rel -800 0");
        let v = inspect(&comp);
        assert_eq!(v["constraint"]["kind"], "confined");
        assert_eq!(v["pointer"]["x"].as_f64(), Some(640.0));
        assert!(right.wait_until(|s| s.pointer_inside));
    }

    #[test]
    fn text_input_and_input_method_round_trip() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut ime = InputTestClient::connect(&comp.wayland_socket);
        ime.create_input_method();

        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("gtk-entry");
        app.bind_keyboard();
        assert!(app.wait_until(|s| s.keyboard_focused));
        app.create_text_input();
        assert!(app.wait_until(|s| s.text_input_entered));

        app.enable_text_input();
        assert!(ime.wait_until(|s| s.im_active && s.im_done > 0));
        assert_eq!(
            ime.state.im_content_purpose,
            Some(u32::from(zwp_text_input_v3::ContentPurpose::Email))
        );

        ime.ime_commit_string("héllo 世界");
        assert!(app.wait_until(|s| s.committed_text == ["héllo 世界"]));
        assert!(app.state.text_input_done > 0);
    }

    #[test]
    fn ime_popup_surface_is_composited_positioned_and_cleaned_up() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut ime = InputTestClient::connect(&comp.wayland_socket);
        ime.create_input_method();

        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("gtk-entry");
        app.bind_keyboard();
        assert!(app.wait_until(|s| s.keyboard_focused));
        app.create_text_input();
        assert!(app.wait_until(|s| s.text_input_entered));

        app.enable_text_input();
        assert!(ime.wait_until(|s| s.im_active && s.im_done > 0));
        app.set_text_input_cursor_rect(100, 80, 2, 20);

        // IME creates a 200x120 candidate popup and commits an SHM buffer.
        ime.create_ime_popup(200, 120);

        let v = inspect(&comp);
        assert_eq!(v["ime_popups"], 1, "{v}");
        let rects = v["ime_popup_rects"].as_array().expect("ime_popup_rects");
        assert_eq!(rects.len(), 1, "{v}");
        assert_eq!(rects[0]["visible"], true, "{v}");
        assert_eq!(rects[0]["x"].as_f64(), Some(100.0), "{v}");
        assert_eq!(rects[0]["y"].as_f64(), Some(100.0), "{v}");
        assert_eq!(rects[0]["w"].as_f64(), Some(200.0), "{v}");
        assert_eq!(rects[0]["h"].as_f64(), Some(120.0), "{v}");
        assert_eq!(rects[0]["z_index"].as_i64(), Some(750), "{v}");

        // Move cursor near bottom-right corner: candidate popup flips above cursor and clamps left.
        app.set_text_input_cursor_rect(1180, 660, 2, 20);
        assert!(ime.wait_until(|s| { s.ime_popup_cursor_rects.contains(&(1180, 660, 2, 20)) }));
        let v = inspect(&comp);
        let rects = v["ime_popup_rects"].as_array().expect("ime_popup_rects");
        assert_eq!(rects[0]["visible"], true, "{v}");
        assert_eq!(rects[0]["x"].as_f64(), Some(1080.0), "{v}");
        assert_eq!(rects[0]["y"].as_f64(), Some(540.0), "{v}");

        // Disabling text input dismisses the popup from the scene graph.
        app.disable_text_input();
        assert!(ime.wait_until(|s| !s.im_active));
        let v = inspect(&comp);
        assert_eq!(v["ime_popups"], 0, "{v}");
        assert_eq!(v["ime_popup_rects"].as_array().unwrap().len(), 0, "{v}");

        // Re-enabling text input restores the popup with its buffer intact.
        app.enable_text_input();
        assert!(ime.wait_until(|s| s.im_active));
        let v = inspect(&comp);
        assert_eq!(v["ime_popups"], 1, "{v}");
        assert_eq!(v["ime_popup_rects"][0]["visible"], true, "{v}");

        // Dropping the IME client cleanly removes the scene node and surface bookkeeping.
        drop(ime);
        crate::wait::poll_for(|| (inspect(&comp)["ime_popups"] == 0).then_some(()));
        let v = inspect(&comp);
        assert_eq!(v["ime_popups"], 0, "{v}");
        assert_eq!(v["ime_popup_rects"].as_array().unwrap().len(), 0, "{v}");
    }

    #[test]
    fn shortcuts_inhibitor_passes_bindings_and_escape_toggles() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut vm = InputTestClient::connect(&comp.wayland_socket);
        vm.open_toplevel("vm");
        vm.bind_keyboard();
        assert!(vm.wait_until(|s| s.keyboard_focused));
        vm.inhibit_shortcuts();
        assert!(vm.wait_until(|s| s.inhibitor_active == Some(true)));

        // Super+Return would spawn a terminal; inhibited, the client receives the Return key.
        const KEY_LEFTMETA: u32 = 125;
        const KEY_ENTER: u32 = 28;
        const KEY_ESC: u32 = 1;
        let press = |k: u32, down: bool| {
            let _ = comp.run_command(&format!("poise_key {k} {}", u8::from(down)));
        };
        press(KEY_LEFTMETA, true);
        press(KEY_ENTER, true);
        press(KEY_ENTER, false);
        assert!(vm.wait_until(|s| s.keys.contains(&(KEY_ENTER, true))));

        // Super+Escape is never inhibited: it suspends the inhibitor, Escape is swallowed.
        press(KEY_ESC, true);
        press(KEY_ESC, false);
        press(KEY_LEFTMETA, false);
        assert!(vm.wait_until(|s| s.inhibitor_active == Some(false)));
        assert!(!vm.state.keys.iter().any(|&(k, _)| k == KEY_ESC));
        assert_eq!(inspect(&comp)["shortcuts_inhibitor"]["active"], false);

        // Toggle back on.
        press(KEY_LEFTMETA, true);
        press(KEY_ESC, true);
        press(KEY_ESC, false);
        press(KEY_LEFTMETA, false);
        assert!(vm.wait_until(|s| s.inhibitor_active == Some(true)));
    }

    #[test]
    fn shortcuts_inhibitor_disabled_by_seat_policy() {
        let mut config = test_config();
        config.input.shortcuts_inhibitor = poise_input::ShortcutsInhibitorPolicy::Disable;
        let comp = HeadlessCompositor::start_with_config(1280, 720, config);
        let mut vm = InputTestClient::connect(&comp.wayland_socket);
        vm.open_toplevel("vm");
        vm.bind_keyboard();
        assert!(vm.wait_until(|s| s.keyboard_focused));
        vm.inhibit_shortcuts();
        vm.pump_for(Duration::from_millis(200));
        assert_ne!(vm.state.inhibitor_active, Some(true));
        assert_eq!(inspect(&comp)["shortcuts_inhibitor"]["present"], false);
    }

    #[test]
    fn bound_gestures_reach_compositor_unbound_reach_clients() {
        let mut config = test_config();
        let (kind, fingers, directions) = parse_gesture_spec("swipe:3:left").unwrap();
        config.gesture_bindings.push(GestureBinding {
            kind,
            fingers,
            directions,
            exact: false,
            raw_command: "workspace 2".into(),
            action: InputAction::Wm(WmCommand::FocusWorkspace("2".into())),
        });
        let comp = HeadlessCompositor::start_with_config(1280, 720, config);
        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("browser");
        app.bind_pointer();
        app.bind_swipe_gestures();
        let _ = comp.run_command("poise_motion_abs 640 360");
        assert!(app.wait_until(|s| s.pointer_inside));

        // 2-finger swipe is not bound: the client gets it.
        let _ = comp.run_command("poise_gesture swipe 2 -100 0");
        assert!(app.wait_until(|s| s.swipe_begins == [2]));

        // 3-finger left swipe is bound: compositor switches workspace, client sees nothing.
        let _ = comp.run_command("poise_gesture swipe 3 -100 0");
        let focused = comp
            .get_workspaces()
            .into_iter()
            .find(|w| w.focused)
            .expect("focused workspace");
        assert_eq!(focused.name, "2");
        app.pump_for(Duration::from_millis(100));
        assert_eq!(app.state.swipe_begins, [2]);
    }

    /// Every global a `wp_security_context_v1` (Flatpak) client may see. A global that is not listed
    /// here fails `sandboxed_clients_see_only_allowlisted_globals`: hide it with
    /// `desktop_compat::is_unsandboxed`, or add it here once it is clear that an untrusted app
    /// cannot use it to read, control or imitate anything outside its own windows.
    const SANDBOX_ALLOWED: &[&str] = &[
        // Surfaces, buffers and rendering hints for the client's own windows.
        "wl_compositor",
        "wl_subcompositor",
        "wl_shm",
        "zwp_linux_dmabuf_v1",
        "wp_linux_drm_syncobj_manager_v1",
        "wp_single_pixel_buffer_manager_v1",
        "wp_viewporter",
        "wp_fractional_scale_manager_v1",
        "wp_alpha_modifier_v1",
        "wp_color_manager_v1",
        "wp_content_type_manager_v1",
        "wp_tearing_control_manager_v1",
        "wp_presentation",
        "wlrfx_background_effect_shape_manager_v1",
        // Ordinary windows. Activation is subject to `focus_on_window_activation`.
        "xdg_wm_base",
        "xdg_wm_dialog_v1",
        "zxdg_decoration_manager_v1",
        "xdg_activation_v1",
        // Output layout, read-only.
        "wl_output",
        "zxdg_output_manager_v1",
        // Input and selections, delivered only to the focused client.
        "wl_seat",
        "wl_data_device_manager",
        "zwp_primary_selection_device_manager_v1",
        "wp_cursor_shape_manager_v1",
        "zwp_text_input_manager_v3",
        "zwp_relative_pointer_manager_v1",
        "zwp_pointer_gestures_v1",
        "zwp_tablet_manager_v2",
        // Active only while focused. The user can always leave an inhibitor with the escape chord.
        "zwp_pointer_constraints_v1",
        "zwp_keyboard_shortcuts_inhibit_manager_v1",
        // Media players and messengers: keep the screen on, learn that the user is away.
        "zwp_idle_inhibit_manager_v1",
        "ext_idle_notifier_v1",
    ];

    /// Globals that only host clients may see.
    const SANDBOX_HIDDEN: &[&str] = &[
        // Input injection and interception.
        "zwlr_virtual_pointer_manager_v1",
        "zwp_virtual_keyboard_manager_v1",
        "zwp_input_method_manager_v2",
        // Screen capture. Sandboxed apps go through xdg-desktop-portal, which is a host client.
        "zwlr_screencopy_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
        // Overlays and the lock screen.
        "zwlr_layer_shell_v1",
        "ext_session_lock_manager_v1",
        // Other clients' windows and the clipboard without focus.
        "poise_window_view_manager_v1",
        // Keys without focus. Sandboxed apps go through the portal, which says who they are.
        "poise_global_shortcuts_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "zwlr_foreign_toplevel_manager_v1",
        "zwlr_data_control_manager_v1",
        "ext_data_control_manager_v1",
        // Display control.
        "zwlr_output_manager_v1",
        "zwlr_gamma_control_manager_v1",
        // Nested security contexts.
        "wp_security_context_manager_v1",
    ];

    #[test]
    fn sandboxed_clients_see_only_allowlisted_globals() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut host = InputTestClient::connect(&comp.wayland_socket);
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox_socket = dir.path().join("wayland-sandbox");
        let _guard = host.create_sandbox_listener(&sandbox_socket);
        let mut sandboxed = InputTestClient::connect(&sandbox_socket);
        sandboxed.roundtrip();

        let unexpected = |seen: &[String], allowed: &[&[&str]]| -> Vec<String> {
            seen.iter()
                .filter(|g| !allowed.iter().any(|l| l.contains(&g.as_str())))
                .cloned()
                .collect()
        };
        let leaked = unexpected(&sandboxed.state.advertised, &[SANDBOX_ALLOWED]);
        assert!(
            leaked.is_empty(),
            "globals visible to sandboxed clients but not in SANDBOX_ALLOWED: {leaked:?}"
        );
        let unlisted = unexpected(&host.state.advertised, &[SANDBOX_ALLOWED, SANDBOX_HIDDEN]);
        assert!(
            unlisted.is_empty(),
            "globals in neither SANDBOX_ALLOWED nor SANDBOX_HIDDEN: {unlisted:?}"
        );

        // Host clients, including the desktop portal, keep every privileged global.
        for g in SANDBOX_HIDDEN {
            assert!(
                host.state.advertised.iter().any(|a| a == g),
                "host client should see {g}"
            );
        }
        // The filters hide nothing an ordinary app needs: the allowlisted globals that the host
        // sees (dma-buf and syncobj depend on the GPU) reach the sandbox too.
        for g in &host.state.advertised {
            assert!(
                SANDBOX_HIDDEN.contains(&g.as_str()) || sandboxed.state.advertised.contains(g),
                "sandboxed client should see {g}"
            );
        }
    }

    #[test]
    fn virtual_pointer_moves_seat_pointer() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, test_config());
        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("target");
        app.bind_pointer();
        app.bind_relative_pointer();
        let mut vnc = InputTestClient::connect(&comp.wayland_socket);
        vnc.create_virtual_pointer();
        vnc.virtual_pointer_motion_absolute(320, 180, 1280, 720);
        assert!(app.wait_until(|s| s.pointer_inside));
        assert_eq!(inspect(&comp)["pointer"]["x"].as_f64(), Some(320.0));
        vnc.virtual_pointer_motion(10.0, 20.0);
        assert!(app.wait_until(|s| s.relative_motions.contains(&(10.0, 20.0))));
        let v = inspect(&comp);
        assert_eq!(v["pointer"]["x"].as_f64(), Some(330.0));
        assert_eq!(v["pointer"]["y"].as_f64(), Some(200.0));
    }

    /// A client enforcing a minimum size larger than its tile (e.g. Spotify at 800x600 in a
    /// 640x720 half-screen tile) must render at 1:1 logical pixels clipped to the tile instead of
    /// being squashed horizontally or stretched vertically, and pointer events must line up 1:1.
    #[test]
    fn oversized_surface_is_cropped_one_to_one_not_squashed() {
        let mut config = test_config();
        config.appearance.corner_radius = 0.0;
        let comp = HeadlessCompositor::start_with_gles(1280, 720, config, false);

        let mut spotify = InputTestClient::connect(&comp.wayland_socket);
        spotify.open_toplevel("spotify");
        let mut other = InputTestClient::connect(&comp.wayland_socket);
        other.open_toplevel("other");
        assert!(spotify.wait_until(|s| s.configure_size == Some((640, 720))));

        // Client ignores the 640x720 configure and commits 800x600 (wider than the 640px tile,
        // shorter than its 720px height): red fill, green vertical band at x=300..320, blue past
        // x=640 (must be clipped out, never squashed into the tile).
        spotify.commit_custom_buffer(800, 600, |x, _y| {
            if (300..320).contains(&x) {
                [0, 255, 0, 255] // BGRA green
            } else if x >= 640 {
                [255, 0, 0, 255] // BGRA blue
            } else {
                [0, 0, 255, 255] // BGRA red
            }
        });
        spotify.bind_pointer();

        let mut capture = crate::capture::CaptureClient::connect(&comp.wayland_socket);
        let frame = capture.capture_wlr(None).expect("screencopy");

        // Green band stays at x=305 (if squashed by 640/800=0.8 it would have landed at x=240..256).
        let stripe = frame.pixel(305, 100);
        assert!(
            stripe[1] > 230 && stripe[0] < 30 && stripe[2] < 30,
            "marker at x=305 must stay 1:1 green, got {stripe:?}"
        );
        let before_stripe = frame.pixel(245, 100);
        assert!(
            before_stripe[0] > 230 && before_stripe[1] < 30,
            "x=245 must stay red (not squashed stripe), got {before_stripe:?}"
        );
        // Right edge of the 640px tile is still red (blue x>=640 is clipped out).
        let right_edge = frame.pixel(635, 100);
        assert!(
            right_edge[0] > 230 && right_edge[2] < 30,
            "x=635 must stay red (blue overflow clipped), got {right_edge:?}"
        );
        // Below the 600px buffer height (y=660) must not be stretched red/green.
        let below = frame.pixel(305, 660);
        assert!(
            below[0] < 80 && below[1] < 80,
            "y=660 below 600px buffer must not be stretched, got {below:?}"
        );

        // Pointer coordinates match the 1:1 rendered surface.
        let _ = comp.run_command("poise_motion_abs 100 50");
        assert!(spotify.wait_until(|s| s.pointer_inside));
        let _ = comp.run_command("poise_motion_abs 305 100");
        assert!(
            spotify.wait_until(|s| s.pointer_motions.last() == Some(&(305.0, 100.0))),
            "{:?}",
            spotify.state.pointer_motions
        );
    }

    /// Toplevels are configured with their inner content size (inset by the border), and expand to
    /// the full output when fullscreen removes the border.
    #[test]
    fn bordered_window_is_configured_with_content_size_and_full_size_on_fullscreen() {
        let mut config = test_config();
        config.appearance.border_width = 4.0;
        let comp = HeadlessCompositor::start_with_config(1280, 720, config);
        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("app");
        assert!(
            app.wait_until(|s| s.configure_size == Some((1272, 712))),
            "expected border-inset configure (1272, 712), got {:?}",
            app.state.configure_size
        );

        assert!(app.request(|t| t.set_fullscreen(None)) > 0);
        assert!(
            app.wait_until(|s| s.fullscreen && s.configure_size == Some((1280, 720))),
            "expected full output on fullscreen, got {:?}",
            app.state.configure_size
        );

        assert!(app.request(|t| t.unset_fullscreen()) > 0);
        assert!(
            app.wait_until(|s| !s.fullscreen && s.configure_size == Some((1272, 712))),
            "expected border-inset size after exiting fullscreen, got {:?}",
            app.state.configure_size
        );
    }
}
