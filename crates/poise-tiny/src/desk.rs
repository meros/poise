//! What the user does, and who gets it.

use poise_types::{OutputId, SurfaceId};
use poise_wayland::{KeyModifiers, KeyboardId, ScreenInfo};
use smithay::backend::input::ButtonState;
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::utils::SERIAL_COUNTER;
use xkbcommon::xkb;

use crate::{Screen, Shown, Tiny};

/// A surface that the pointer is over.
struct Hit {
    /// The window or menu that it belongs to.
    root: SurfaceId,
    surface: SurfaceId,
    /// Where its corner is, on the screens.
    corner: (i32, i32),
}

impl Screen {
    pub(crate) fn holds(&self, (x, y): (i32, i32)) -> bool {
        let (left, top) = self.info.place;
        let (w, h) = self.info.logical_size();
        (left..left + w).contains(&x) && (top..top + h).contains(&y)
    }
}

impl Tiny {
    /// These are the screens now, at scale 1. None at all is a laptop that is shut. What was on one that is
    /// gone moves to the first.
    pub fn set_screens(&mut self, now: Vec<ScreenInfo>) {
        self.clients.set_screens(now.clone(), self.now_ms);
        let screen = |info: ScreenInfo| {
            let (w, h) = info.logical_size();
            let pixels = vec![0xff00_0000; (w * h) as usize];
            Screen { info, pixels }
        };
        self.screens = now.into_iter().map(screen).collect();
        if let Some(first) = self.screens.first() {
            for shown in &mut self.shown {
                if !self.screens.iter().any(|s| s.holds(shown.at)) {
                    shown.at = first.info.place;
                }
            }
        }
        self.changed();
    }

    /// Where the corner of the picture of `shown` is: its window geometry is without shadows.
    pub(crate) fn picture_corner(&self, shown: &Shown) -> (i32, i32) {
        let inner = self.clients.window_geometry(shown.surface);
        let (x, y) = inner.map_or((0, 0), |place| (place.x, place.y));
        (shown.at.0 - x, shown.at.1 - y)
    }

    fn hit(&self) -> Option<Hit> {
        let point = (self.pointer_at.0 as i32, self.pointer_at.1 as i32);
        self.shown.iter().rev().find_map(|shown| {
            let from = self.picture_corner(shown);
            let parts = self.parts(shown.surface);
            parts.into_iter().rev().find_map(|(surface, at)| {
                let corner = (from.0 + at.0, from.1 + at.1);
                let inside = (point.0 - corner.0, point.1 - corner.1);
                let picture = self.pictures.get(&surface)?;
                let hit = (0..picture.width as i32).contains(&inside.0)
                    && (0..picture.height() as i32).contains(&inside.1)
                    && self.takes_input(surface, inside);
                hit.then_some(Hit {
                    root: shown.surface,
                    surface,
                    corner,
                })
            })
        })
    }

    /// Something is on, or is over, another place than before.
    pub(crate) fn changed(&mut self) {
        self.dirty = true;
        for shown in self.shown.clone() {
            let corner = shown.at;
            let on = self.screens.iter().find(|s| s.holds(corner));
            let on: Option<OutputId> = on.map(|s| s.info.id);
            for (surface, _) in self.parts(shown.surface) {
                self.clients.show_on(surface, on.as_slice());
            }
        }
        self.point();
    }

    /// The pointer is at this place of the screens.
    pub fn move_pointer(&mut self, x: f64, y: f64) {
        self.pointer_at = (x, y);
        self.point();
    }

    /// What is under the pointer gets it, and its window the keys.
    fn point(&mut self) {
        let hit = self.hit();
        let over = hit.as_ref().and_then(|hit| {
            let object = self.clients.surfaces.object(hit.surface)?;
            let corner = (f64::from(hit.corner.0), f64::from(hit.corner.1));
            Some((object.clone(), corner.into()))
        });
        let pointer = self.pointer.clone();
        let event = MotionEvent {
            location: self.pointer_at.into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: self.now_ms as u32,
        };
        pointer.motion(self, over, &event);
        pointer.frame(self);
        // A menu gets the keys through its window.
        let Some(root) = hit.map(|hit| hit.root) else {
            return;
        };
        if self.clients.toplevel_wish(root).is_some() {
            self.focus(root);
        }
    }

    fn focus(&mut self, window: SurfaceId) {
        self.clients.focus_keyboard(Some(window), self.now_ms);
        for shown in self.shown.clone() {
            let has_it = shown.surface == window;
            self.clients
                .plan_toplevel(shown.surface, |state| state.activated = has_it);
            if self.clients.toplevel_started(shown.surface) {
                self.clients.tell_toplevel(shown.surface);
            }
        }
    }

    /// A button of the mouse, as in the kernel's `input-event-codes.h`. A press beside the open menus ends them.
    pub fn button(&mut self, button: u32, down: bool) {
        let root = self.hit().map(|hit| hit.root);
        let grabs = |s: &&Shown| s.grabs;
        if down
            && !self
                .shown
                .iter()
                .filter(grabs)
                .any(|s| Some(s.surface) == root)
        {
            for menu in self.shown.iter().rev().filter(grabs) {
                self.clients.dismiss_popup(menu.surface);
            }
        }
        let pointer = self.pointer.clone();
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: self.now_ms as u32,
            button,
            state: if down {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
        };
        pointer.button(self, &event);
        pointer.frame(self);
    }

    /// A key, with the kernel's number.
    pub fn key(&mut self, key: u32, down: bool) {
        let time = self.now_ms as u32;
        self.clients.key(KeyboardId::SEAT, key, down, time);
        let way = if down {
            xkb::KeyDirection::Down
        } else {
            xkb::KeyDirection::Up
        };
        self.keys.update_key((key + 8).into(), way);
        let modifiers = KeyModifiers {
            held: self.keys.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            latched: self.keys.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked: self.keys.serialize_mods(xkb::STATE_MODS_LOCKED),
            layout: self.keys.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        };
        self.clients.modifiers(KeyboardId::SEAT, modifiers);
    }
}
