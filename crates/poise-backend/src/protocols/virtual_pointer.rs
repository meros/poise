//! Server implementation of `zwlr_virtual_pointer_manager_v1` (version 2).
//!
//! Used by remote-desktop servers (wayvnc), `ydotool`/`wlrctl`, and on-screen pointer tools.
//! Smithay 0.7 has no helper for it, so requests are decoded here and handed to
//! [`VirtualPointerHandler`], which routes them through the normal seat pointer path (including
//! pointer constraints and relative-pointer events).

use std::sync::Mutex;

use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use wayland_protocols_wlr::virtual_pointer::v1::server::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_pointer;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};

const VERSION: u32 = 2;

/// Compositor-side sink for virtual pointer input.
pub trait VirtualPointerHandler {
    fn virtual_pointer_motion(&mut self, time_msec: u32, dx: f64, dy: f64);
    /// `x`/`y` are normalized to `[0, 1]` across `output` (or the whole layout when `None`).
    fn virtual_pointer_motion_absolute(
        &mut self,
        time_msec: u32,
        x: f64,
        y: f64,
        output: Option<&WlOutput>,
    );
    fn virtual_pointer_button(&mut self, time_msec: u32, button: u32, pressed: bool);
    fn virtual_pointer_axis(&mut self, frame: AxisFrame);
}

pub struct VirtualPointerManagerState {
    _global: GlobalId,
}

/// Global data of the manager: decides which clients may see (and so bind) it.
pub struct VirtualPointerGlobalData {
    filter: Box<dyn Fn(&Client) -> bool + Send + Sync>,
}

impl VirtualPointerManagerState {
    /// Create the global, visible only to clients for which `filter` returns `true`
    /// (input injection is privileged: hide it from sandboxed clients).
    pub fn new<D, F>(display: &DisplayHandle, filter: F) -> Self
    where
        F: Fn(&Client) -> bool + Send + Sync + 'static,
        D: GlobalDispatch<ZwlrVirtualPointerManagerV1, VirtualPointerGlobalData>
            + Dispatch<ZwlrVirtualPointerManagerV1, ()>
            + Dispatch<ZwlrVirtualPointerV1, VirtualPointerData>
            + VirtualPointerHandler
            + 'static,
    {
        let global = display.create_global::<D, ZwlrVirtualPointerManagerV1, _>(
            VERSION,
            VirtualPointerGlobalData {
                filter: Box::new(filter),
            },
        );
        Self { _global: global }
    }
}

/// Per-`zwlr_virtual_pointer_v1` state: the output it maps to and the axis frame being built.
pub struct VirtualPointerData {
    output: Option<WlOutput>,
    frame: Mutex<Option<AxisFrame>>,
}

impl<D> GlobalDispatch<ZwlrVirtualPointerManagerV1, VirtualPointerGlobalData, D>
    for VirtualPointerManagerState
where
    D: GlobalDispatch<ZwlrVirtualPointerManagerV1, VirtualPointerGlobalData>
        + Dispatch<ZwlrVirtualPointerManagerV1, ()>
        + Dispatch<ZwlrVirtualPointerV1, VirtualPointerData>
        + VirtualPointerHandler
        + 'static,
{
    fn bind(
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _global_data: &VirtualPointerGlobalData,
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, global_data: &VirtualPointerGlobalData) -> bool {
        (global_data.filter)(&client)
    }
}

impl<D> Dispatch<ZwlrVirtualPointerManagerV1, (), D> for VirtualPointerManagerState
where
    D: Dispatch<ZwlrVirtualPointerManagerV1, ()>
        + Dispatch<ZwlrVirtualPointerV1, VirtualPointerData>
        + VirtualPointerHandler
        + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        _resource: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        let (id, output) = match request {
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointer { id, .. } => (id, None),
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointerWithOutput {
                id,
                output,
                ..
            } => (id, output),
            _ => return,
        };
        data_init.init(
            id,
            VirtualPointerData {
                output,
                frame: Mutex::new(None),
            },
        );
    }
}

