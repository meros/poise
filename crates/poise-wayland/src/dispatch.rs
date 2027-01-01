//! Which protocol objects there are, and the one way from the Wayland library to each of them.
//!
//! The library asks that the host itself handle every interface. [`delegate!`](crate::delegate)
//! writes that for the host, and the two `impl`s at the end of this file are where all requests
//! arrive. Only here is an event handed to the host.

use wayland_server::backend::{ClientId, GlobalId};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::{ClientEvent, ClientHost, Clients};

/// The objects by their names, for this crate and for [`delegate!`](crate::delegate).
pub mod wire {
    pub use crate::own::effect_shape::{
        wlrfx_background_effect_shape_manager_v1, wlrfx_background_effect_shape_v1,
    };
    pub use crate::own::global_shortcuts::{
        poise_global_shortcut_v1, poise_global_shortcuts_manager_v1,
        poise_global_shortcuts_session_v1,
    };
    pub use crate::own::window_view::{poise_window_view_manager_v1, poise_window_view_v1};
    pub use wayland_protocols::ext::background_effect::v1::server::{
        ext_background_effect_manager_v1, ext_background_effect_surface_v1,
    };
    pub use wayland_protocols::ext::data_control::v1::server::{
        ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
        ext_data_control_source_v1,
    };
    pub use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
        ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
    };
    pub use wayland_protocols::ext::idle_notify::v1::server::{
        ext_idle_notification_v1, ext_idle_notifier_v1,
    };
    pub use wayland_protocols::ext::image_capture_source::v1::server::{
        ext_foreign_toplevel_image_capture_source_manager_v1, ext_image_capture_source_v1,
        ext_output_image_capture_source_manager_v1,
    };
    pub use wayland_protocols::ext::image_copy_capture::v1::server::{
        ext_image_copy_capture_cursor_session_v1, ext_image_copy_capture_frame_v1,
        ext_image_copy_capture_manager_v1, ext_image_copy_capture_session_v1,
    };
    pub use wayland_protocols::ext::session_lock::v1::server::{
        ext_session_lock_manager_v1, ext_session_lock_surface_v1, ext_session_lock_v1,
    };
    pub use wayland_protocols::wp::alpha_modifier::v1::server::{
        wp_alpha_modifier_surface_v1, wp_alpha_modifier_v1,
    };
    pub use wayland_protocols::wp::color_management::v1::server::{
        wp_color_management_output_v1, wp_color_management_surface_feedback_v1,
        wp_color_management_surface_v1, wp_color_manager_v1, wp_image_description_creator_icc_v1,
        wp_image_description_creator_params_v1, wp_image_description_info_v1,
        wp_image_description_v1,
    };
    pub use wayland_protocols::wp::color_representation::v1::server::{
        wp_color_representation_manager_v1, wp_color_representation_surface_v1,
    };
    pub use wayland_protocols::wp::content_type::v1::server::{
        wp_content_type_manager_v1, wp_content_type_v1,
    };
    pub use wayland_protocols::wp::fractional_scale::v1::server::{
        wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
    };
    pub use wayland_protocols::wp::idle_inhibit::zv1::server::{
        zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
    };
    pub use wayland_protocols::wp::presentation_time::server::{
        wp_presentation, wp_presentation_feedback,
    };
    pub use wayland_protocols::wp::primary_selection::zv1::server::{
        zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
        zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
    };
    pub use wayland_protocols::wp::security_context::v1::server::{
        wp_security_context_manager_v1, wp_security_context_v1,
    };
    pub use wayland_protocols::wp::tearing_control::v1::server::{
        wp_tearing_control_manager_v1, wp_tearing_control_v1,
    };
    pub use wayland_protocols::xdg::activation::v1::server::{
        xdg_activation_token_v1, xdg_activation_v1,
    };
    pub use wayland_protocols::xdg::decoration::zv1::server::{
        zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
    };
    pub use wayland_protocols::xdg::dialog::v1::server::{xdg_dialog_v1, xdg_wm_dialog_v1};
    pub use wayland_protocols::xdg::shell::server::{
        xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
    };
    pub use wayland_protocols::xdg::toplevel_drag::v1::server::{
        xdg_toplevel_drag_manager_v1, xdg_toplevel_drag_v1,
    };
    pub use wayland_protocols::xdg::xdg_output::zv1::server::{
        zxdg_output_manager_v1, zxdg_output_v1,
    };
    pub use wayland_protocols_wlr::data_control::v1::server::{
        zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1,
        zwlr_data_control_source_v1,
    };
    pub use wayland_protocols_wlr::foreign_toplevel::v1::server::{
        zwlr_foreign_toplevel_handle_v1, zwlr_foreign_toplevel_manager_v1,
    };
    pub use wayland_protocols_wlr::gamma_control::v1::server::{
        zwlr_gamma_control_manager_v1, zwlr_gamma_control_v1,
    };
    pub use wayland_protocols_wlr::layer_shell::v1::server::{
        zwlr_layer_shell_v1, zwlr_layer_surface_v1,
    };
    pub use wayland_protocols_wlr::output_management::v1::server::{
        zwlr_output_configuration_head_v1, zwlr_output_configuration_v1, zwlr_output_head_v1,
        zwlr_output_manager_v1, zwlr_output_mode_v1,
    };
    pub use wayland_protocols_wlr::screencopy::v1::server::{
        zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
    };
    pub use wayland_protocols_wlr::virtual_pointer::v1::server::{
        zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
    };
    pub(crate) use wayland_server::protocol::wl_surface::WlSurface;
    pub use wayland_server::protocol::{
        wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_output,
    };

    pub use ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;
    pub use ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
    pub use ext_data_control_device_v1::ExtDataControlDeviceV1;
    pub use ext_data_control_manager_v1::ExtDataControlManagerV1;
    pub use ext_data_control_offer_v1::ExtDataControlOfferV1;
    pub use ext_data_control_source_v1::ExtDataControlSourceV1;
    pub use ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
    pub use ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
    pub use ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1;
    pub use ext_idle_notification_v1::ExtIdleNotificationV1;
    pub use ext_idle_notifier_v1::ExtIdleNotifierV1;
    pub use ext_image_capture_source_v1::ExtImageCaptureSourceV1;
    pub use ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1;
    pub use ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1;
    pub use ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
    pub use ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1;
    pub use ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
    pub use ext_session_lock_manager_v1::ExtSessionLockManagerV1;
    pub use ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
    pub use ext_session_lock_v1::ExtSessionLockV1;
    pub use poise_global_shortcut_v1::PoiseGlobalShortcutV1;
    pub use poise_global_shortcuts_manager_v1::PoiseGlobalShortcutsManagerV1;
    pub use poise_global_shortcuts_session_v1::PoiseGlobalShortcutsSessionV1;
    pub use poise_window_view_manager_v1::PoiseWindowViewManagerV1;
    pub use poise_window_view_v1::PoiseWindowViewV1;
    pub use wl_data_device::WlDataDevice;
    pub use wl_data_device_manager::WlDataDeviceManager;
    pub use wl_data_offer::WlDataOffer;
    pub use wl_data_source::WlDataSource;
    pub use wl_output::WlOutput;
    pub use wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1;
    pub use wlrfx_background_effect_shape_v1::WlrfxBackgroundEffectShapeV1;
    pub use wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1;
    pub use wp_alpha_modifier_v1::WpAlphaModifierV1;
    pub use wp_color_management_output_v1::WpColorManagementOutputV1;
    pub use wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1;
    pub use wp_color_management_surface_v1::WpColorManagementSurfaceV1;
    pub use wp_color_manager_v1::WpColorManagerV1;
    pub use wp_color_representation_manager_v1::WpColorRepresentationManagerV1;
    pub use wp_color_representation_surface_v1::WpColorRepresentationSurfaceV1;
    pub use wp_content_type_manager_v1::WpContentTypeManagerV1;
    pub use wp_content_type_v1::WpContentTypeV1;
    pub use wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
    pub use wp_fractional_scale_v1::WpFractionalScaleV1;
    pub use wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1;
    pub use wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1;
    pub use wp_image_description_info_v1::WpImageDescriptionInfoV1;
    pub use wp_image_description_v1::WpImageDescriptionV1;
    pub use wp_presentation::WpPresentation;
    pub use wp_presentation_feedback::WpPresentationFeedback;
    pub use wp_security_context_manager_v1::WpSecurityContextManagerV1;
    pub use wp_security_context_v1::WpSecurityContextV1;
    pub use wp_tearing_control_manager_v1::WpTearingControlManagerV1;
    pub use wp_tearing_control_v1::WpTearingControlV1;
    pub use xdg_activation_token_v1::XdgActivationTokenV1;
    pub use xdg_activation_v1::XdgActivationV1;
    pub use xdg_dialog_v1::XdgDialogV1;
    pub use xdg_popup::XdgPopup;
    pub use xdg_positioner::XdgPositioner;
    pub use xdg_surface::XdgSurface;
    pub use xdg_toplevel::XdgToplevel;
    pub use xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1;
    pub use xdg_toplevel_drag_v1::XdgToplevelDragV1;
    pub use xdg_wm_base::XdgWmBase;
    pub use xdg_wm_dialog_v1::XdgWmDialogV1;
    pub use zwlr_data_control_device_v1::ZwlrDataControlDeviceV1;
    pub use zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
    pub use zwlr_data_control_offer_v1::ZwlrDataControlOfferV1;
    pub use zwlr_data_control_source_v1::ZwlrDataControlSourceV1;
    pub use zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1;
    pub use zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;
    pub use zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1;
    pub use zwlr_gamma_control_v1::ZwlrGammaControlV1;
    pub use zwlr_layer_shell_v1::ZwlrLayerShellV1;
    pub use zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;
    pub use zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
    pub use zwlr_output_configuration_v1::ZwlrOutputConfigurationV1;
    pub use zwlr_output_head_v1::ZwlrOutputHeadV1;
    pub use zwlr_output_manager_v1::ZwlrOutputManagerV1;
    pub use zwlr_output_mode_v1::ZwlrOutputModeV1;
    pub use zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1;
    pub use zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;
    pub use zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
    pub use zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;
    pub use zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
    pub use zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
    pub use zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
    pub use zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1;
    pub use zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;
    pub use zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1;
    pub use zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
    pub use zxdg_output_manager_v1::ZxdgOutputManagerV1;
    pub use zxdg_output_v1::ZxdgOutputV1;
    pub use zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
}

