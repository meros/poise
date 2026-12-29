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
use smithay::backend::input::{ButtonState, TabletToolDescriptor, TabletToolType};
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
use super::screen_input::{BTN_LEFT, Hold, Place, ScreenDevice, ScreenInputKind};

const BTN_RIGHT: u32 = 0x111;

pub(super) struct Pen {
    pub(super) device: u32,
    desc: TabletToolDescriptor,
    tool: TabletToolHandle,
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

/// What changed about a pen beside its place.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PenAxes {
    /// From 0 to 1, as the distance.
    pub pressure: Option<f64>,
    pub distance: Option<f64>,
    /// In degrees.
    pub tilt: Option<(f64, f64)>,
    pub rotation: Option<f64>,
    pub slider: Option<f64>,
    /// Degrees and clicks.
    pub wheel: Option<(f64, i32)>,
}

/// What every event of a pen has.
#[derive(Debug, Clone, PartialEq)]
pub struct PenEvent {
    pub device: u32,
    pub tool: TabletToolDescriptor,
    /// On the device, each from 0 to 1.
    pub at: (f64, f64),
    /// How far it moved, for a tablet's mouse.
    pub delta: (f64, f64),
    pub axes: PenAxes,
    pub time: u32,
}

fn tablet_descriptor(device: &ScreenDevice) -> TabletDescriptor {
    TabletDescriptor {
        name: device.name.clone(),
        // The protocol has the vendor first; Smithay sends the two as they come.
        usb_id: Some((device.vendor, device.product)),
        syspath: None,
    }
}

impl PoiseState {
    pub(super) fn announce_tablet(&mut self, device: &ScreenDevice) {
        self.seat
            .tablet_seat()
            .add_tablet::<Self>(&self.display_handle, &tablet_descriptor(device));
    }

