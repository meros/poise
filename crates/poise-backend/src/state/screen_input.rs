//! What touchscreens and pens share: which screen a device belongs to, what is under a point, and
//! where the mouse pointer is meanwhile. Fingers are in `touch.rs`, pens in `pen.rs`.
//!
//! Nothing here has a timer: it all runs on an event of the device.

use std::collections::HashMap;
use std::time::Duration;

use poise_input::Modifiers;
use poise_math::{Point, Rect};
use poise_shell::input_settings::DeviceArea;
use poise_types::{OutputId, OutputTransform};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::protocol::wl_touch::WlTouch;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Point as SmithayPoint, Size};
use tracing::{info, warn};

use super::PoiseState;
use super::pen::Pen;
use super::touch::Finger;

pub(super) const BTN_LEFT: u32 = 0x110;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenInputKind {
    Touch,
    Pen,
}

/// A touchscreen, or a tablet or screen that pens work on.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenDevice {
    pub kind: ScreenInputKind,
    pub name: String,
    pub vendor: u32,
    pub product: u32,
    /// Part of the computer, not plugged in.
    pub builtin: bool,
    /// Its width and height in millimetres, when it tells.
    pub size_mm: Option<(f64, f64)>,
}

impl ScreenDevice {
    /// Sway's identifier, as `input` settings name the device.
    #[must_use]
    pub fn identifier(&self) -> String {
        poise_shell::input_settings::device_identifier(self.vendor, self.product, &self.name)
    }

    /// Whether the device at `sys_path` (in `/sys/devices`) is part of the computer. Sway tells
    /// them apart the same way.
    #[must_use]
    pub fn is_builtin(sys_path: &std::path::Path) -> bool {
        !sys_path.to_string_lossy().contains("/usb")
    }

    /// The `type:` of sway's `input` selectors.
    const fn input_type(&self) -> &'static str {
        match self.kind {
            ScreenInputKind::Touch => "touch",
            ScreenInputKind::Pen => "tablet_tool",
        }
    }
}

struct Known {
    id: u32,
    device: ScreenDevice,
    identifier: String,
    /// The mapping without a screen that the log has: what was looked for, and among what.
    logged: Option<String>,
}

#[derive(Default)]
pub struct ScreenInput {
    devices: Vec<Known>,
    next_id: u32,
    pub(super) fingers: Vec<Finger>,
    /// Every `wl_touch`, and whether it has events without a `frame` after them.
    pub(super) touches: Vec<(WlTouch, bool)>,
    pub(super) pens: Vec<Pen>,
    /// How many `zwp_tablet_seat_v2` each client has.
    pub(super) tablet_seats: HashMap<ClientId, u32>,
    /// No client has the mouse pointer, whatever is under it: a finger or a pen was used last.
    pub(crate) pointer_away: bool,
    /// The cursor's image while a touch or `hide_cursor` hides the cursor.
    pub(super) hidden_cursor: Option<CursorImageStatus>,
    /// When the mouse was last used ([`PoiseState::now_ms`]), for `hide_cursor <ms>`.
    pointer_used_ms: u64,
    /// The pointer events being sent now come from a finger.
    pub(super) finger_drives: bool,
    /// Take the `poise_test_*` commands that act as a touchscreen or a pen. Only the test harness
    /// sets this: an installed Poise has no way to.
    pub(crate) test_commands: bool,
}

/// Where on the screens a device points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Place {
    At(Point),
    /// On a screen that is powered off.
    Dark,
    /// Its screen is not there.
    Nowhere,
}

/// How places on the screen become places on a surface, from the moment a finger or a pen's tip
/// went down on it: also outside the surface, and after the surface went.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Hold {
    at: Point,
    local: Point,
    /// How `local` moves for one pixel to the right, and for one down.
    right: Point,
    down: Point,
}

impl Hold {
    fn plain(at: Point, local: Point) -> Self {
        Self {
            at,
            local,
            right: Point::new(1.0, 0.0),
            down: Point::new(0.0, 1.0),
        }
    }

    /// The place on the surface where it began.
    pub(super) const fn start(&self) -> Point {
        self.local
    }

