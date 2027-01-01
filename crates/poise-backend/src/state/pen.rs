//! Pens (`zwp_tablet_v2`).
//!
//! The cursor follows the pen. Over a surface whose app knows pens the app gets the pen's own
//! events and no pointer events. Anywhere else the pen is a mouse: its tip is the left button,
//! its side buttons the right one, as in sway. What the tip went down on keeps the pen until the
//! tip comes up.
//!
//! Smithay never sends `zwp_tablet_v2.removed`, so a tablet that is unplugged stays announced and
//! is used again when it comes back.

use poise_math::Point;
use poise_types::input::{self, Device, PenAction, PenAxes, PenKind, PenTool};
use smithay::backend::input::{
    ButtonState, TabletToolCapabilities, TabletToolDescriptor, TabletToolType,
};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_protocols::wp::tablet::zv2::server::{
    zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::ZwpTabletToolV2,
    zwp_tablet_v2::ZwpTabletV2,
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch,
    delegate_global_dispatch,
};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::tablet_manager::{
    TabletDescriptor, TabletHandle, TabletManagerState, TabletSeatHandler, TabletSeatTrait,
    TabletSeatUserData, TabletToolHandle, TabletToolUserData, TabletUserData,
};

use super::PoiseState;
use super::screen_input::{BTN_LEFT, Hold, Place};

const BTN_RIGHT: u32 = 0x111;

pub(super) struct Pen {
    pub(super) device: u32,
    tool: PenTool,
    handle: TabletToolHandle,
    tablet: TabletHandle,
    /// The surface that gets the pen's events.
    over: Option<WlSurface>,
    /// The tip is down on that surface.
    hold: Option<(WlSurface, Hold)>,
    /// The tip is down as the pointer's left button.
    tip_is_button: bool,
    /// Side buttons whose press the app got.
    buttons: Vec<u32>,
    /// How many side buttons are down as the pointer's right button.
    pointer_buttons: u32,
}

impl Pen {
    pub(super) const fn tip_on_client(&self) -> bool {
        self.hold.is_some()
    }

    const fn is_pointer(&self) -> bool {
        self.tip_is_button || self.pointer_buttons > 0
    }
}

/// As Smithay announces it.
fn tool_descriptor(tool: &PenTool) -> TabletToolDescriptor {
    let mut can = TabletToolCapabilities::empty();
    can.set(TabletToolCapabilities::PRESSURE, tool.pressure);
    can.set(TabletToolCapabilities::DISTANCE, tool.distance);
    can.set(TabletToolCapabilities::TILT, tool.tilt);
    can.set(TabletToolCapabilities::ROTATION, tool.rotation);
    can.set(TabletToolCapabilities::SLIDER, tool.slider);
    can.set(TabletToolCapabilities::WHEEL, tool.wheel);
    TabletToolDescriptor {
        tool_type: match tool.kind {
            PenKind::Pen => TabletToolType::Pen,
            PenKind::Eraser => TabletToolType::Eraser,
            PenKind::Brush => TabletToolType::Brush,
            PenKind::Pencil => TabletToolType::Pencil,
            PenKind::Airbrush => TabletToolType::Airbrush,
            PenKind::Mouse => TabletToolType::Mouse,
            PenKind::Lens => TabletToolType::Lens,
            PenKind::Totem => TabletToolType::Totem,
            PenKind::Unknown => TabletToolType::Unknown,
        },
        hardware_serial: tool.serial,
        hardware_id_wacom: tool.wacom_id,
        capabilities: can,
    }
}

fn tablet_descriptor(device: &Device) -> TabletDescriptor {
    TabletDescriptor {
        name: device.name.clone(),
        // The protocol has the vendor first; Smithay sends the two as they come.
        usb_id: Some((device.vendor, device.product)),
        syspath: None,
    }
}

impl PoiseState {
    pub(super) fn announce_tablet(&mut self, device: &Device) {
        self.seat
            .tablet_seat()
            .add_tablet::<Self>(&self.display_handle, &tablet_descriptor(device));
    }