/// The data of an object that needs none.
pub type Plain = ();
/// The data of an object that belongs to a surface. The surface may be gone before it.
pub type OfSurface = poise_types::SurfaceId;
/// The data of an object that belongs to a screen, and of its global. The screen may be gone before it.
pub type OfScreen = poise_types::OutputId;
/// The data of an object that its app gave a screen, or none.
pub type MaybeScreen = Option<OfScreen>;
/// The data of an object that belongs to a window. The window may be gone before it.
pub type OfWindow = poise_types::WindowId;
pub use crate::capture::{CaptureId, CaptureSource, OfSession};
pub use crate::color_management::ImageId;
pub use crate::lock::LockId;
/// The data of an `xdg_surface`.
#[derive(Debug)]
pub struct OfXdgSurface {
    /// It may be gone before it.
    pub(crate) surface: poise_types::SurfaceId,
    /// What made it, which hears of most mistakes.
    pub(crate) shell: wire::XdgWmBase,
}
pub use crate::output_management::{HeadMode, HeadName, LayoutHead};
pub use crate::selection::{OfferOf, SourceId};
pub use crate::window_view::OfView;
pub use poise_types::{ShortcutId, ShortcutSession};

/// Writes [`Host`] and [`delegate!`](crate::delegate) from one list. The first `$` is for the macro
/// that it writes.
macro_rules! interfaces {
    (
        $d:tt
        globals { $($global:ident,)* }
        objects { $($object:ident: $data:ident,)* }
    ) => {
        /// A [`ClientHost`] that handles every interface of this crate. `delegate!` makes one.
        pub trait Host:
            ClientHost
            + GlobalDispatch<wire::WlOutput, OfScreen>
            $(+ GlobalDispatch<wire::$global, Audience>)*
            $(+ Dispatch<wire::$object, $data>)*
        {
        }

        impl<H> Host for H where
            H: ClientHost
                + GlobalDispatch<wire::WlOutput, OfScreen>
                $(+ GlobalDispatch<wire::$global, Audience>)*
                $(+ Dispatch<wire::$object, $data>)*
        {
        }

        /// Hands the requests of all protocols of this crate to the [`Clients`](crate::Clients) of
        /// a [`ClientHost`](crate::ClientHost).
        #[macro_export]
        macro_rules! delegate {
            ($d host:ty) => {
                // Each screen has a global of its own.
                $crate::wayland_server::delegate_global_dispatch!($d host: [
                    $crate::dispatch::wire::WlOutput: $crate::dispatch::OfScreen
                ] => $crate::Clients<$d host>);
                $($crate::wayland_server::delegate_global_dispatch!($d host: [
                    $crate::dispatch::wire::$global: $crate::dispatch::Audience
                ] => $crate::Clients<$d host>);)*
                $($crate::wayland_server::delegate_dispatch!($d host: [
                    $crate::dispatch::wire::$object: $crate::dispatch::$data
                ] => $crate::Clients<$d host>);)*
            };
        }
    };
}