    pub(super) fn local(&self, at: Point) -> Point {
        let (dx, dy) = (at.x - self.at.x, at.y - self.at.y);
        Point::new(
            self.local.x + dx * self.right.x + dy * self.down.x,
            self.local.y + dx * self.right.y + dy * self.down.y,
        )
    }
}

/// `(x, y)` on the device, each from 0 to 1, as a place in `rect`, the output's part of the
/// layout. The device is fixed to the panel, so it turns with it.
fn on_output(x: f64, y: f64, transform: OutputTransform, rect: Rect) -> Point {
    let turned = crate::outputs::to_smithay_transform(transform).transform_point_in(
        SmithayPoint::<f64, Logical>::from((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))),
        &Size::from((1.0, 1.0)),
    );
    // The far edge belongs to the next output.
    let along = |from: f32, len: f32, part: f64| {
        (from + (f64::from(len) * part) as f32).min(from + (len - 1.0 / 64.0).max(0.0))
    };
    Point::new(
        along(rect.x, rect.w, turned.x),
        along(rect.y, rect.h, turned.y),
    )
}

/// `(x, y)`, each from 0 to 1 on the device, as a place in the part of it that is used. What is
/// outside is at the edge. Millimetres are left alone on a device that does not tell its size.
fn within(area: &DeviceArea, size_mm: Option<(f64, f64)>, x: f64, y: f64) -> (f64, f64) {
    let (w, h) = match (area.mm, size_mm) {
        (false, _) => (1.0, 1.0),
        (true, Some((w, h))) if w > 0.0 && h > 0.0 => (w, h),
        (true, _) => return (x, y),
    };
    let along = |at: f64, from: f64, to: f64| ((at - from) / (to - from)).clamp(0.0, 1.0);
    (
        along(x * w, area.from.0, area.to.0),
        along(y * h, area.from.1, area.to.1),
    )
}

fn is_builtin_panel(name: &str) -> bool {
    ["eDP-", "LVDS-", "DSI-"]
        .iter()
        .any(|p| name.starts_with(p))
}

impl PoiseState {
    /// A touchscreen or pen device is there. The number names it in events. A device that comes
    /// back gets its old number.
    pub fn screen_device_added(&mut self, device: ScreenDevice) -> u32 {
        let identifier = device.identifier();
        if let Some(known) = self
            .screen_input
            .devices
            .iter()
            .find(|d| d.identifier == identifier && d.device.kind == device.kind)
        {
            return known.id;
        }
        let id = self.screen_input.next_id;
        self.screen_input.next_id += 1;
        info!(device = %identifier, kind = ?device.kind, "touchscreen or pen added");
        match device.kind {
            ScreenInputKind::Touch => self.expect_touchscreen(),
            ScreenInputKind::Pen => self.announce_tablet(&device),
        }
        self.screen_input.devices.push(Known {
            id,
            device,
            identifier,
            logged: None,
        });
        id
    }

    pub fn screen_device_removed(&mut self, id: u32) {
        self.let_go_of_device(Some(id));
        self.screen_input.pens.retain(|p| p.device != id);
        self.screen_input.devices.retain(|d| d.id != id);
        // The seat keeps the touch capability, as the apps keep the tablets: GTK 4 (4.24.1) crashes
        // when it goes while a touch event is still queued, and a console switch, sleep or an
        // unplugged screen takes the device away while a finger may be down.
    }

    /// Apps may use touch from the start: the last Poise had a touchscreen.
    pub(crate) fn expect_touchscreen(&mut self) {
        if self.seat.get_touch().is_none() {
            // For the capability only: `touch.rs` sends the events.
            self.seat.add_touch();
        }
    }

    pub(super) fn screen_device(&self, id: u32) -> Option<&ScreenDevice> {
        let known = self.screen_input.devices.iter().find(|d| d.id == id)?;
        Some(&known.device)
    }

    pub(super) fn screen_device_named(&self, kind: ScreenInputKind, name: &str) -> Option<u32> {
        let mut all = self.screen_input.devices.iter();
        all.find(|d| d.device.kind == kind && d.identifier == name)
            .map(|d| d.id)
    }

