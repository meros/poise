//! What winit tells about the window, as plain values: what is done in it is input as from any
//! device ([`poise_types::input`]).

use poise_types::input::{DeviceType, Input, Scroll, ScrollBy, ScrollSource, Touch};
use winit::dpi::PhysicalPosition;
use winit::event::{
    ElementState, MouseButton, MouseScrollDelta, Touch as Finger, TouchPhase, WindowEvent as Event,
};
use winit::platform::scancode::PhysicalKeyExtScancode;

/// Something that happened to the window or in it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WindowEvent {
    /// In pixels.
    Resized((u32, u32)),
    /// What it showed is gone.
    Redraw,
    Close,
    /// Keys are down, and nobody will tell when they come up: another window has the keyboard.
    LetGoOfKeys,
    /// From the host's device of this type. Places are parts of the window.
    Input(DeviceType, Input),
}

/// How many pixels a wheel scrolls in one step, as libinput has it.
const WHEEL_STEP: f64 = 15.0;

/// Follows what the next event depends on.
#[derive(Debug, Default)]
pub(super) struct Translate {
    /// The window is X11's, which numbers the buttons of a mouse its own way.
    pub x11: bool,
    /// In pixels.
    pub size: (u32, u32),
    /// The keys that are down.
    held: Vec<u32>,
}

impl Translate {
    /// Calls `emit` with what `event` means, which is nothing for most of them.
    pub fn event(&mut self, event: &Event, emit: &mut impl FnMut(WindowEvent)) {
        match event {
            Event::Resized(size) => {
                self.size = (*size).into();
                emit(WindowEvent::Resized(self.size));
            }
            Event::RedrawRequested => emit(WindowEvent::Redraw),
            Event::CloseRequested => emit(WindowEvent::Close),
            Event::Focused(false) if !self.held.is_empty() => {
                self.held.clear();
                emit(WindowEvent::LetGoOfKeys);
            }
            // Made up by winit: the keys that are down while the focus comes or goes.
            Event::KeyboardInput {
                is_synthetic: true, ..
            } => {}
            Event::KeyboardInput { event, .. } if !event.repeat => {
                if let Some(code) = event.physical_key.to_scancode() {
                    self.key(code, event.state == ElementState::Pressed, emit);
                }
            }
            Event::CursorMoved { position, .. } => {
                let at = self.part_of_window(*position);
                emit(pointer(Input::MotionAbsolute { at }));
            }
            Event::MouseInput { state, button, .. } => emit(pointer(Input::Button {
                code: self.button(*button),
                pressed: *state == ElementState::Pressed,
            })),
            Event::MouseWheel { delta, .. } => {
                let scroll = scroll(*delta);
                if scroll.horizontal.is_some() || scroll.vertical.is_some() {
                    emit(pointer(Input::Scroll(scroll)));
                }
            }
            Event::Touch(finger) => self.touch(finger, emit),
            _ => {}
        }
    }

    fn key(&mut self, code: u32, pressed: bool, emit: &mut impl FnMut(WindowEvent)) {
        let held = self.held.iter().position(|k| *k == code);
        match (pressed, held) {
            (true, None) => self.held.push(code),
            (false, Some(at)) => {
                self.held.swap_remove(at);
            }
            // Down already, or let go of with the focus.
            _ => return,
        }
        let key = Input::Key { code, pressed };
        emit(WindowEvent::Input(DeviceType::Keyboard, key));
    }

    fn touch(&self, finger: &Finger, emit: &mut impl FnMut(WindowEvent)) {
        let mut emit = |touch| emit(WindowEvent::Input(DeviceType::Touch, Input::Touch(touch)));
        let at = self.part_of_window(finger.location);
        let slot = finger.id as i32;
        match finger.phase {
            TouchPhase::Started => emit(Touch::Down { slot, at }),
            TouchPhase::Moved => emit(Touch::Motion { slot, at }),
            TouchPhase::Ended => {
                emit(Touch::Motion { slot, at });
                emit(Touch::Up { slot });
            }
            TouchPhase::Cancelled => emit(Touch::Cancel { slot }),
        }
        emit(Touch::Frame);
    }