interfaces! {
    $
    globals {
        ExtBackgroundEffectManagerV1,
        ExtDataControlManagerV1,
        ExtForeignToplevelImageCaptureSourceManagerV1,
        ExtForeignToplevelListV1,
        ExtIdleNotifierV1,
        ExtImageCopyCaptureManagerV1,
        ExtOutputImageCaptureSourceManagerV1,
        ExtSessionLockManagerV1,
        PoiseGlobalShortcutsManagerV1,
        PoiseWindowViewManagerV1,
        WlDataDeviceManager,
        WlrfxBackgroundEffectShapeManagerV1,
        WpAlphaModifierV1,
        WpColorManagerV1,
        WpColorRepresentationManagerV1,
        WpContentTypeManagerV1,
        WpFractionalScaleManagerV1,
        WpPresentation,
        WpSecurityContextManagerV1,
        WpTearingControlManagerV1,
        XdgActivationV1,
        XdgToplevelDragManagerV1,
        XdgWmBase,
        XdgWmDialogV1,
        ZwlrDataControlManagerV1,
        ZwlrForeignToplevelManagerV1,
        ZwlrGammaControlManagerV1,
        ZwlrLayerShellV1,
        ZwlrOutputManagerV1,
        ZwlrScreencopyManagerV1,
        ZwlrVirtualPointerManagerV1,
        ZwpIdleInhibitManagerV1,
        ZwpPrimarySelectionDeviceManagerV1,
        ZxdgDecorationManagerV1,
        ZxdgOutputManagerV1,
    }
    objects {
        ExtBackgroundEffectManagerV1: Plain,
        ExtBackgroundEffectSurfaceV1: OfSurface,
        ExtDataControlDeviceV1: Plain,
        ExtDataControlManagerV1: Plain,
        ExtDataControlOfferV1: OfferOf,
        ExtDataControlSourceV1: SourceId,
        ExtForeignToplevelHandleV1: OfWindow,
        ExtForeignToplevelImageCaptureSourceManagerV1: Plain,
        ExtForeignToplevelListV1: Plain,
        ExtIdleNotificationV1: Plain,
        ExtIdleNotifierV1: Plain,
        ExtImageCaptureSourceV1: CaptureSource,
        ExtImageCopyCaptureCursorSessionV1: Plain,
        ExtImageCopyCaptureFrameV1: OfSession,
        ExtImageCopyCaptureManagerV1: Plain,
        ExtImageCopyCaptureSessionV1: CaptureId,
        ExtOutputImageCaptureSourceManagerV1: Plain,
        ExtSessionLockManagerV1: Plain,
        ExtSessionLockSurfaceV1: OfSurface,
        ExtSessionLockV1: LockId,
        PoiseGlobalShortcutsManagerV1: Plain,
        PoiseGlobalShortcutsSessionV1: ShortcutSession,
        PoiseGlobalShortcutV1: ShortcutId,
        PoiseWindowViewManagerV1: Plain,
        PoiseWindowViewV1: OfView,
        WlDataDevice: Plain,
        WlDataDeviceManager: Plain,
        WlDataOffer: OfferOf,
        WlDataSource: SourceId,
        WlOutput: OfScreen,
        WlrfxBackgroundEffectShapeManagerV1: Plain,
        WlrfxBackgroundEffectShapeV1: OfSurface,
        WpAlphaModifierSurfaceV1: OfSurface,
        WpAlphaModifierV1: Plain,
        WpColorManagementOutputV1: OfScreen,
        WpColorManagementSurfaceFeedbackV1: OfSurface,
        WpColorManagementSurfaceV1: OfSurface,
        WpColorManagerV1: Plain,
        WpColorRepresentationManagerV1: Plain,
        WpColorRepresentationSurfaceV1: OfSurface,
        WpContentTypeManagerV1: Plain,
        WpContentTypeV1: OfSurface,
        WpFractionalScaleManagerV1: Plain,
        WpFractionalScaleV1: OfSurface,
        WpImageDescriptionCreatorIccV1: Plain,
        WpImageDescriptionCreatorParamsV1: Plain,
        WpImageDescriptionInfoV1: Plain,
        WpImageDescriptionV1: ImageId,
        WpPresentation: Plain,
        WpPresentationFeedback: Plain,
        WpSecurityContextManagerV1: Plain,
        WpSecurityContextV1: Plain,
        WpTearingControlManagerV1: Plain,
        WpTearingControlV1: OfSurface,
        XdgActivationTokenV1: Plain,
        XdgActivationV1: Plain,
        XdgDialogV1: OfSurface,
        XdgPopup: OfSurface,
        XdgPositioner: Plain,
        XdgSurface: OfXdgSurface,
        XdgToplevel: OfSurface,
        XdgToplevelDragManagerV1: Plain,
        XdgToplevelDragV1: SourceId,
        XdgWmBase: Plain,
        XdgWmDialogV1: Plain,
        ZwlrDataControlDeviceV1: Plain,
        ZwlrDataControlManagerV1: Plain,
        ZwlrDataControlOfferV1: OfferOf,
        ZwlrDataControlSourceV1: SourceId,
        ZwlrForeignToplevelHandleV1: OfWindow,
        ZwlrForeignToplevelManagerV1: Plain,
        ZwlrGammaControlManagerV1: Plain,
        ZwlrGammaControlV1: OfScreen,
        ZwlrLayerShellV1: Plain,
        ZwlrLayerSurfaceV1: OfSurface,
        ZwlrOutputConfigurationHeadV1: LayoutHead,
        ZwlrOutputConfigurationV1: Plain,
        ZwlrOutputHeadV1: HeadName,
        ZwlrOutputManagerV1: Plain,
        ZwlrOutputModeV1: HeadMode,
        ZwlrScreencopyFrameV1: CaptureId,
        ZwlrScreencopyManagerV1: Plain,
        ZwlrVirtualPointerManagerV1: Plain,
        ZwlrVirtualPointerV1: MaybeScreen,
        ZwpIdleInhibitManagerV1: Plain,
        ZwpIdleInhibitorV1: Plain,
        ZwpPrimarySelectionDeviceManagerV1: Plain,
        ZwpPrimarySelectionDeviceV1: Plain,
        ZwpPrimarySelectionOfferV1: OfferOf,
        ZwpPrimarySelectionSourceV1: SourceId,
        ZxdgDecorationManagerV1: Plain,
        ZxdgOutputManagerV1: Plain,
        ZxdgOutputV1: OfScreen,
        ZxdgToplevelDecorationV1: OfSurface,
    }
}