    /// End everything fingers and pens hold: the session locks, goes away, or comes back.
    pub(crate) fn let_go_of_screen_input(&mut self) {
        self.let_go_of_device(None);
    }

    fn let_go_of_device(&mut self, device: Option<u32>) {
        let time = self.now_ms() as u32;
        self.cancel_fingers(device, time);
        for i in 0..self.screen_input.pens.len() {
            if device.is_none_or(|d| d == self.screen_input.pens[i].device) {
                self.pen_leaves(i, time);
            }
        }
    }

    /// The place of `(x, y)` on a device, each from 0 to 1. The settings are looked at each time,
    /// so a replugged screen, a moved one or a reload need nothing more.
    pub(super) fn place_of(&mut self, id: u32, x: f64, y: f64) -> Place {
        let Some(i) = self.screen_input.devices.iter().position(|d| d.id == id) else {
            return Place::Nowhere;
        };
        let known = &self.screen_input.devices[i];
        let set = self
            .input_protocols
            .applied_input
            .places_of(&known.identifier, known.device.input_type());
        let (x, y) = match &set.map_from_region {
            Some(area) => within(area, known.device.size_mm, x, y),
            None => (x, y),
        };
        if let Some([left, top, w, h]) = set.map_to_region {
            let region = Rect::new(left as f32, top as f32, w as f32, h as f32);
            return self.place_in_layout(on_output(x, y, OutputTransform::Normal, region));
        }
        // As sway: a built-in device without a setting belongs to the built-in panel.
        let panel = || {
            let mut panels = self
                .output_mgmt
                .heads
                .keys()
                .filter(|n| is_builtin_panel(n));
            let first = panels.next()?;
            (known.device.builtin && panels.next().is_none()).then_some(first.as_str())
        };
        let wanted = set
            .map_to_output
            .as_deref()
            .or_else(panel)
            .filter(|w| *w != "*");
        let Some(wanted) = wanted else {
            let Some(all) = self.total_output_bounds() else {
                return Place::Nowhere;
            };
            return self.place_in_layout(on_output(x, y, OutputTransform::Normal, all));
        };
        let found = self.output_mgmt.heads.values().find_map(|head| {
            (head.name == wanted || head.identifier() == wanted).then_some(head.output_id?)
        });
        if let Some((output, rect)) = found.and_then(|o| Some((o, self.output_rect_for(o)?))) {
            self.screen_input.devices[i].logged = None;
            return self.place_on(output, rect, x, y);
        }
        self.log_missing_output(i, wanted.to_string());
        Place::Nowhere
    }

    fn place_in_layout(&self, at: Point) -> Place {
        match self.output_at(at) {
            Some(output) if self.output_off(output) => Place::Dark,
            Some(_) => Place::At(at),
            None => Place::Nowhere,
        }
    }

    fn place_on(&self, output: OutputId, rect: Rect, x: f64, y: f64) -> Place {
        if self.output_off(output) {
            return Place::Dark;
        }
        let transform = self
            .outputs
            .get(&output)
            .map_or(OutputTransform::Normal, |o| o.info.transform);
        Place::At(on_output(x, y, transform, rect))
    }

    /// Say once per change that a device does nothing because its screen is not there: a typing
    /// error in the config would look like a dead touchscreen.
    fn log_missing_output(&mut self, device: usize, wanted: String) {
        let mut there: Vec<String> = self
            .output_mgmt
            .heads
            .values()
            .map(|head| {
                let off = if head.output_id.is_none() {
                    ", disabled"
                } else {
                    ""
                };
                format!("{} (\"{}\"{off})", head.name, head.identifier())
            })
            .collect();
        there.sort_unstable();
        let there = there.join(", ");
        let known = &mut self.screen_input.devices[device];
        let line = format!("{wanted}|{there}");
        if known.logged.as_ref() == Some(&line) {
            return;
        }
        known.logged = Some(line);
        warn!(
            device = %known.identifier,
            map_to_output = %wanted,
            outputs = %there,
            "input of this device is dropped: the output it belongs to is not there or is disabled"
        );
    }