    fn part_of_window(&self, at: PhysicalPosition<f64>) -> (f64, f64) {
        let part = |at: f64, of: u32| (at / f64::from(of.max(1))).max(0.0);
        (part(at.x, self.size.0), part(at.y, self.size.1))
    }

    /// The kernel's code.
    fn button(&self, button: MouseButton) -> u32 {
        const BTN_SIDE: u32 = 0x113;
        match button {
            MouseButton::Left => 0x110,
            MouseButton::Right => 0x111,
            MouseButton::Middle => 0x112,
            MouseButton::Forward => 0x115,
            MouseButton::Back => 0x116,
            // X11 has the wheel between the third button and the next.
            MouseButton::Other(n) if self.x11 => (BTN_SIDE + u32::from(n)).saturating_sub(8),
            MouseButton::Other(n) => u32::from(n),
        }
    }
}

const fn pointer(input: Input) -> WindowEvent {
    WindowEvent::Input(DeviceType::Pointer, input)
}

/// winit's directions are the opposite of Wayland's.
fn scroll(delta: MouseScrollDelta) -> Scroll {
    let (source, x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (ScrollSource::Wheel, x.into(), y.into()),
        MouseScrollDelta::PixelDelta(by) => (ScrollSource::Continuous, by.x, by.y),
    };
    let along = |by: f64| {
        (by != 0.0).then(|| match source {
            ScrollSource::Wheel => ScrollBy {
                distance: -by * WHEEL_STEP,
                v120: Some(-by * 120.0),
            },
            _ => ScrollBy {
                distance: -by,
                v120: None,
            },
        })
    };
    Scroll {
        source,
        horizontal: along(x),
        vertical: along(y),
    }
}

#[cfg(test)]
mod tests {
    use winit::dpi::PhysicalSize;
    use winit::event::DeviceId;

    use super::*;

    fn window(x11: bool) -> Translate {
        Translate {
            x11,
            size: (800, 400),
            ..Translate::default()
        }
    }

    fn all(window: &mut Translate, event: &Event) -> Vec<WindowEvent> {
        let mut out = Vec::new();
        window.event(event, &mut |e| out.push(e));
        out
    }

    fn keys(window: &mut Translate, code: u32, pressed: bool) -> Vec<WindowEvent> {
        let mut out = Vec::new();
        window.key(code, pressed, &mut |e| out.push(e));
        out
    }

    fn key(code: u32, pressed: bool) -> WindowEvent {
        WindowEvent::Input(DeviceType::Keyboard, Input::Key { code, pressed })
    }

    fn wheel(delta: MouseScrollDelta) -> Event {
        Event::MouseWheel {
            device_id: DeviceId::dummy(),
            delta,
            phase: TouchPhase::Moved,
        }
    }