    fn takes_pens(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|c| self.screen_input.tablet_seats.contains_key(&c.id()))
    }

    fn known_pen(&mut self, device: u32, tool: &PenTool) -> Option<usize> {
        let mut pens = self.screen_input.pens.iter();
        let known = pens.position(|p| p.device == device && p.tool == *tool);
        if known.is_some() {
            return known;
        }
        let descriptor = tablet_descriptor(self.screen_device(device)?);
        let seat = self.seat.tablet_seat();
        let display = self.display_handle.clone();
        let tablet = seat.add_tablet::<Self>(&display, &descriptor);
        let handle = seat.add_tool(self, &display, &tool_descriptor(tool));
        self.screen_input.pens.push(Pen {
            device,
            tool: *tool,
            handle,
            tablet,
            over: None,
            hold: None,
            tip_is_button: false,
            buttons: Vec::new(),
            pointer_buttons: 0,
        });
        Some(self.screen_input.pens.len() - 1)
    }

    /// Bring the pen to its new place. `None` where it has no effect.
    fn move_pen(&mut self, device: u32, event: &input::Pen, time: u32) -> Option<usize> {
        if self.input_held {
            return None;
        }
        let i = self.known_pen(device, &event.tool)?;
        let relative = matches!(event.tool.kind, PenKind::Mouse | PenKind::Lens);
        let at = if relative {
            let to = Point::new(
                self.pointer_pos.x + event.by.0 as f32,
                self.pointer_pos.y + event.by.1 as f32,
            );
            self.along_screens(self.pointer_pos, to)
        } else {
            match self.place_of(device, event.at) {
                Place::At(at) => at,
                Place::Dark => {
                    self.clients.user_acted(self.now_ms());
                    self.pen_leaves(i, time);
                    return None;
                }
                Place::Nowhere => {
                    self.pen_leaves(i, time);
                    return None;
                }
            }
        };
        self.clients.user_acted(self.now_ms());
        if self.screen_input.pens[i].is_pointer() || !self.pen_to_client(i, at, &event.axes, time) {
            self.pen_off_client(i, time);
            self.forward_pointer_motion(at, time);
        }
        Some(i)
    }

    /// Give the pen's motion to the app under it. `false` when there is none that takes it.
    fn pen_to_client(&mut self, i: usize, at: Point, axes: &PenAxes, time: u32) -> bool {
        let (surface, local) = if let Some((surface, hold)) = &self.screen_input.pens[i].hold {
            (surface.clone(), hold.local(at))
        } else {
            if self.shell_pointer_capture {
                return false;
            }
            let Some((surface, hold)) = self.surface_under(at) else {
                return false;
            };
            if !self.takes_pens(&surface) {
                return false;
            }
            (surface, hold.start())
        };
        self.pen_takes_pointer();
        self.pointer_pos = at;
        self.cursor_dirty = true;
        // Focus that follows the mouse follows the pen, and the shell may want it for itself.
        if self.screen_input.pens[i].hold.is_none()
            && !self.is_session_locked()
            && self.deliver_pointer_motion(time, false).is_handled()
        {
            return false;
        }
        if !surface.is_alive() {
            return false;
        }
        let entered = self.screen_input.pens[i].over.as_ref() != Some(&surface);
        if entered {
            // Until the app sets one.
            self.set_cursor_image(CursorImageStatus::default_named());
        }
        let pen = &mut self.screen_input.pens[i];
        pen.over = Some(surface.clone());
        axes.pressure.inspect(|v| pen.handle.pressure(*v));
        axes.distance.inspect(|v| pen.handle.distance(*v));
        axes.tilt.inspect(|v| pen.handle.tilt(*v));
        axes.rotation.inspect(|v| pen.handle.rotation(*v));
        axes.slider.inspect(|v| pen.handle.slider_position(*v));
        axes.wheel.inspect(|v| pen.handle.wheel(v.0, v.1));
        let location = (f64::from(at.x), f64::from(at.y));
        let origin = (
            location.0 - f64::from(local.x),
            location.1 - f64::from(local.y),
        );
        // The first motion on a surface only brings the pen there; the axes wait for the next.
        let times = if entered && *axes != PenAxes::default() {
            2
        } else {
            1
        };
        for _ in 0..times {
            pen.handle.motion(
                location.into(),
                Some((surface.clone(), origin.into())),
                &pen.tablet,
                SERIAL_COUNTER.next_serial(),
                time,
            );
        }
        true
    }

    /// The app under the pen loses it.
    fn pen_off_client(&mut self, i: usize, time: u32) {
        let pen = &mut self.screen_input.pens[i];
        if pen.over.take().is_none() {
            return;
        }
        if pen.hold.take().is_some() {
            pen.handle.tip_up(time);
        }
        for button in std::mem::take(&mut pen.buttons) {
            pen.handle.button(
                button,
                ButtonState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
            );
        }
        pen.handle.proximity_out(time);
        self.set_cursor_image(CursorImageStatus::default_named());
    }

    /// The pen is away from the screen, or acts as if it were.
    pub(super) fn pen_leaves(&mut self, i: usize, time: u32) {
        let pen = &mut self.screen_input.pens[i];
        let tip = std::mem::take(&mut pen.tip_is_button);
        let side = std::mem::take(&mut pen.pointer_buttons) > 0;
        if tip {
            self.forward_pointer_button(BTN_LEFT, false, time);
        }
        if side {
            self.forward_pointer_button(BTN_RIGHT, false, time);
        }
        self.pen_off_client(i, time);
    }

    /// A pen did something on the tablet or screen `device`.
    pub(crate) fn pen(&mut self, device: u32, event: &input::Pen, time: u32) {
        if event.action == PenAction::Away {
            if let Some(i) = self.known_pen(device, &event.tool) {
                self.pen_leaves(i, time);
            }
            return;
        }
        let Some(i) = self.move_pen(device, event, time) else {
            return;
        };
        match event.action {
            PenAction::Near | PenAction::Away | PenAction::Move => {}
            PenAction::TipDown => self.pen_tip(i, true, time),
            PenAction::TipUp => self.pen_tip(i, false, time),
            PenAction::Button { code, pressed } => self.pen_button(i, code, pressed, time),
        }
    }

    /// The tip (or the eraser) went down or came up.
    fn pen_tip(&mut self, i: usize, down: bool, time: u32) {
        if !down {
            let pen = &mut self.screen_input.pens[i];
            if std::mem::take(&mut pen.tip_is_button) {
                self.forward_pointer_button(BTN_LEFT, false, time);
            } else if pen.hold.take().is_some() {
                pen.handle.tip_up(time);
            }
            return;
        }
        let at = self.pointer_pos;
        if self.screen_input.pens[i].over.is_none() {
            if !self.buttons_down.contains(&BTN_LEFT) {
                self.screen_input.pens[i].tip_is_button = true;
                self.forward_pointer_button(BTN_LEFT, true, time);
            }
            return;
        }
        if !self.is_session_locked()
            && self.buttons_down.is_empty()
            && self.press_at(at, self.current_modifiers, time)
        {
            // The shell took it, to drag the window for one.
            self.pen_off_client(i, time);
            self.screen_input.pens[i].tip_is_button = true;
            return;
        }
        let under = self.surface_under(at);
        let pen = &mut self.screen_input.pens[i];
        if let Some((surface, hold)) = under
            && pen.over.as_ref() == Some(&surface)
        {
            let serial = SERIAL_COUNTER.next_serial();
            pen.handle.tip_down(serial, time);
            pen.hold = Some((surface.clone(), hold));
            self.user_acted_on(Some(&surface), serial);
        }
    }

    /// A button on the side of the pen.
    fn pen_button(&mut self, i: usize, button: u32, pressed: bool, time: u32) {
        let pen = &mut self.screen_input.pens[i];
        if pressed {
            if let Some(over) = pen.over.clone() {
                let serial = SERIAL_COUNTER.next_serial();
                pen.buttons.push(button);
                pen.handle
                    .button(button, ButtonState::Pressed, serial, time);
                self.user_acted_on(Some(&over), serial);
                return;
            }
            // All side buttons together are one button.
            pen.pointer_buttons += 1;
            if pen.pointer_buttons == 1 {
                self.forward_pointer_button(BTN_RIGHT, true, time);
            }
        } else if let Some(n) = pen.buttons.iter().position(|b| *b == button) {
            pen.buttons.remove(n);
            pen.handle.button(
                button,
                ButtonState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
            );
        } else if pen.pointer_buttons > 0 {
            pen.pointer_buttons -= 1;
            if pen.pointer_buttons == 0 {
                self.forward_pointer_button(BTN_RIGHT, false, time);
            }
        }
    }
}