    /// The surface at `at` that gets touch or pen events, and how to follow it. `None` where the
    /// pointer decides: the shell's own parts, and overlays such as the overview.
    pub(super) fn surface_under(&mut self, at: Point) -> Option<(WlSurface, Hold)> {
        if self.is_session_locked() {
            let (surface, origin) = self.lock_surface_focus_at(at)?;
            let local = Point::new(at.x - origin.x as f32, at.y - origin.y as f32);
            return surface
                .is_alive()
                .then(|| (surface, Hold::plain(at, local)));
        }
        let drawn = self.shell_drawn();
        if drawn.overlay {
            return None;
        }
        if self.scene.has_active_animations() || drawn.animating || drawn.settling {
            self.sync_scene(0.0);
        }
        let hit = poise_input::hit_test(&self.scene, at)?;
        let surface = self.clients.surfaces.object(hit.surface_id)?.clone();
        if !surface.is_alive() {
            return None;
        }
        // A scaled window's surface does not move pixel by pixel: look one to the side.
        let step = |dx: f32, dy: f32| {
            let there = poise_input::hit_test(&self.scene, Point::new(at.x + dx, at.y + dy))?;
            let sign = dx + dy;
            (there.node_id == hit.node_id).then(|| {
                Point::new(
                    (there.local_pos.x - hit.local_pos.x) * sign,
                    (there.local_pos.y - hit.local_pos.y) * sign,
                )
            })
        };
        let plain = Hold::plain(at, hit.local_pos);
        let hold = Hold {
            right: step(1.0, 0.0)
                .or_else(|| step(-1.0, 0.0))
                .unwrap_or(plain.right),
            down: step(0.0, 1.0)
                .or_else(|| step(0.0, -1.0))
                .unwrap_or(plain.down),
            ..plain
        };
        Some((surface, hold))
    }

    /// Do for a finger or a pen's tip on a client's surface what a click there does: menus
    /// outside it close, its window or panel gets the focus. `true` when the shell took the press:
    /// then it goes on as the left button, with the pointer at `at`.
    pub(super) fn press_at(&mut self, at: Point, modifiers: Modifiers, time: u32) -> bool {
        let pointer = std::mem::replace(&mut self.pointer_pos, at);
        let held_modifiers = std::mem::replace(&mut self.current_modifiers, modifiers);
        self.dismiss_popups_on_outside_press();
        self.ping_window_under_pointer();
        let handled = self
            .deliver_pointer_button(BTN_LEFT, true, time)
            .is_handled();
        let taken = handled || self.shell_pointer_capture;
        if taken {
            self.buttons_down.insert(BTN_LEFT);
        } else {
            self.layer_focus_on_press();
            let _ = self.deliver_pointer_button(BTN_LEFT, false, time);
            self.pointer_pos = pointer;
        }
        self.current_modifiers = held_modifiers;
        taken
    }

    /// A finger or a pen's tip is down on a client's surface, and no button is.
    pub(super) fn pressed_without_button(&self) -> bool {
        self.buttons_down.is_empty()
            && (self.screen_input.fingers.iter().any(Finger::on_client)
                || self.screen_input.pens.iter().any(Pen::tip_on_client))
    }

    // The mouse pointer.

    /// Take the pointer from the client that has it, until the mouse is used again. Not while a
    /// button is down or something is dragged.
    fn send_pointer_away(&mut self) -> bool {
        let Some(pointer) = self.seat.get_pointer() else {
            return false;
        };
        if pointer.is_grabbed() || self.shell_pointer_capture || !self.buttons_down.is_empty() {
            return false;
        }
        if pointer.current_focus().is_some() {
            self.send_pointer_focus(&pointer, None);
            self.forget_pointer_target();
            self.refresh_pointer_constraint();
        }
        self.screen_input.pointer_away = true;
        true
    }

    /// A touch hides the cursor, as in sway.
    pub(super) fn hide_pointer(&mut self) {
        if self.send_pointer_away() {
            self.hide_cursor();
        }
    }

