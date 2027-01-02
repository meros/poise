//! The list of the protocols: a line for each. All that has to know which there are is made from it.

use std::marker::PhantomData;

use poise_types::OutputId;
use wayland_server::backend::GlobalId;
use wayland_server::backend::protocol::Interface as WaylandInterface;
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{DisplayHandle, Resource};

// The files that the list names.
#[allow(clippy::wildcard_imports)]
use crate::{seat::*, *};

use crate::comeback::Comeback;
use crate::dispatch::Host;
use crate::screens::Screens;

/// What Poise holds for an app that does not read, before it closes the connection. As much as
/// `poise-host` holds (`poise_host::app::MAX_BACKLOG`), which reads for the apps when it is there.
/// The library's 4 KiB had Poise close apps that were busy for a moment.
const UNREAD_BYTES: usize = 16 * 1024 * 1024;

/// The state of a protocol that keeps something for each screen.
pub(crate) trait ForEachScreen {
    fn screen_came(&mut self, _: OutputId) {}
    /// It was `old`. The apps have not heard yet what is new of the screen itself.
    fn screen_changed(&mut self, _now: &ScreenInfo, _old: &ScreenInfo) {}
    fn screen_gone(&mut self, screen: OutputId);
    /// An app has the global of `screen` now, as `object`.
    fn screen_bound(&mut self, _screen: OutputId, _object: &WlOutput) {}
}

/// A line is the file of the protocol, its globals, and what it keeps: the field of [`Clients`] and its type.
/// What apps get from another protocol has no global.
/// `for each screen` is for those that are [`ForEachScreen`].
macro_rules! protocols {
    (
        $(
            $file:ident { $($global:ident),* }
            $(keeps $field:ident: $state:ident $($screen:ident)*)?;
        )*
        + of the copy { $($copy:path,)* }
    ) => {
        /// Every protocol object of the apps, and its state.
        ///
        /// `H` is the host: a command that makes an object (an offer, a tablet) has to say who handles the
        /// requests of it.
        #[derive(Debug)]
        pub struct Clients<H> {
            /// Until #292, where the host still handles surfaces itself.
            pub surfaces: Surfaces,
            pub(crate) screens: Screens,
            pub(crate) comeback: Comeback,
            $($(pub(crate) $field: $file::$state,)?)*
            pub(crate) display: DisplayHandle,
            host: PhantomData<fn(&mut H)>,
        }

        /// A global that the host may offer to the apps, by the name of its interface.
        ///
        /// The screens are not here: each has a global of its own from [`Clients::set_screens`].
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Offer {
            $($($global,)*)*
        }

        impl Offer {
            pub const ALL: &[Self] = &[$($(Self::$global,)*)*];

            fn interface(self) -> &'static WaylandInterface {
                match self {
                    $($(Self::$global => $file::wire::$global::interface(),)*)*
                }
            }

            fn announce<H: Host>(self, display: &DisplayHandle) -> GlobalId {
                match self {
                    $($(Self::$global => H::announce::<$file::wire::$global>(display),)*)*
                }
            }
        }

        impl<H: Host> Clients<H> {
            /// Announce `offers` on `display`. Call it before the first app connects.
            ///
            /// What is not offered has no objects, and the commands for it find nobody to tell.
            #[must_use]
            pub fn new(display: &DisplayHandle, offers: &[Offer]) -> Self {
                display
                    .backend_handle()
                    .set_default_max_buffer_size(UNREAD_BYTES);
                // Apps see them in this order, whatever that of the list is.
                let mut offers = offers.to_vec();
                offers.sort_by_key(|offer| offer.interface().name);
                offers.dedup();
                for offer in offers {
                    offer.announce::<H>(display);
                }
                Self {
                    surfaces: Surfaces::default(),
                    screens: Screens::default(),
                    comeback: Comeback::default(),
                    $($($field: Default::default(),)?)*
                    display: display.clone(),
                    host: PhantomData,
                }
            }
        }

        impl<H> Clients<H> {
            pub(crate) fn screen_came(&mut self, screen: OutputId) {
                $($(protocols!(@ $($screen)* { self.$field.screen_came(screen) });)?)*
            }

            pub(crate) fn screen_changed(&mut self, old: &ScreenInfo) {
                let Some(now) = self.screens.info(old.id) else {
                    return;
                };
                $($(protocols!(@ $($screen)* { self.$field.screen_changed(now, old) });)?)*
            }

            pub(crate) fn screen_gone(&mut self, screen: OutputId) {
                $($(protocols!(@ $($screen)* { self.$field.screen_gone(screen) });)?)*
            }

            pub(crate) fn screen_bound(&mut self, screen: OutputId, object: &WlOutput) {
                $($(protocols!(@ $($screen)* { self.$field.screen_bound(screen, object) });)?)*
            }
        }

        /// The interface of every global of Poise, at the newest version that the protocol crates know,
        /// also of those that the copy of Smithay still has.
        ///
        /// `poise-host` relays and replays what follows from it. A global that is missing here is hidden
        /// from apps by the host, and fails a test in `poise-harness`.
        #[must_use]
        pub fn globals() -> Vec<&'static WaylandInterface> {
            let copy = [$({
                use $copy as Global;
                Global::interface()
            },)*];
            let own = Offer::ALL.iter().map(|offer| offer.interface());
            own.chain(copy).collect()
        }
    };
    (@ for each screen $told:block) => { $told };
    (@ $told:block) => {};
}

