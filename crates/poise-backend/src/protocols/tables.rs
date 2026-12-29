//! The protocols that Poise speaks, as `poise-host` needs them to relay and replay.
//!
//! `globals` lists the interface of every global; everything else follows from those. A global that
//! is missing here is hidden from apps by the host, and fails a test in `poise-harness`.

use std::collections::BTreeMap;

use poise_host::rules::annotate;
use poise_host::table::{ArgType, Interface, Kind, Message};
use smithay::reexports::wayland_protocols::ext::background_effect::v1::server::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;
use smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1;
use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1;
use smithay::reexports::wayland_protocols::ext::idle_notify::v1::server::ext_idle_notifier_v1::ExtIdleNotifierV1;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use smithay::reexports::wayland_protocols::wp::color_representation::v1::server::wp_color_representation_manager_v1::WpColorRepresentationManagerV1;
use smithay::reexports::wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::WpAlphaModifierV1;
use smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::WpColorManagerV1;
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_manager_v1::WpContentTypeManagerV1;
use smithay::reexports::wayland_protocols::wp::cursor_shape::v1::server::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use smithay::reexports::wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use smithay::reexports::wayland_protocols::wp::idle_inhibit::zv1::server::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
use smithay::reexports::wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::server::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use smithay::reexports::wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1;
use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::server::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
use smithay::reexports::wayland_protocols::wp::pointer_gestures::zv1::server::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation::WpPresentation;
use smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
use smithay::reexports::wayland_protocols::wp::relative_pointer::zv1::server::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
use smithay::reexports::wayland_protocols::wp::security_context::v1::server::wp_security_context_manager_v1::WpSecurityContextManagerV1;
use smithay::reexports::wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use smithay::reexports::wayland_protocols::wp::viewporter::server::wp_viewporter::WpViewporter;
use smithay::reexports::wayland_protocols::xdg::activation::v1::server::xdg_activation_v1::XdgActivationV1;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use smithay::reexports::wayland_protocols::xdg::dialog::v1::server::xdg_wm_dialog_v1::XdgWmDialogV1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base::XdgWmBase;
use smithay::reexports::wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1;
use smithay::reexports::wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::protocol::{
    AllowNull, ArgumentType, Interface as WaylandInterface, MessageDesc,
};
use smithay::reexports::wayland_server::protocol::{
    wl_compositor::WlCompositor, wl_data_device_manager::WlDataDeviceManager, wl_output::WlOutput,
    wl_seat::WlSeat, wl_shm::WlShm, wl_subcompositor::WlSubcompositor,
};

use crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1;
use crate::protocols::global_shortcuts::generated::poise_global_shortcuts_manager_v1::PoiseGlobalShortcutsManagerV1;
use crate::protocols::window_view::generated::poise_window_view_manager_v1::PoiseWindowViewManagerV1;