    fn hide_cursor(&mut self) {
        if self.screen_input.hidden_cursor.is_none() {
            let image = std::mem::replace(&mut self.cursor_status, CursorImageStatus::Hidden);
            self.screen_input.hidden_cursor = Some(image);
            self.cursor_dirty = true;
        }
    }

    /// `hide_cursor`: the pointer is not used now. As in sway, the app under it hears that it left.
    /// Not when an app holds the pointer (a game that is played with keys and mouse would lose it),
    /// nor while a button is down or something is dragged: then only its picture goes.
    fn hide_unused_pointer(&mut self) {
        if self.screen_input.hidden_cursor.is_some() {
            return;
        }
        if self.active_pointer_constraint().is_none() {
            self.send_pointer_away();
        }
        self.hide_cursor();
    }

    /// A key went down: `hide_cursor when-typing`. Any key, as in sway: a modifier and a shortcut
    /// too.
    pub(crate) fn hide_pointer_for_key(&mut self) {
        if self
            .input_protocols
            .applied_input
            .hide_cursor
            .typing_hides()
            && !self.input_held
        {
            self.hide_unused_pointer();
        }
    }

    /// How long until `hide_cursor <ms>` hides the pointer, if it will. Not while a button is
    /// down, as in sway.
    #[must_use]
    pub fn next_pointer_hide(&self) -> Option<Duration> {
        let after = self
            .input_protocols
            .applied_input
            .hide_cursor
            .timeout_ms()?;
        if self.screen_input.hidden_cursor.is_some() || !self.buttons_down.is_empty() {
            return None;
        }
        let due = self.screen_input.pointer_used_ms + after;
        Some(Duration::from_millis(due.saturating_sub(self.now_ms())))
    }

    /// Hide the pointer if its time is over.
    pub fn tick_pointer_hide(&mut self) {
        if self.next_pointer_hide() == Some(Duration::ZERO) {
            self.hide_unused_pointer();
        }
    }

    /// The time of `hide_cursor <ms>` starts now.
    pub(crate) fn restart_pointer_hide(&mut self) {
        self.screen_input.pointer_used_ms = self.now_ms();
    }

    /// The cursor shows where a pen over a client is.
    pub(super) fn pen_takes_pointer(&mut self) {
        self.restart_pointer_hide();
        self.send_pointer_away();
        self.show_cursor();
    }

    fn show_cursor(&mut self) {
        if let Some(image) = self.screen_input.hidden_cursor.take() {
            self.cursor_status = image;
            self.cursor_dirty = true;
        }
    }

    /// The mouse is used (or something that acts as one). `refocus`: no motion follows that gives
    /// the pointer to what is under it.
    pub(crate) fn pointer_is_back(&mut self, refocus: bool) {
        if self.screen_input.finger_drives {
            return;
        }
        self.restart_pointer_hide();
        self.show_cursor();
        if !std::mem::take(&mut self.screen_input.pointer_away) || !refocus {
            return;
        }
        if self.is_session_locked() {
            self.move_pointer_to_lock_surface();
        } else {
            self.refocus_pointer();
        }
    }

    /// The cursor's image from now on; one that is hidden stays hidden.
    pub(crate) fn set_cursor_image(&mut self, image: CursorImageStatus) {
        match &mut self.screen_input.hidden_cursor {
            Some(hidden) => *hidden = image,
            None => self.cursor_status = image,
        }
        self.cursor_dirty = true;
    }

    /// How the pointer looks, or will when it is shown again.
    pub(super) fn cursor_image_in_use(&self) -> &CursorImageStatus {
        (self.screen_input.hidden_cursor.as_ref()).unwrap_or(&self.cursor_status)
    }

    /// A cursor surface is gone.
    pub(super) fn forget_hidden_cursor(
        &mut self,
        key: &smithay::reexports::wayland_server::backend::ObjectId,
    ) {
        if matches!(&self.screen_input.hidden_cursor, Some(CursorImageStatus::Surface(s)) if s.id() == *key)
        {
            self.screen_input.hidden_cursor = Some(CursorImageStatus::default_named());
        }
    }

    // Tests.

