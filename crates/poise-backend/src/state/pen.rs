//! Pens (`zwp_tablet_v2`).
//!
//! The cursor follows the pen. Over a surface whose app knows pens the app gets the pen's own
//! events and no pointer events. Anywhere else the pen is a mouse: its tip is the left button,
//! its side buttons the right one, as in sway. What the tip went down on keeps the pen until the
//! tip comes up.

use poise_math::Point;
use poise_types::SurfaceId;
use poise_types::input::{self, PenAction, PenAxes, PenKind, PenTool};
use poise_wayland::{PenId, PenPart, TabletId};
use smithay::input::pointer::CursorImageStatus;

use super::PoiseState;
use super::screen_input::{BTN_LEFT, Hold, Place};

const BTN_RIGHT: u32 = 0x111;

pub(super) struct Pen {
    pub(super) id: PenId,
    /// The tip is down on that surface.
    hold: Option<(SurfaceId, Hold)>,
    /// The tip is down as the pointer's left button.
    tip_is_button: bool,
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

impl PoiseState {
    fn known_pen(&mut self, device: u32, tool: &PenTool) -> usize {
        let id = PenId {
            tablet: TabletId(device),
            tool: *tool,
        };
        let pens = &mut self.screen_input.pens;
        pens.iter().position(|p| p.id == id).unwrap_or_else(|| {
            pens.push(Pen {
                id,
                hold: None,
                tip_is_button: false,
                pointer_buttons: 0,
            });
            pens.len() - 1
        })
    }

    /// Bring the pen to its new place. `None` where it has no effect.
    fn move_pen(&mut self, device: u32, event: &input::Pen, time: u32) -> Option<usize> {
        if self.input_held {
            return None;
        }
        let i = self.known_pen(device, &event.tool);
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
        let Pen { id, hold, .. } = self.screen_input.pens[i];
        let (surface, local) = if let Some((surface, hold)) = hold {
            (surface, hold.local(at))
        } else {
            if self.shell_pointer_capture {
                return false;
            }
            let Some((surface, hold)) = self.surface_under(at) else {
                return false;
            };
            let Some(surface) = self.clients.surfaces.id(&surface) else {
                return false;
            };
            (surface, hold.start())
        };
        if !self.clients.takes_pen(id, surface) {
            return false;
        }
        self.pen_takes_pointer();
        self.pointer_pos = at;
        self.cursor_dirty = true;
        // Focus that follows the mouse follows the pen, and the shell may want it for itself.
        if hold.is_none()
            && !self.is_session_locked()
            && self.deliver_pointer_motion(time, false).is_handled()
        {
            return false;
        }
        if self.clients.pen_is_over(id) != Some(surface) {
            // Until the app sets one.
            self.set_cursor_image(CursorImageStatus::default_named());
        }
        let local = (f64::from(local.x), f64::from(local.y));
        self.clients.move_pen(id, surface, local, axes, time)
    }

    /// The app under the pen loses it.
    fn pen_off_client(&mut self, i: usize, time: u32) {
        let pen = &mut self.screen_input.pens[i];
        pen.hold = None;
        if self.clients.pen_leaves(pen.id, time) {
            self.set_cursor_image(CursorImageStatus::default_named());
        }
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
            let i = self.known_pen(device, &event.tool);
            self.pen_leaves(i, time);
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
                self.clients.press_pen(pen.id, PenPart::Tip, false, time);
            }
            return;
        }
        let at = self.pointer_pos;
        let id = self.screen_input.pens[i].id;
        if self.clients.pen_is_over(id).is_none() {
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
        if let Some((object, hold)) = under
            && let Some(surface) = self.clients.surfaces.id(&object)
            && self.clients.pen_is_over(id) == Some(surface)
            && let Some(serial) = self.clients.press_pen(id, PenPart::Tip, true, time)
        {
            self.screen_input.pens[i].hold = Some((surface, hold));
            self.user_acted_on(Some(&object), serial.raw().into());
        }
    }

    /// A button on the side of the pen.
    fn pen_button(&mut self, i: usize, button: u32, pressed: bool, time: u32) {
        let pen = &mut self.screen_input.pens[i];
        let part = PenPart::Button(button);
        if let Some(serial) = self.clients.press_pen(pen.id, part, pressed, time) {
            if pressed && let Some(over) = self.clients.pen_is_over(pen.id) {
                let over = self.clients.surfaces.object(over).cloned();
                self.user_acted_on(over.as_ref(), serial.raw().into());
            }
        } else if self.clients.pen_is_over(pen.id).is_some() {
            // Pressed before the pen came here, or known already.
        } else if pressed {
            // All side buttons together are one button.
            pen.pointer_buttons += 1;
            if pen.pointer_buttons == 1 {
                self.forward_pointer_button(BTN_RIGHT, true, time);
            }
        } else if pen.pointer_buttons > 0 {
            pen.pointer_buttons -= 1;
            if pen.pointer_buttons == 0 {
                self.forward_pointer_button(BTN_RIGHT, false, time);
            }
        }
    }
}
