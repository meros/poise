//! The protocols that a case can speak by name: what compositors offer to apps, and Poise's own.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use poise_wire::describe;
use poise_wire::table::Table;
use poise_wire::wire::Arg;
use wayland_backend::protocol::{ArgumentType, Interface};
use wayland_client::Proxy;
use wayland_client::protocol as core;
use wayland_protocols::ext;
use wayland_protocols::wp;
use wayland_protocols::xdg;
use wayland_protocols_misc as misc;
use wayland_protocols_wlr as wlr;

/// The client code for a protocol whose XML is in `poise-wayland/protocols/`.
macro_rules! from_xml {
    ($module:ident, $xml:literal) => {
        mod $module {
            #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
            #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
            #![allow(missing_docs, clippy::all)]

            use wayland_client;
            use wayland_client::protocol::*;

            pub mod __interfaces {
                use wayland_client::backend as wayland_backend;
                use wayland_client::protocol::__interfaces::*;
                wayland_scanner::generate_interfaces!($xml);
            }
            use self::__interfaces::*;

            wayland_scanner::generate_client_code!($xml);
        }
    };
}

from_xml!(
    effect_shape,
    "../poise-wayland/protocols/wlrfx-background-effect-shape-v1.xml"
);
from_xml!(
    window_view,
    "../poise-wayland/protocols/poise-window-view-v1.xml"
);
from_xml!(
    global_shortcuts,
    "../poise-wayland/protocols/poise-global-shortcuts-v1.xml"
);

/// The interface of every global that a case may ask for. The rest follows from those.
macro_rules! globals {
    ($($path:path),* $(,)?) => {
        fn globals() -> Vec<&'static Interface> {
            vec![$({
                use $path as Global;
                Global::interface()
            }),*]
        }
    };
}

globals![
    core::wl_compositor::WlCompositor,
    core::wl_subcompositor::WlSubcompositor,
    core::wl_shm::WlShm,
    core::wl_output::WlOutput,
    core::wl_seat::WlSeat,
    core::wl_data_device_manager::WlDataDeviceManager,
    xdg::shell::client::xdg_wm_base::XdgWmBase,
    xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
    xdg::toplevel_drag::v1::client::xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1,
    xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
    xdg::toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1,
    xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
    xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1,
    xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2,
    xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2,
    xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1,
    wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1,
    wp::color_management::v1::client::wp_color_manager_v1::WpColorManagerV1,
    wp::color_representation::v1::client::wp_color_representation_manager_v1::WpColorRepresentationManagerV1,
    wp::commit_timing::v1::client::wp_commit_timing_manager_v1::WpCommitTimingManagerV1,
    wp::content_type::v1::client::wp_content_type_manager_v1::WpContentTypeManagerV1,
    wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    wp::fifo::v1::client::wp_fifo_manager_v1::WpFifoManagerV1,
    wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
    wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
    wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1,
    wp::presentation_time::client::wp_presentation::WpPresentation,
    wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
    wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2,
    wp::tearing_control::v1::client::wp_tearing_control_manager_v1::WpTearingControlManagerV1,
    wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    wp::viewporter::client::wp_viewporter::WpViewporter,
    ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
    ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
    ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1,
    ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext::workspace::v1::client::ext_workspace_manager_v1::ExtWorkspaceManagerV1,
    misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    misc::server_decoration::client::org_kde_kwin_server_decoration_manager::OrgKdeKwinServerDecorationManager,
    wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
    wlr::gamma_control::v1::client::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1,
    wlr::output_management::v1::client::zwlr_output_manager_v1::ZwlrOutputManagerV1,
    wlr::output_power_management::v1::client::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    effect_shape::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1,
    window_view::poise_window_view_manager_v1::PoiseWindowViewManagerV1,
    global_shortcuts::poise_global_shortcuts_manager_v1::PoiseGlobalShortcutsManagerV1,
];

fn known() -> &'static BTreeMap<&'static str, &'static Interface> {
    static KNOWN: OnceLock<BTreeMap<&'static str, &'static Interface>> = OnceLock::new();
    KNOWN.get_or_init(|| describe::reachable(globals()))
}

/// The newest version of `interface` that a case can speak, if any.
#[must_use]
pub fn version(interface: &str) -> Option<u32> {
    known().get(interface).map(|i| i.version)
}

/// Tables of every protocol here.
///
/// # Panics
/// The protocol crates contradict themselves.
#[must_use]
pub fn table() -> Table {
    let all = known().values().map(|i| describe::interface(i)).collect();
    Table::new(all).expect("protocol tables")
}

/// The arguments of a message as a person reads them. The wire has no names for them.
#[must_use]
pub fn show(interface: &str, request: bool, message: &str, args: &[Arg]) -> String {
    let types = known().get(interface).and_then(|i| {
        let mut all = if request { i.requests } else { i.events }.iter();
        all.find(|m| m.name == message).map(|m| m.signature)
    });
    let one = |(i, arg): (usize, &Arg)| match (arg, types.and_then(|t| t.get(i))) {
        (Arg::Word(w), Some(ArgumentType::Int)) => (*w as i32).to_string(),
        (Arg::Word(w), Some(ArgumentType::Fixed)) => {
            format!("{:.1}", f64::from(*w as i32) / 256.0)
        }
        (Arg::Word(w), _) => w.to_string(),
        (Arg::Str(None), _) | (Arg::Object(0), _) => "none".into(),
        (Arg::Str(Some(s)), _) => {
            let text = String::from_utf8_lossy(s);
            let short: String = text.chars().take(60).collect();
            let more = if short.len() < text.len() { "…" } else { "" };
            format!("\"{short}{more}\"")
        }
        (Arg::Array(a), _) if a.len() % 4 == 0 && a.len() <= 64 => {
            let words = a.chunks_exact(4);
            let words = words.map(|w| u32::from_ne_bytes([w[0], w[1], w[2], w[3]]).to_string());
            let words: Vec<_> = words.collect();
            format!("[{}]", words.join(" "))
        }
        (Arg::Array(a), _) => format!("[{} bytes]", a.len()),
        (Arg::Fd(_), _) => "a file".into(),
        (Arg::Object(id) | Arg::NewId(id), _) => format!("#{id}"),
    };
    let all: Vec<_> = args.iter().enumerate().map(one).collect();
    all.join(", ")
}