    /// Act as a touchscreen or a pen, for the test harness only (`ScreenInput::test_commands`):
    /// - `poise_test_screen_device add|remove touch|pen <vendor:product:name> [builtin]`
    /// - `poise_test_device add|remove <sway's type> <vendor:product:name>`
    /// - `poise_test_device_key <vendor:product:name> <evdev code> <0|1>`
    /// - `poise_test_device_button <vendor:product:name> <evdev code> <0|1>`
    /// - `poise_test_device_scroll <vendor:product:name> <pixels>`: by a touchpad's fingers
    /// - `poise_test_touch <device> down|motion <slot> <x> <y>`, `up|cancel <slot>`, `frame`
    /// - `poise_test_pen <device> <pen|eraser|mouse> in|move|down|up|out <x> <y> [<pressure>
    ///   <tilt x> <tilt y>]`, or `press|release <x> <y> <button>`
    ///
    /// Places go from 0 to 1.
    pub(crate) fn screen_input_test_command(&mut self, cmd: &str) -> Option<bool> {
        let words: Vec<&str> = cmd.split_whitespace().collect();
        let time = self.now_ms() as u32;
        match *words.first()? {
            "poise_test_screen_device" => Some(self.test_screen_device(&words[1..]).is_some()),
            "poise_test_device" => Some(self.test_device(&words[1..]).is_some()),
            "poise_test_device_key" => Some(self.test_device_key(&words[1..], time).is_some()),
            "poise_test_device_button" => {
                Some(self.test_device_button(&words[1..], time).is_some())
            }
            "poise_test_device_scroll" => {
                Some(self.test_device_scroll(&words[1..], time).is_some())
            }
            "poise_test_touch" => Some(self.test_touch(&words[1..], time).is_some()),
            "poise_test_pen" => Some(self.test_pen(&words[1..], time).is_some()),
            _ => None,
        }
    }

    fn test_device(&mut self, words: &[&str]) -> Option<()> {
        let [what, ty, identifier] = words else {
            return None;
        };
        if *what == "remove" {
            let id = self.input_devices.named(identifier)?;
            self.input_device_removed(id);
            return Some(());
        }
        let types = poise_shell::input_settings::INPUT_TYPES;
        let ty = types.into_iter().find(|t| t == ty)?;
        let mut parts = identifier.splitn(3, ':');
        self.input_device_added(crate::input_devices::NewDevice {
            vendor: parts.next()?.parse().ok()?,
            product: parts.next()?.parse().ok()?,
            name: parts.next()?.to_owned(),
            types: vec![ty],
            hardware: false,
        });
        Some(())
    }