    #[test]
    fn the_pointer_is_at_a_part_of_the_window() {
        let moved = |x, y| Event::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(x, y),
        };
        let at = |x, y| vec![pointer(Input::MotionAbsolute { at: (x, y) })];
        let mut window = window(false);
        assert_eq!(all(&mut window, &moved(200.0, 300.0)), at(0.25, 0.75));
        assert_eq!(all(&mut window, &moved(-3.0, 400.0)), at(0.0, 1.0));
        let size = PhysicalSize::new(400, 1000);
        assert_eq!(
            all(&mut window, &Event::Resized(size)),
            [WindowEvent::Resized((400, 1000))]
        );
        assert_eq!(all(&mut window, &moved(200.0, 300.0)), at(0.5, 0.3));
    }

    #[test]
    fn buttons_have_the_codes_of_the_kernel() {
        for (x11, button, code) in [
            (false, MouseButton::Left, 0x110),
            (false, MouseButton::Right, 0x111),
            (false, MouseButton::Middle, 0x112),
            (false, MouseButton::Forward, 0x115),
            (false, MouseButton::Back, 0x116),
            (false, MouseButton::Other(0x117), 0x117),
            (true, MouseButton::Left, 0x110),
            (true, MouseButton::Other(10), 0x115),
            (true, MouseButton::Other(12), 0x117),
        ] {
            for (state, pressed) in [
                (ElementState::Pressed, true),
                (ElementState::Released, false),
            ] {
                let event = Event::MouseInput {
                    device_id: DeviceId::dummy(),
                    state,
                    button,
                };
                let told = all(&mut window(x11), &event);
                let expected = pointer(Input::Button { code, pressed });
                assert_eq!(told, [expected], "{button:?}, X11: {x11}");
            }
        }
    }

    #[test]
    fn scrolling_has_its_source_its_sign_and_both_forms() {
        let by = |distance, v120| Some(ScrollBy { distance, v120 });
        let lines = MouseScrollDelta::LineDelta;
        let pixels = |x, y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y));
        for (delta, source, horizontal, vertical) in [
            // Up, down, and to the right.
            (
                lines(0.0, 1.0),
                ScrollSource::Wheel,
                None,
                by(-15.0, Some(-120.0)),
            ),
            (
                lines(0.0, -2.0),
                ScrollSource::Wheel,
                None,
                by(30.0, Some(240.0)),
            ),
            (
                lines(-1.0, 0.0),
                ScrollSource::Wheel,
                by(15.0, Some(120.0)),
                None,
            ),
            // Less than a step, and back.
            (
                lines(0.0, -0.25),
                ScrollSource::Wheel,
                None,
                by(3.75, Some(30.0)),
            ),
            (
                lines(0.0, 0.25),
                ScrollSource::Wheel,
                None,
                by(-3.75, Some(-30.0)),
            ),
            (
                pixels(0.0, 7.5),
                ScrollSource::Continuous,
                None,
                by(-7.5, None),
            ),
            (
                pixels(-2.0, 7.5),
                ScrollSource::Continuous,
                by(2.0, None),
                by(-7.5, None),
            ),
        ] {
            let expected = Scroll {
                source,
                horizontal,
                vertical,
            };
            let told = all(&mut window(false), &wheel(delta));
            assert_eq!(told, [pointer(Input::Scroll(expected))], "{delta:?}");
        }
        assert_eq!(all(&mut window(false), &wheel(lines(0.0, 0.0))), []);
    }

    /// Upstream divided both by the width (`0bb29c0e`).
    #[test]
    fn a_finger_is_at_a_part_of_the_width_and_of_the_height() {
        let finger = |phase, x, y| {
            Event::Touch(Finger {
                device_id: DeviceId::dummy(),
                phase,
                location: PhysicalPosition::new(x, y),
                force: None,
                id: 3,
            })
        };
        let (slot, at) = (3, (0.5, 0.25));
        for (phase, expected) in [
            (TouchPhase::Started, vec![Touch::Down { slot, at }]),
            (TouchPhase::Moved, vec![Touch::Motion { slot, at }]),
            (
                TouchPhase::Ended,
                vec![Touch::Motion { slot, at }, Touch::Up { slot }],
            ),
            (TouchPhase::Cancelled, vec![Touch::Cancel { slot }]),
        ] {
            let expected = expected.into_iter().chain([Touch::Frame]);
            let expected: Vec<_> = expected
                .map(|touch| WindowEvent::Input(DeviceType::Touch, Input::Touch(touch)))
                .collect();
            let told = all(&mut window(false), &finger(phase, 400.0, 100.0));
            assert_eq!(told, expected, "{phase:?}");
        }
    }

    #[test]
    fn keys_that_are_down_are_let_go_of_with_the_focus() {
        const LEFT_ALT: u32 = 56;
        const TAB: u32 = 15;
        let mut window = window(false);
        assert_eq!(all(&mut window, &Event::Focused(true)), []);
        assert_eq!(all(&mut window, &Event::Focused(false)), []);

        assert_eq!(keys(&mut window, LEFT_ALT, true), [key(LEFT_ALT, true)]);
        assert_eq!(keys(&mut window, TAB, true), [key(TAB, true)]);
        assert_eq!(keys(&mut window, TAB, false), [key(TAB, false)]);
        assert_eq!(
            all(&mut window, &Event::Focused(false)),
            [WindowEvent::LetGoOfKeys]
        );
        // The other window saw it go down or come up.
        assert_eq!(keys(&mut window, LEFT_ALT, false), []);
        assert_eq!(all(&mut window, &Event::Focused(false)), []);
        assert_eq!(keys(&mut window, LEFT_ALT, true), [key(LEFT_ALT, true)]);
    }
}