fn map_axis(axis: WEnum<wl_pointer::Axis>) -> Option<Axis> {
    match axis {
        WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(Axis::Vertical),
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(Axis::Horizontal),
        _ => None,
    }
}

fn map_source(source: WEnum<wl_pointer::AxisSource>) -> AxisSource {
    match source {
        WEnum::Value(wl_pointer::AxisSource::Finger) => AxisSource::Finger,
        WEnum::Value(wl_pointer::AxisSource::Continuous) => AxisSource::Continuous,
        WEnum::Value(wl_pointer::AxisSource::WheelTilt) => AxisSource::WheelTilt,
        _ => AxisSource::Wheel,
    }
}

impl<D> Dispatch<ZwlrVirtualPointerV1, VirtualPointerData, D> for VirtualPointerManagerState
where
    D: Dispatch<ZwlrVirtualPointerV1, VirtualPointerData> + VirtualPointerHandler + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        _resource: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        data: &VirtualPointerData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        use zwlr_virtual_pointer_v1::Request;
        let with_frame = |time: u32, f: &mut dyn FnMut(AxisFrame) -> AxisFrame| {
            let mut guard = data.frame.lock().expect("virtual pointer frame lock");
            let frame = guard.take().unwrap_or_else(|| AxisFrame::new(time));
            *guard = Some(f(frame));
        };
        match request {
            Request::Motion { time, dx, dy } => state.virtual_pointer_motion(time, dx, dy),
            Request::MotionAbsolute {
                time,
                x,
                y,
                x_extent,
                y_extent,
            } => {
                if x_extent == 0 || y_extent == 0 {
                    return;
                }
                let nx = f64::from(x) / f64::from(x_extent);
                let ny = f64::from(y) / f64::from(y_extent);
                let output = data.output.as_ref().filter(|o| o.is_alive());
                state.virtual_pointer_motion_absolute(time, nx, ny, output);
            }
            Request::Button {
                time,
                button,
                state: btn,
            } => {
                let pressed = btn == WEnum::Value(wl_pointer::ButtonState::Pressed);
                state.virtual_pointer_button(time, button, pressed);
            }
            Request::Axis { time, axis, value } => {
                if let Some(axis) = map_axis(axis) {
                    with_frame(time, &mut |f| f.value(axis, value));
                }
            }
            Request::AxisSource { axis_source } => {
                with_frame(0, &mut |f| f.source(map_source(axis_source)));
            }
            Request::AxisStop { time, axis } => {
                if let Some(axis) = map_axis(axis) {
                    with_frame(time, &mut |f| f.stop(axis));
                }
            }
            Request::AxisDiscrete {
                time,
                axis,
                value,
                discrete,
            } => {
                if let Some(axis) = map_axis(axis) {
                    with_frame(time, &mut |f| {
                        f.value(axis, value)
                            .v120(axis, discrete.saturating_mul(120))
                    });
                }
            }
            Request::Frame => {
                let frame = data
                    .frame
                    .lock()
                    .expect("virtual pointer frame lock")
                    .take();
                if let Some(frame) = frame {
                    state.virtual_pointer_axis(frame);
                }
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

/// Implement the `zwlr_virtual_pointer_manager_v1` dispatch for a state type.
#[macro_export]
macro_rules! delegate_virtual_pointer {
    ($ty:ty) => {
        smithay::reexports::wayland_server::delegate_global_dispatch!($ty: [
            wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1: $crate::protocols::virtual_pointer::VirtualPointerGlobalData
        ] => $crate::protocols::virtual_pointer::VirtualPointerManagerState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1: ()
        ] => $crate::protocols::virtual_pointer::VirtualPointerManagerState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1: $crate::protocols::virtual_pointer::VirtualPointerData
        ] => $crate::protocols::virtual_pointer::VirtualPointerManagerState);
    };
}
