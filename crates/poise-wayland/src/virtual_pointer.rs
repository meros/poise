//! `zwlr_virtual_pointer_v1`: an app moves the pointer, such as one that shares the screen (wayvnc)
//! or a script (wlrctl).

use wayland_server::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_server::{DataInit, Resource, WEnum};

use crate::dispatch::{
    Audience, Call, Global, Host, Interface, MaybeScreen, OfScreen, Plain, wire,
};
use crate::{ClientEvent, Clients, InputEvent};

/// What an app scrolled at once.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scroll {
    pub time_ms: u32,
    /// `None`: it did not say.
    pub source: Option<ScrollSource>,
    pub horizontal: ScrollAxis,
    pub vertical: ScrollAxis,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollAxis {
    /// In logical pixels.
    pub value: f64,
    /// The steps of a wheel, 120 for each. `None`: there are no steps.
    pub v120: Option<i32>,
    /// The finger is gone.
    pub stopped: bool,
}

/// What it scrolls with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSource {
    Wheel,
    Finger,
    Continuous,
    WheelTilt,
}

impl From<WEnum<AxisSource>> for ScrollSource {
    fn from(source: WEnum<AxisSource>) -> Self {
        match source {
            WEnum::Value(AxisSource::Finger) => Self::Finger,
            WEnum::Value(AxisSource::Continuous) => Self::Continuous,
            WEnum::Value(AxisSource::WheelTilt) => Self::WheelTilt,
            _ => Self::Wheel,
        }
    }
}

/// The virtual pointers that are scrolling: what each said since its last `frame`.
#[derive(Debug, Default)]
pub(crate) struct VirtualPointers {
    scrolls: Vec<(wire::ZwlrVirtualPointerV1, Scroll)>,
}

impl VirtualPointers {
    /// What `pointer` scrolls. The first request of it says when.
    fn scroll(&mut self, pointer: &wire::ZwlrVirtualPointerV1, time_ms: u32) -> &mut Scroll {
        let known = self.scrolls.iter().position(|(p, _)| p == pointer);
        let at = known.unwrap_or_else(|| {
            let new = Scroll {
                time_ms,
                ..Scroll::default()
            };
            self.scrolls.push((pointer.clone(), new));
            self.scrolls.len() - 1
        });
        &mut self.scrolls[at].1
    }

    /// The same for one axis. `None`: there is no such axis.
    fn axis(
        &mut self,
        pointer: &wire::ZwlrVirtualPointerV1,
        time_ms: u32,
        axis: WEnum<Axis>,
    ) -> Option<&mut ScrollAxis> {
        match axis {
            WEnum::Value(Axis::HorizontalScroll) => {
                Some(&mut self.scroll(pointer, time_ms).horizontal)
            }
            WEnum::Value(Axis::VerticalScroll) => Some(&mut self.scroll(pointer, time_ms).vertical),
            _ => None,
        }
    }

    fn take(&mut self, pointer: &wire::ZwlrVirtualPointerV1) -> Option<Scroll> {
        let at = self.scrolls.iter().position(|(p, _)| p == pointer)?;
        Some(self.scrolls.swap_remove(at).1)
    }
}

impl Global for wire::ZwlrVirtualPointerManagerV1 {
    const VERSION: u32 = 2;
    /// Who has the pointer can do everything. An app in a sandbox goes through a portal for it.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwlrVirtualPointerManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_virtual_pointer_manager_v1::Request;
        match request {
            Request::CreateVirtualPointer { id, .. } => {
                new.init(id, None);
            }
            Request::CreateVirtualPointerWithOutput { id, output, .. } => {
                let of = |o: wire::WlOutput| *o.data::<OfScreen>().expect("made here");
                new.init(id, output.map(of));
            }
            _ => {}
        }
        None
    }
}

impl Interface for wire::ZwlrVirtualPointerV1 {
    type Data = MaybeScreen;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_virtual_pointer_v1::Request;
        let pointers = &mut call.clients.virtual_pointers;
        let event = match request {
            Request::Motion { time, dx, dy } => InputEvent::PointerMoved {
                dx,
                dy,
                time_ms: time,
            },
            Request::MotionAbsolute {
                time,
                x,
                y,
                x_extent,
                y_extent,
            } => {
                if x_extent == 0 || y_extent == 0 {
                    return None;
                }
                InputEvent::PointerPlaced {
                    x: f64::from(x) / f64::from(x_extent),
                    y: f64::from(y) / f64::from(y_extent),
                    screen: *call.data,
                    time_ms: time,
                }
            }
            Request::Button {
                time,
                button,
                state,
            } => InputEvent::PointerButton {
                button,
                pressed: state == WEnum::Value(ButtonState::Pressed),
                time_ms: time,
            },
            Request::Axis { time, axis, value } => {
                pointers.axis(call.object, time, axis)?.value += value;
                return None;
            }
            Request::AxisSource { axis_source } => {
                pointers.scroll(call.object, 0).source = Some(axis_source.into());
                return None;
            }
            Request::AxisStop { time, axis } => {
                pointers.axis(call.object, time, axis)?.stopped = true;
                return None;
            }
            Request::AxisDiscrete {
                time,
                axis,
                value,
                discrete,
            } => {
                let axis = pointers.axis(call.object, time, axis)?;
                axis.value += value;
                axis.v120 = Some(discrete.saturating_mul(120));
                return None;
            }
            Request::Frame => InputEvent::PointerScrolled(pointers.take(call.object)?),
            _ => return None,
        };
        Some(event.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        pointer: &Self,
        _: &MaybeScreen,
    ) -> Option<ClientEvent> {
        clients.virtual_pointers.take(pointer);
        None
    }
}
