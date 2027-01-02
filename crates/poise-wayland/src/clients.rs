//! [`Clients`], and who has one.

use std::marker::PhantomData;

use wayland_server::{Client, DisplayHandle};

use crate::activation::Activation;
use crate::capture::Captures;
use crate::color_management::Colors;
use crate::comeback::Comeback;
use crate::dispatch::Host;
use crate::gamma_control::Gammas;
use crate::global_shortcuts::Shortcuts;
use crate::idle_inhibit::Inhibitors;
use crate::idle_notify::IdleNotify;
use crate::lock::Locks;
use crate::output_management::OutputManagement;
use crate::presentation::Feedbacks;
use crate::screens::{News, Screens};
use crate::seat::pen::{self, Pens};
use crate::security_context::Sandboxes;
use crate::selection::Selections;
use crate::shell::Shells;
use crate::shortcuts_inhibit::ShortcutAskers;
use crate::virtual_pointer::VirtualPointers;
use crate::window_control::WindowControl;
use crate::window_list::WindowList;
use crate::window_view::Views;
use crate::{ClientEvent, ScreenInfo, Surfaces};
use crate::{
    activation, alpha_modifier, background_effect, capture, color_management, color_representation,
    content_type, cursor_shape, effect_shape, fractional_scale, gamma_control, global_shortcuts,
    idle_inhibit, idle_notify, lock, output_management, presentation, screens, security_context,
    selection, shell, shortcuts_inhibit, tearing_control, virtual_pointer, window_control,
    window_list, window_view,
};

/// What Poise holds for an app that does not read, before it closes the connection. As much as
/// `poise-host` holds (`poise_host::app::MAX_BACKLOG`), which reads for the apps when it is there.
/// The library's 4 KiB had Poise close apps that were busy for a moment.
const UNREAD_BYTES: usize = 16 * 1024 * 1024;

/// Who has the [`Clients`] and hears of what the apps do: Poise, or the host of a test.
///
/// It is also what the Wayland library hands to every request. [`delegate!`](crate::delegate) says
/// so for all protocols of this crate.
pub trait ClientHost: Sized + 'static {
    fn clients(&mut self) -> &mut Clients<Self>;

    /// The host's clock. Every time that a command takes is of the same one.
    fn now_ms(&self) -> u64;

    /// Whether `client` may see what is not for apps in a sandbox.
    fn trusts(client: &Client) -> bool;

    /// An app did something. Commands to [`Self::clients`] may be given in here.
    fn client_event(&mut self, event: ClientEvent);
}

/// Every protocol object of the apps, and its state.
///
/// `H` is the host: a command that makes an object (an offer, a tablet) has to say who handles the
/// requests of it.
#[derive(Debug)]
pub struct Clients<H> {
    /// Until #292, where the host still handles surfaces itself.
    pub surfaces: Surfaces,
    pub(crate) activation: Activation,
    pub(crate) idle_notify: IdleNotify,
    pub(crate) inhibitors: Inhibitors,
    pub(crate) sandboxes: Sandboxes,
    pub(crate) screens: Screens,
    pub(crate) output_management: OutputManagement,
    pub(crate) gammas: Gammas,
    pub(crate) captures: Captures,
    pub(crate) colors: Colors,
    pub(crate) shortcuts: Shortcuts,
    pub(crate) pens: Pens,
    pub(crate) shortcut_askers: ShortcutAskers,
    pub(crate) virtual_pointers: VirtualPointers,
    pub(crate) views: Views,
    pub(crate) window_control: WindowControl,
    pub(crate) window_list: WindowList,
    pub(crate) shells: Shells,
    pub(crate) locks: Locks,
    pub(crate) selections: Selections,
    pub(crate) comeback: Comeback,
    pub(crate) feedbacks: Feedbacks,
    pub(crate) display: DisplayHandle,
    host: PhantomData<fn(&mut H)>,
}

