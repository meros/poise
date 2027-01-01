//! [`Clients`], and who has one.

use std::marker::PhantomData;

use wayland_server::{Client, DisplayHandle};

use crate::activation::Activation;
use crate::capture::Captures;
use crate::color_management::Colors;
use crate::comeback::Comeback;
use crate::dispatch::{Host, announce, wire};
use crate::gamma_control::Gammas;
use crate::global_shortcuts::Shortcuts;
use crate::idle_inhibit::Inhibitors;
use crate::idle_notify::IdleNotify;
use crate::lock::Locks;
use crate::output_management::OutputManagement;
use crate::screens::Screens;
use crate::security_context::Sandboxes;
use crate::selection::Selections;
use crate::shell::Shells;
use crate::virtual_pointer::VirtualPointers;
use crate::window_control::WindowControl;
use crate::window_list::WindowList;
use crate::window_view::Views;
use crate::{ClientEvent, Surfaces};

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
    pub(crate) virtual_pointers: VirtualPointers,
    pub(crate) views: Views,
    pub(crate) window_control: WindowControl,
    pub(crate) window_list: WindowList,
    pub(crate) shells: Shells,
    pub(crate) locks: Locks,
    pub(crate) selections: Selections,
    pub(crate) comeback: Comeback,
    /// How many wait to hear that a picture was shown. Every frame asks, and mostly nobody does.
    pub(crate) feedbacks: usize,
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
        announce::<wire::ExtBackgroundEffectManagerV1, H>(display);
        announce::<wire::ExtDataControlManagerV1, H>(display);
        announce::<wire::ExtForeignToplevelImageCaptureSourceManagerV1, H>(display);
        announce::<wire::ExtForeignToplevelListV1, H>(display);
        announce::<wire::ExtIdleNotifierV1, H>(display);
        announce::<wire::ExtImageCopyCaptureManagerV1, H>(display);
        announce::<wire::ExtOutputImageCaptureSourceManagerV1, H>(display);
        announce::<wire::ExtSessionLockManagerV1, H>(display);
        announce::<wire::PoiseGlobalShortcutsManagerV1, H>(display);
        announce::<wire::PoiseWindowViewManagerV1, H>(display);
        announce::<wire::WlDataDeviceManager, H>(display);
        announce::<wire::WlrfxBackgroundEffectShapeManagerV1, H>(display);
        announce::<wire::WpAlphaModifierV1, H>(display);
        announce::<wire::WpColorManagerV1, H>(display);
        announce::<wire::WpColorRepresentationManagerV1, H>(display);
        announce::<wire::WpContentTypeManagerV1, H>(display);
        announce::<wire::WpFractionalScaleManagerV1, H>(display);
        announce::<wire::WpPresentation, H>(display);
        announce::<wire::WpSecurityContextManagerV1, H>(display);
        announce::<wire::WpTearingControlManagerV1, H>(display);
        announce::<wire::XdgActivationV1, H>(display);
        announce::<wire::XdgToplevelDragManagerV1, H>(display);
        announce::<wire::XdgWmBase, H>(display);
        announce::<wire::XdgWmDialogV1, H>(display);
        announce::<wire::ZwlrDataControlManagerV1, H>(display);
        announce::<wire::ZwlrForeignToplevelManagerV1, H>(display);
        announce::<wire::ZwlrGammaControlManagerV1, H>(display);
        announce::<wire::ZwlrLayerShellV1, H>(display);
        announce::<wire::ZwlrOutputManagerV1, H>(display);
        announce::<wire::ZwlrScreencopyManagerV1, H>(display);
        announce::<wire::ZwlrVirtualPointerManagerV1, H>(display);
        announce::<wire::ZwpIdleInhibitManagerV1, H>(display);
        announce::<wire::ZwpPrimarySelectionDeviceManagerV1, H>(display);
        announce::<wire::ZxdgDecorationManagerV1, H>(display);
        announce::<wire::ZxdgOutputManagerV1, H>(display);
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
            virtual_pointers: VirtualPointers::default(),
            views: Views::default(),
            window_control: WindowControl::default(),
            window_list: WindowList::default(),
            shells: Shells::default(),
            locks: Locks::default(),
            selections: Selections::default(),
            comeback: Comeback::default(),
            feedbacks: 0,
            display: display.clone(),
            host: PhantomData,
        }
    }
}