/// The interface of every global, at the newest version that the protocol crates know.
#[must_use]
pub fn globals() -> Vec<&'static WaylandInterface> {
    vec![
        WlCompositor::interface(),
        WlSubcompositor::interface(),
        WlShm::interface(),
        WlOutput::interface(),
        WlSeat::interface(),
        WlDataDeviceManager::interface(),
        ZwpTabletManagerV2::interface(),
        XdgWmBase::interface(),
        XdgWmDialogV1::interface(),
        XdgToplevelDragManagerV1::interface(),
        ZxdgDecorationManagerV1::interface(),
        ZxdgOutputManagerV1::interface(),
        XdgActivationV1::interface(),
        WpViewporter::interface(),
        WpFractionalScaleManagerV1::interface(),
        WpSinglePixelBufferManagerV1::interface(),
        WpAlphaModifierV1::interface(),
        WpColorManagerV1::interface(),
        WpColorRepresentationManagerV1::interface(),
        WpContentTypeManagerV1::interface(),
        WpTearingControlManagerV1::interface(),
        WpPresentation::interface(),
        WpCursorShapeManagerV1::interface(),
        WpSecurityContextManagerV1::interface(),
        WpLinuxDrmSyncobjManagerV1::interface(),
        ZwpLinuxDmabufV1::interface(),
        ZwpPrimarySelectionDeviceManagerV1::interface(),
        ZwpTextInputManagerV3::interface(),
        ZwpInputMethodManagerV2::interface(),
        ZwpVirtualKeyboardManagerV1::interface(),
        ZwpRelativePointerManagerV1::interface(),
        ZwpPointerConstraintsV1::interface(),
        ZwpPointerGesturesV1::interface(),
        ZwpKeyboardShortcutsInhibitManagerV1::interface(),
        ZwpIdleInhibitManagerV1::interface(),
        ExtIdleNotifierV1::interface(),
        ExtSessionLockManagerV1::interface(),
        ExtForeignToplevelListV1::interface(),
        ExtDataControlManagerV1::interface(),
        ExtOutputImageCaptureSourceManagerV1::interface(),
        ExtForeignToplevelImageCaptureSourceManagerV1::interface(),
        ExtImageCopyCaptureManagerV1::interface(),
        ZwlrLayerShellV1::interface(),
        ZwlrScreencopyManagerV1::interface(),
        ZwlrDataControlManagerV1::interface(),
        ZwlrForeignToplevelManagerV1::interface(),
        ZwlrOutputManagerV1::interface(),
        ZwlrGammaControlManagerV1::interface(),
        ZwlrVirtualPointerManagerV1::interface(),
        ExtBackgroundEffectManagerV1::interface(),
        WlrfxBackgroundEffectShapeManagerV1::interface(),
        PoiseWindowViewManagerV1::interface(),
        PoiseGlobalShortcutsManagerV1::interface(),
    ]
}

/// Every interface that an app can reach from the globals, with the rules for a replay.
#[must_use]
pub fn interfaces() -> Vec<Interface> {
    let mut found: BTreeMap<&str, Interface> = BTreeMap::new();
    let mut todo = globals();
    while let Some(i) = todo.pop() {
        // The host brings these itself.
        let core = matches!(
            i.name,
            "wl_display" | "wl_registry" | "wl_callback" | "<anonymous>"
        );
        if core || found.contains_key(i.name) {
            continue;
        }
        for m in i.requests.iter().chain(i.events) {
            todo.extend(m.child_interface);
            todo.extend(m.arg_interfaces);
        }
        let mut interface = Interface {
            name: i.name.to_owned(),
            version: i.version,
            requests: i.requests.iter().map(message).collect(),
            events: i.events.iter().map(message).collect(),
            ..Interface::default()
        };
        annotate(&mut interface);
        found.insert(i.name, interface);
    }
    found.into_values().collect()
}

fn message(m: &MessageDesc) -> Message {
    let arg = |a: &ArgumentType| match a {
        ArgumentType::Int | ArgumentType::Uint | ArgumentType::Fixed => ArgType::Word,
        ArgumentType::Str(_) => ArgType::Str,
        ArgumentType::Object(AllowNull::Yes) => ArgType::NullableObject,
        ArgumentType::Object(AllowNull::No) => ArgType::Object,
        ArgumentType::NewId => ArgType::NewId,
        ArgumentType::Array => ArgType::Array,
        ArgumentType::Fd => ArgType::Fd,
    };
    Message {
        name: m.name.to_owned(),
        args: m.signature.iter().map(arg).collect(),
        since: m.since,
        destructor: m.is_destructor,
        child: m.child_interface.map(|c| c.name.to_owned()),
        kind: Kind::default(),
    }
}

#[cfg(test)]
mod tests {
    use poise_host::rules;
    use poise_host::table::Table;

    use super::*;

    #[test]
    fn the_tables_are_consistent() {
        Table::new(interfaces()).unwrap();
    }

    #[test]
    fn every_rule_names_a_real_message() {
        let known = Table::new(interfaces()).unwrap();
        for (interface, message) in rules::named_messages() {
            let Some(i) = known.get(interface) else {
                // A protocol that Poise does not speak (yet).
                assert_eq!(interface, "zwlr_export_dmabuf_frame_v1");
                continue;
            };
            let found = message.is_empty()
                || i.request(message).is_some()
                || i.event(message).is_some()
                // Newer than the protocol crates.
                || message == "ready2";
            assert!(found, "{interface} has no {message}");
        }
    }
}