impl<H: Host> Clients<H> {
    /// Announce the protocols on `display`. Call it before the first app connects.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        display
            .backend_handle()
            .set_default_max_buffer_size(UNREAD_BYTES);
        H::announce::<background_effect::wire::ExtBackgroundEffectManagerV1>(display);
        H::announce::<selection::wire::ExtDataControlManagerV1>(display);
        H::announce::<capture::wire::ExtForeignToplevelImageCaptureSourceManagerV1>(display);
        H::announce::<window_list::wire::ExtForeignToplevelListV1>(display);
        H::announce::<idle_notify::wire::ExtIdleNotifierV1>(display);
        H::announce::<capture::wire::ExtImageCopyCaptureManagerV1>(display);
        H::announce::<capture::wire::ExtOutputImageCaptureSourceManagerV1>(display);
        H::announce::<lock::wire::ExtSessionLockManagerV1>(display);
        H::announce::<global_shortcuts::wire::PoiseGlobalShortcutsManagerV1>(display);
        H::announce::<window_view::wire::PoiseWindowViewManagerV1>(display);
        H::announce::<selection::wire::WlDataDeviceManager>(display);
        H::announce::<effect_shape::wire::WlrfxBackgroundEffectShapeManagerV1>(display);
        H::announce::<alpha_modifier::wire::WpAlphaModifierV1>(display);
        H::announce::<color_management::wire::WpColorManagerV1>(display);
        H::announce::<color_representation::wire::WpColorRepresentationManagerV1>(display);
        H::announce::<content_type::wire::WpContentTypeManagerV1>(display);
        H::announce::<cursor_shape::wire::WpCursorShapeManagerV1>(display);
        H::announce::<fractional_scale::wire::WpFractionalScaleManagerV1>(display);
        H::announce::<presentation::wire::WpPresentation>(display);
        H::announce::<security_context::wire::WpSecurityContextManagerV1>(display);
        H::announce::<tearing_control::wire::WpTearingControlManagerV1>(display);
        H::announce::<activation::wire::XdgActivationV1>(display);
        H::announce::<selection::wire::XdgToplevelDragManagerV1>(display);
        H::announce::<shell::wire::XdgWmBase>(display);
        H::announce::<shell::wire::XdgWmDialogV1>(display);
        H::announce::<selection::wire::ZwlrDataControlManagerV1>(display);
        H::announce::<window_control::wire::ZwlrForeignToplevelManagerV1>(display);
        H::announce::<gamma_control::wire::ZwlrGammaControlManagerV1>(display);
        H::announce::<shell::wire::ZwlrLayerShellV1>(display);
        H::announce::<output_management::wire::ZwlrOutputManagerV1>(display);
        H::announce::<capture::wire::ZwlrScreencopyManagerV1>(display);
        H::announce::<virtual_pointer::wire::ZwlrVirtualPointerManagerV1>(display);
        H::announce::<idle_inhibit::wire::ZwpIdleInhibitManagerV1>(display);
        H::announce::<shortcuts_inhibit::wire::ZwpKeyboardShortcutsInhibitManagerV1>(display);
        H::announce::<selection::wire::ZwpPrimarySelectionDeviceManagerV1>(display);
        H::announce::<pen::wire::ZwpTabletManagerV2>(display);
        H::announce::<shell::wire::ZxdgDecorationManagerV1>(display);
        H::announce::<screens::wire::ZxdgOutputManagerV1>(display);
        Self {
            surfaces: Surfaces::default(),
            activation: Activation::default(),
            idle_notify: IdleNotify::default(),
            inhibitors: Inhibitors::default(),
            sandboxes: Sandboxes::default(),
            screens: Screens::default(),
            output_management: OutputManagement::default(),
            gammas: Gammas::default(),
            captures: Captures::default(),
            colors: Colors::default(),
            shortcuts: Shortcuts::default(),
            pens: Pens::default(),
            shortcut_askers: ShortcutAskers::default(),
            virtual_pointers: VirtualPointers::default(),
            views: Views::default(),
            window_control: WindowControl::default(),
            window_list: WindowList::default(),
            shells: Shells::default(),
            locks: Locks::default(),
            selections: Selections::default(),
            comeback: Comeback::default(),
            feedbacks: Feedbacks::default(),
            display: display.clone(),
            host: PhantomData,
        }
    }

    /// These are the screens now. Apps hear what is new, what is different and what is gone, each
    /// screen in one piece.
    ///
    /// The screens know of no protocol. Those that have something for each are told here, and only here.
    pub fn set_screens(&mut self, now: Vec<ScreenInfo>, now_ms: u64) {
        let (screens, display) = (&mut self.screens, &self.display);
        for id in screens.not_in(&now) {
            screens.remove::<H>(display, &mut self.surfaces, id, now_ms);
            self.gammas.fail(id);
            self.colors.remove_screen(id);
        }
        screens.end_late::<H>(display, now_ms);
        for info in now {
            let id = info.id;
            match screens.put::<H>(display, info) {
                News::Same => {}
                News::Came => self.colors.add_screen(id),
                News::Changed(old) => {
                    if screens.info(id).is_some_and(|now| now.colors != old.colors) {
                        self.colors.screen_changed(id);
                    }
                    screens.say_changes(id, old);
                }
            }
        }
    }
}