    fn test_device_key(&mut self, words: &[&str], time: u32) -> Option<()> {
        use smithay::backend::input::KeyState;
        let [identifier, code, down] = words else {
            return None;
        };
        let id = self.input_devices.named(identifier)?;
        let code: u32 = code.parse().ok()?;
        let state = if *down == "1" {
            self.typed_on(id);
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        self.forward_key((code + 8).into(), state, time);
        Some(())
    }

    fn test_device_button(&mut self, words: &[&str], time: u32) -> Option<()> {
        let [identifier, button, down] = words else {
            return None;
        };
        self.input_devices.named(identifier)?;
        self.physical_button(button.parse().ok()?, *down == "1", time);
        Some(())
    }

    fn test_device_scroll(&mut self, words: &[&str], time: u32) -> Option<()> {
        use smithay::backend::input::{Axis, AxisSource};
        let [identifier, pixels] = words else {
            return None;
        };
        let id = self.input_devices.named(identifier)?;
        let mut axis = crate::input_devices::Scroll::new(time, AxisSource::Finger);
        axis.add(Axis::Vertical, Some(pixels.parse().ok()?), None);
        self.scroll_by(id, axis);
        Some(())
    }

    fn test_screen_device(&mut self, words: &[&str]) -> Option<()> {
        let [what, kind, id, rest @ ..] = words else {
            return None;
        };
        let kind = match *kind {
            "touch" => ScreenInputKind::Touch,
            "pen" => ScreenInputKind::Pen,
            _ => return None,
        };
        if *what == "remove" {
            let id = self.screen_device_named(kind, id)?;
            self.screen_device_removed(id);
            return Some(());
        }
        let mut parts = id.splitn(3, ':');
        self.screen_device_added(ScreenDevice {
            kind,
            vendor: parts.next()?.parse().ok()?,
            product: parts.next()?.parse().ok()?,
            name: parts.next()?.to_string(),
            builtin: rest.contains(&"builtin"),
            size_mm: Some((200.0, 100.0)),
        });
        Some(())
    }
}

/// Whether `client` is the one `resource` belongs to.
pub(super) fn is_client(resource: &impl Resource, client: &ClientId) -> bool {
    resource.client().map(|c: Client| c.id()).as_ref() == Some(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_turns_with_the_output() {
        let rect = Rect::new(100.0, 50.0, 1000.0, 500.0);
        let at = |t| {
            let p = on_output(0.25, 0.1, t, rect);
            ((p.x - rect.x) / rect.w, (p.y - rect.y) / rect.h)
        };
        // wlroots' `apply_output_transform`, which sway maps devices with.
        for (transform, want) in [
            (OutputTransform::Normal, (0.25, 0.1)),
            (OutputTransform::Rotate90, (0.9, 0.25)),
            (OutputTransform::Rotate180, (0.75, 0.9)),
            (OutputTransform::Rotate270, (0.1, 0.75)),
            (OutputTransform::Flipped, (0.75, 0.1)),
            // The way back from what the card shows: mirrored first, then turned (`turn_bits`).
            (OutputTransform::Flipped90, (0.1, 0.25)),
            (OutputTransform::Flipped180, (0.25, 0.9)),
            (OutputTransform::Flipped270, (0.9, 0.75)),
        ] {
            let got = at(transform);
            assert!(
                (got.0 - want.0).abs() < 1e-3 && (got.1 - want.1).abs() < 1e-3,
                "{transform:?}: {got:?}, not {want:?}"
            );
        }
    }

    #[test]
    fn the_far_corner_is_still_on_the_output() {
        let rect = Rect::new(0.0, 0.0, 800.0, 600.0);
        assert!(rect.contains(on_output(1.0, 1.0, OutputTransform::Normal, rect)));
        assert!(rect.contains(on_output(1.0, 1.0, OutputTransform::Rotate90, rect)));
    }

    #[test]
    fn a_hold_follows_the_scale_of_the_surface() {
        let hold = Hold {
            right: Point::new(2.0, 0.0),
            down: Point::new(0.0, 0.5),
            ..Hold::plain(Point::new(10.0, 10.0), Point::new(3.0, 4.0))
        };
        assert_eq!(hold.local(Point::new(15.0, 0.0)), Point::new(13.0, -1.0));
    }

    #[test]
    fn a_device_on_usb_is_not_builtin() {
        let builtin = |path: &str| ScreenDevice::is_builtin(path.as_ref());
        assert!(builtin(
            "/sys/devices/pci0000:00/0000:00:10.0/0018:056A:53E1.0001/input/input6/event6"
        ));
        assert!(!builtin(
            "/sys/devices/pci0000:00/0000:00:14.0/usb3/3-1/3-1:1.0/0003:0001:0002.0004/input/input20/event20"
        ));
    }

    #[test]
    fn identifiers_are_sways() {
        let identifier = |vendor, product, name: &str| {
            let name = name.into();
            ScreenDevice {
                kind: ScreenInputKind::Touch,
                name,
                vendor,
                product,
                builtin: true,
                size_mm: None,
            }
            .identifier()
        };
        // Devices of real sway configs.
        for (vendor, product, name, want) in [
            (1, 2, " Some Touch\u{7}Panel ", "1:2:Some_Touch_Panel"),
            (
                1386,
                21473,
                "Wacom quicki2c-hid 056A:53E1 Finger",
                "1386:21473:Wacom_quicki2c-hid_056A:53E1_Finger",
            ),
            (
                9589,
                29696,
                "Weida Hi-Tech CoolTouch® System",
                "9589:29696:Weida_Hi-Tech_CoolTouch___System",
            ),
        ] {
            assert_eq!(identifier(vendor, product, name), want);
        }
    }
}