/// One kind of protocol object: what its requests do.
///
/// `H` appears only here, at the border: what a protocol keeps, and what it works out, knows of no
/// host.
pub trait Interface: Resource + 'static {
    /// What stays the same as long as the object lives.
    type Data: Send + Sync + 'static;

    /// The app sent `request`. What is returned is handed to the host next.
    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent>;

    /// The object is gone: destroyed, or its app is. Called once for each.
    fn gone<H: Host>(
        _clients: &mut Clients<H>,
        _object: &Self,
        _data: &Self::Data,
    ) -> Option<ClientEvent> {
        None
    }
}

/// An interface that apps find by themselves.
pub trait Global: Interface<Data = Plain> {
    /// The newest version that Poise speaks. A live switch counts on it not going down.
    const VERSION: u32;

    /// Who may see it.
    const AUDIENCE: Audience = Audience::All;

    /// An app has it now.
    fn bound<H: Host>(_clients: &mut Clients<H>, _object: &Self) {}
}

/// A request, and what there is to answer it with.
pub struct Call<'a, I: Interface, H> {
    pub clients: &'a mut Clients<H>,
    pub now_ms: u64,
    pub client: &'a Client,
    pub object: &'a I,
    pub data: &'a I::Data,
}

/// Which apps see a global.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    All,
    /// Those that [`ClientHost::trusts`]: no app in a sandbox.
    Trusted,
}