protocols! {
    activation { XdgActivationV1 } keeps activation: Activation;
    alpha_modifier { WpAlphaModifierV1 };
    background_effect { ExtBackgroundEffectManagerV1 };
    capture {
        ExtForeignToplevelImageCaptureSourceManagerV1,
        ExtImageCopyCaptureManagerV1,
        ExtOutputImageCaptureSourceManagerV1,
        ZwlrScreencopyManagerV1
    } keeps captures: Captures;
    color_management { WpColorManagerV1 } keeps colors: Colors for each screen;
    color_representation { WpColorRepresentationManagerV1 };
    content_type { WpContentTypeManagerV1 };
    cursor_shape { WpCursorShapeManagerV1 };
    effect_shape { WlrfxBackgroundEffectShapeManagerV1 };
    fractional_scale { WpFractionalScaleManagerV1 };
    gamma_control { ZwlrGammaControlManagerV1 } keeps gammas: Gammas for each screen;
    global_shortcuts { PoiseGlobalShortcutsManagerV1 } keeps shortcuts: Shortcuts;
    idle_inhibit { ZwpIdleInhibitManagerV1 } keeps inhibitors: Inhibitors;
    idle_notify { ExtIdleNotifierV1 } keeps idle_notify: IdleNotify;
    input_method { ZwpInputMethodManagerV2 } keeps input_method: InputMethod;
    keyboard { } keeps keyboard: Keyboard;
    lock { ExtSessionLockManagerV1 } keeps locks: Locks;
    output_management { ZwlrOutputManagerV1 } keeps output_management: OutputManagement;
    output_power { ZwlrOutputPowerManagerV1 } keeps output_powers: Powers for each screen;
    pen { ZwpTabletManagerV2 } keeps pens: Pens;
    presentation { WpPresentation } keeps feedbacks: Feedbacks;
    screens { ZxdgOutputManagerV1 };
    security_context { WpSecurityContextManagerV1 } keeps sandboxes: Sandboxes;
    selection {
        ExtDataControlManagerV1,
        WlDataDeviceManager,
        XdgToplevelDragManagerV1,
        ZwlrDataControlManagerV1,
        ZwpPrimarySelectionDeviceManagerV1
    } keeps selections: Selections;
    server_decoration { OrgKdeKwinServerDecorationManager } keeps decorations: Decorations;
    shell {
        XdgWmBase,
        XdgWmDialogV1,
        ZwlrLayerShellV1,
        ZxdgDecorationManagerV1
    } keeps shells: Shells;
    shortcuts_inhibit { ZwpKeyboardShortcutsInhibitManagerV1 } keeps shortcut_askers: ShortcutAskers;
    tearing_control { WpTearingControlManagerV1 };
    text_input { ZwpTextInputManagerV3 } keeps text_fields: TextFields;
    virtual_pointer { ZwlrVirtualPointerManagerV1 } keeps virtual_pointers: VirtualPointers;
    window_control { ZwlrForeignToplevelManagerV1 } keeps window_control: WindowControl;
    window_list { ExtForeignToplevelListV1 } keeps window_list: WindowList;
    window_view { PoiseWindowViewManagerV1 } keeps views: Views;
    workspaces { ExtWorkspaceManagerV1 } keeps workspaces: Workspaces for each screen;

    // The host announces these itself. A step of #265 that takes one over makes it a line above.
    + of the copy {
        wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
        wayland_protocols::wp::pointer_constraints::zv1::server::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
        wayland_protocols::wp::pointer_gestures::zv1::server::zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        wayland_protocols::wp::relative_pointer::zv1::server::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
        wayland_protocols::wp::viewporter::server::wp_viewporter::WpViewporter,
        wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        wayland_server::protocol::wl_compositor::WlCompositor,
        // Ours, but there is one for each screen.
        wayland_server::protocol::wl_output::WlOutput,
        wayland_server::protocol::wl_seat::WlSeat,
        wayland_server::protocol::wl_shm::WlShm,
        wayland_server::protocol::wl_subcompositor::WlSubcompositor,
    }
}