impl TabletSeatHandler for PoiseState {
    /// The app under a pen (Smithay checks that it is) sets the cursor.
    fn tablet_tool_image(&mut self, tool: &TabletToolDescriptor, image: CursorImageStatus) {
        let mut pens = self.screen_input.pens.iter();
        if !pens.any(|p| tool_descriptor(&p.tool) == *tool && p.over.is_some()) {
            return;
        }
        let surface = match &image {
            CursorImageStatus::Surface(surface) => Some(surface.clone()),
            _ => None,
        };
        self.set_cursor_image(image);
        // Only the cursor in use has an output.
        if let Some(surface) = surface {
            self.update_surface_output(&surface);
        }
    }
}

// As `delegate_tablet_manager!`, but Poise notes which clients have a tablet seat.
delegate_global_dispatch!(PoiseState: [ZwpTabletManagerV2: ()] => TabletManagerState);
delegate_dispatch!(PoiseState: [ZwpTabletToolV2: TabletToolUserData] => TabletManagerState);
delegate_dispatch!(PoiseState: [ZwpTabletV2: TabletUserData] => TabletManagerState);

impl Dispatch<ZwpTabletManagerV2, ()> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &ZwpTabletManagerV2,
        request: zwp_tablet_manager_v2::Request,
        data: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if matches!(
            request,
            zwp_tablet_manager_v2::Request::GetTabletSeat { .. }
        ) {
            *state
                .screen_input
                .tablet_seats
                .entry(client.id())
                .or_default() += 1;
        }
        <TabletManagerState as Dispatch<ZwpTabletManagerV2, (), Self>>::request(
            state, client, manager, request, data, display, init,
        );
    }
}

impl Dispatch<ZwpTabletSeatV2, TabletSeatUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        seat: &ZwpTabletSeatV2,
        request: zwp_tablet_seat_v2::Request,
        data: &TabletSeatUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        <TabletManagerState as Dispatch<ZwpTabletSeatV2, TabletSeatUserData, Self>>::request(
            state, client, seat, request, data, display, init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        seat: &ZwpTabletSeatV2,
        data: &TabletSeatUserData,
    ) {
        let seats = &mut state.screen_input.tablet_seats;
        if let Some(n) = seats.get_mut(&client) {
            *n -= 1;
            if *n == 0 {
                seats.remove(&client);
            }
        }
        <TabletManagerState as Dispatch<ZwpTabletSeatV2, TabletSeatUserData, Self>>::destroyed(
            state, client, seat, data,
        );
    }
}