    fn takes_pens(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|c| self.screen_input.tablet_seats.contains_key(&c.id()))
    }

    fn pen(&mut self, event: &PenEvent) -> Option<usize> {
        let mut pens = self.screen_input.pens.iter();
        let known = pens.position(|p| p.device == event.device && p.desc == event.tool);
        if known.is_some() {
            return known;
        }
        let descriptor = tablet_descriptor(self.screen_device(event.device)?);
        let seat = self.seat.tablet_seat();
        let display = self.display_handle.clone();
        let tablet = seat.add_tablet::<Self>(&display, &descriptor);
        let tool = seat.add_tool(self, &display, &event.tool);
        self.screen_input.pens.push(Pen {
            device: event.device,
            desc: event.tool.clone(),
            tool,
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
    fn move_pen(&mut self, event: &PenEvent) -> Option<usize> {
        if self.input_held {
            return None;
        }
        let i = self.pen(event)?;
        let relative = matches!(
            event.tool.tool_type,
            TabletToolType::Mouse | TabletToolType::Lens
        );
        let at = if relative {
            let to = Point::new(
                self.pointer_pos.x + event.delta.0 as f32,
                self.pointer_pos.y + event.delta.1 as f32,
            );
            self.along_screens(self.pointer_pos, to)
        } else {
            match self.place_of(event.device, event.at.0, event.at.1) {
                Place::At(at) => at,
                Place::Dark => {
                    self.idle_notifier_state.notify_activity(&self.seat);
                    self.pen_leaves(i, event.time);
                    return None;
                }
                Place::Nowhere => {
                    self.pen_leaves(i, event.time);
                    return None;
                }
            }
        };
        self.idle_notifier_state.notify_activity(&self.seat);
        if self.screen_input.pens[i].is_pointer() || !self.pen_to_client(i, at, event) {
            self.pen_off_client(i, event.time);
            self.forward_pointer_motion(at, event.time);
        }
        Some(i)
    }

    /// Give the pen's motion to the app under it. `false` when there is none that takes it.
    fn pen_to_client(&mut self, i: usize, at: Point, event: &PenEvent) -> bool {
        let time = event.time;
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
        let axes = event.axes;
        axes.pressure.inspect(|v| pen.tool.pressure(*v));
        axes.distance.inspect(|v| pen.tool.distance(*v));
        axes.tilt.inspect(|v| pen.tool.tilt(*v));
        axes.rotation.inspect(|v| pen.tool.rotation(*v));
        axes.slider.inspect(|v| pen.tool.slider_position(*v));
        axes.wheel.inspect(|v| pen.tool.wheel(v.0, v.1));
        let location = (f64::from(at.x), f64::from(at.y));
        let origin = (
            location.0 - f64::from(local.x),
            location.1 - f64::from(local.y),
        );
        // The first motion on a surface only brings the pen there; the axes wait for the next.
        let times = if entered && axes != PenAxes::default() {
            2
        } else {
            1
        };
        for _ in 0..times {
            pen.tool.motion(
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
            pen.tool.tip_up(time);
        }
        for button in std::mem::take(&mut pen.buttons) {
            pen.tool.button(
                button,
                ButtonState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
            );
        }
        pen.tool.proximity_out(time);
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

    /// The pen came near the screen, or went away from it.
    pub fn pen_near(&mut self, event: &PenEvent, near: bool) {
        if near {
            self.move_pen(event);
        } else if let Some(i) = self.pen(event) {
            self.pen_leaves(i, event.time);
        }
    }

    pub fn pen_moved(&mut self, event: &PenEvent) {
        self.move_pen(event);
    }

    /// The tip (or the eraser) went down or came up.
    pub fn pen_tip(&mut self, event: &PenEvent, down: bool) {
        let Some(i) = self.move_pen(event) else {
            return;
        };
        let time = event.time;
        if !down {
            let pen = &mut self.screen_input.pens[i];
            if std::mem::take(&mut pen.tip_is_button) {
                self.forward_pointer_button(BTN_LEFT, false, time);
            } else if pen.hold.take().is_some() {
                pen.tool.tip_up(time);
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
            pen.tool.tip_down(serial, time);
            pen.hold = Some((surface.clone(), hold));
            self.user_acted_on(Some(&surface), serial);
        }
    }

    /// A button on the side of the pen.
    pub fn pen_button(&mut self, event: &PenEvent, button: u32, pressed: bool) {
        let Some(i) = self.move_pen(event) else {
            return;
        };
        let time = event.time;
        let pen = &mut self.screen_input.pens[i];
        if pressed {
            if let Some(over) = pen.over.clone() {
                let serial = SERIAL_COUNTER.next_serial();
                pen.buttons.push(button);
                pen.tool.button(button, ButtonState::Pressed, serial, time);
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
            pen.tool.button(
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

    pub(super) fn test_pen(&mut self, words: &[&str], time: u32) -> Option<()> {
        use smithay::backend::input::TabletToolCapabilities as Can;
        let [device, tool, what, x, y, rest @ ..] = words else {
            return None;
        };
        let number = |i: usize| rest.get(i)?.parse::<f64>().ok();
        let event = PenEvent {
            device: self.screen_device_named(ScreenInputKind::Pen, device)?,
            tool: TabletToolDescriptor {
                tool_type: match *tool {
                    "pen" => TabletToolType::Pen,
                    "eraser" => TabletToolType::Eraser,
                    "mouse" => TabletToolType::Mouse,
                    _ => return None,
                },
                hardware_serial: 7,
                hardware_id_wacom: 0,
                capabilities: Can::PRESSURE | Can::TILT,
            },
            at: (x.parse().ok()?, y.parse().ok()?),
            delta: (0.0, 0.0),
            axes: PenAxes {
                pressure: number(0),
                tilt: number(1).zip(number(2)),
                ..PenAxes::default()
            },
            time,
        };
        match *what {
            "in" => self.pen_near(&event, true),
            "out" => self.pen_near(&event, false),
            "move" => self.pen_moved(&event),
            "down" => self.pen_tip(&event, true),
            "up" => self.pen_tip(&event, false),
            "press" | "release" => {
                let event = PenEvent {
                    axes: PenAxes::default(),
                    ..event
                };
                self.pen_button(&event, number(0)? as u32, *what == "press");
            }
            _ => return None,
        }
        Some(())
    }
}

impl TabletSeatHandler for PoiseState {
    /// The app under a pen (Smithay checks that it is) sets the cursor.
    fn tablet_tool_image(&mut self, tool: &TabletToolDescriptor, image: CursorImageStatus) {
        let mut pens = self.screen_input.pens.iter();
        if !pens.any(|p| p.desc == *tool && p.over.is_some()) {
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
