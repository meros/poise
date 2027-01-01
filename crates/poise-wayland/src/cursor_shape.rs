//! `wp_cursor_shape_manager_v1`: an app names how the pointer or a pen looks, and draws nothing.

use cursor_icon::CursorIcon;
use wayland_server::{DataInit, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, CursorLook, CursorOf, CursorWish};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::cursor_shape::v1::server::{
        wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::{self, WpCursorShapeManagerV1},
    };
    // A pen has a cursor too.
    pub use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_tool_v2::ZwpTabletToolV2;
}

/// Whose look an app can name.
#[derive(Debug)]
pub enum Device {
    Pointer,
    Pen(wire::ZwpTabletToolV2),
}

impl Global for wire::WpCursorShapeManagerV1 {
    const VERSION: u32 = 2;
}

impl Interface for wire::WpCursorShapeManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_cursor_shape_manager_v1::Request;
        match request {
            Request::GetPointer {
                cursor_shape_device,
                ..
            } => {
                H::init(new, cursor_shape_device, Device::Pointer);
            }
            Request::GetTabletToolV2 {
                cursor_shape_device,
                tablet_tool,
            } => {
                H::init(new, cursor_shape_device, Device::Pen(tablet_tool));
            }
            _ => {}
        }
        None
    }
}

impl Interface for wire::WpCursorShapeDeviceV1 {
    type Data = Device;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_cursor_shape_device_v1::Request;
        // A shape that nobody knows changes nothing.
        let Request::SetShape {
            serial,
            shape: WEnum::Value(shape),
        } = request
        else {
            return None;
        };
        let of = match call.data {
            Device::Pointer => CursorOf::Pointer {
                app: call.client.id(),
                serial,
            },
            Device::Pen(tool) => {
                if !call.clients.pens.has_app(tool) {
                    return None;
                }
                CursorOf::Pen
            }
        };
        let look = CursorLook::Named(icon(shape));
        Some(CursorWish { of, look }.into())
    }
}

const fn icon(shape: wire::wp_cursor_shape_device_v1::Shape) -> CursorIcon {
    use wire::wp_cursor_shape_device_v1::Shape;
    match shape {
        Shape::ContextMenu => CursorIcon::ContextMenu,
        Shape::Help => CursorIcon::Help,
        Shape::Pointer => CursorIcon::Pointer,
        Shape::Progress => CursorIcon::Progress,
        Shape::Wait => CursorIcon::Wait,
        Shape::Cell => CursorIcon::Cell,
        Shape::Crosshair => CursorIcon::Crosshair,
        Shape::Text => CursorIcon::Text,
        Shape::VerticalText => CursorIcon::VerticalText,
        Shape::Alias => CursorIcon::Alias,
        Shape::Copy => CursorIcon::Copy,
        Shape::Move => CursorIcon::Move,
        Shape::NoDrop => CursorIcon::NoDrop,
        Shape::NotAllowed => CursorIcon::NotAllowed,
        Shape::Grab => CursorIcon::Grab,
        Shape::Grabbing => CursorIcon::Grabbing,
        Shape::EResize => CursorIcon::EResize,
        Shape::NResize => CursorIcon::NResize,
        Shape::NeResize => CursorIcon::NeResize,
        Shape::NwResize => CursorIcon::NwResize,
        Shape::SResize => CursorIcon::SResize,
        Shape::SeResize => CursorIcon::SeResize,
        Shape::SwResize => CursorIcon::SwResize,
        Shape::WResize => CursorIcon::WResize,
        Shape::EwResize => CursorIcon::EwResize,
        Shape::NsResize => CursorIcon::NsResize,
        Shape::NeswResize => CursorIcon::NeswResize,
        Shape::NwseResize => CursorIcon::NwseResize,
        Shape::ColResize => CursorIcon::ColResize,
        Shape::RowResize => CursorIcon::RowResize,
        Shape::AllScroll => CursorIcon::AllScroll,
        Shape::ZoomIn => CursorIcon::ZoomIn,
        Shape::ZoomOut => CursorIcon::ZoomOut,
        Shape::DndAsk => CursorIcon::DndAsk,
        Shape::AllResize => CursorIcon::AllResize,
        _ => CursorIcon::Default,
    }
}
