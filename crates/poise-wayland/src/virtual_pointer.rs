//! `zwlr_virtual_pointer_v1`: an app moves the pointer, such as one that shares the screen (wayvnc)
//! or a script (wlrctl).

use poise_types::input::ScrollSource;
use wayland_server::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_server::{DataInit, WEnum};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfScreen, Plain};
use crate::{ClientEvent, Clients, InputEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_wlr::virtual_pointer::v1::server::{
        zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
        zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
    };
    pub use wayland_server::protocol::wl_output::WlOutput;
}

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

fn source_of(source: WEnum<AxisSource>) -> ScrollSource {
    match source {
        WEnum::Value(AxisSource::Finger) => ScrollSource::Finger,
        WEnum::Value(AxisSource::Continuous) => ScrollSource::Continuous,
        WEnum::Value(AxisSource::WheelTilt) => ScrollSource::WheelTilt,
        _ => ScrollSource::Wheel,
    }
}

/// A scroll that has no `frame` yet.
#[derive(Debug)]
struct Open {
    pointer: wire::ZwlrVirtualPointerV1,
    /// From the first request that had one: `axis_source` has none.
    time_ms: Option<u32>,
    scroll: Scroll,
}

/// The virtual pointers that are scrolling: what each said since its last `frame`.
#[derive(Debug, Default)]
pub(crate) struct VirtualPointers {
    scrolls: Vec<Open>,
}

impl VirtualPointers {
    /// What `pointer` scrolls. `time_ms` is that of the request, if it has one.
    fn scroll(
        &mut self,
        pointer: &wire::ZwlrVirtualPointerV1,
        time_ms: Option<u32>,
    ) -> &mut Scroll {
        let known = self.scrolls.iter().position(|o| o.pointer == *pointer);
        let at = known.unwrap_or_else(|| {
            self.scrolls.push(Open {
                pointer: pointer.clone(),
                time_ms: None,
                scroll: Scroll::default(),
            });
            self.scrolls.len() - 1
        });
        let open = &mut self.scrolls[at];
        open.time_ms = open.time_ms.or(time_ms);
        &mut open.scroll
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
                Some(&mut self.scroll(pointer, Some(time_ms)).horizontal)
            }
            WEnum::Value(Axis::VerticalScroll) => {
                Some(&mut self.scroll(pointer, Some(time_ms)).vertical)
            }
            _ => None,
        }
    }

    fn take(&mut self, pointer: &wire::ZwlrVirtualPointerV1) -> Option<Scroll> {
        let at = self.scrolls.iter().position(|o| o.pointer == *pointer)?;
        let Open {
            time_ms, scroll, ..
        } = self.scrolls.swap_remove(at);
        Some(Scroll {
            time_ms: time_ms.unwrap_or_default(),
            ..scroll
        })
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
                H::init(new, id, None);
            }
            Request::CreateVirtualPointerWithOutput { id, output, .. } => {
                let of = |o: wire::WlOutput| *o.own_data().expect("made here");
                H::init(new, id, output.map(of));
            }
            _ => {}
        }
        None
    }
}

impl Interface for wire::ZwlrVirtualPointerV1 {
    /// The screen that its app gave it, or none.
    type Data = Option<OfScreen>;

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
                pointers.scroll(call.object, None).source = Some(source_of(axis_source));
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
        _: &Option<OfScreen>,
    ) -> Option<ClientEvent> {
        clients.virtual_pointers.take(pointer);
        None
    }
}