/// Announces the globals.
pub(crate) fn announce<I: Global, H>(display: &DisplayHandle) -> GlobalId
where
    H: GlobalDispatch<I, Audience> + 'static,
{
    display.create_global::<H, I, Audience>(I::VERSION, I::AUDIENCE)
}

impl<I, H> GlobalDispatch<I, Audience, H> for Clients<H>
where
    I: Global,
    H: Host + GlobalDispatch<I, Audience> + Dispatch<I, Plain>,
{
    fn bind(
        host: &mut H,
        _: &DisplayHandle,
        _: &Client,
        object: New<I>,
        _: &Audience,
        new: &mut DataInit<'_, H>,
    ) {
        let object = new.init(object, ());
        I::bound(host.clients(), &object);
    }

    fn can_view(client: Client, audience: &Audience) -> bool {
        match audience {
            Audience::All => true,
            Audience::Trusted => H::trusts(&client),
        }
    }
}

impl<I, H> Dispatch<I, I::Data, H> for Clients<H>
where
    I: Interface,
    H: Host + Dispatch<I, I::Data>,
{
    fn request(
        host: &mut H,
        client: &Client,
        object: &I,
        request: I::Request,
        data: &I::Data,
        _: &DisplayHandle,
        new: &mut DataInit<'_, H>,
    ) {
        let now_ms = host.now_ms();
        let call = Call {
            clients: host.clients(),
            now_ms,
            client,
            object,
            data,
        };
        if let Some(event) = I::request(call, request, new) {
            host.client_event(event);
        }
    }

    fn destroyed(host: &mut H, _: ClientId, object: &I, data: &I::Data) {
        if let Some(event) = I::gone(host.clients(), object, data) {
            host.client_event(event);
        }
    }
}
