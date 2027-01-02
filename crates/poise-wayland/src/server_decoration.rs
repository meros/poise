//! `org_kde_kwin_server_decoration_manager`: who draws the title bar of a window, for apps that do not
//! know `xdg-decoration`, such as all of GTK.
//!
//! The two protocols ask the host the same question, and the host gives both the same answer
//! ([`Clients::tell_title_bar`]).

use std::collections::BTreeMap;

use poise_types::SurfaceId;
use wayland_server::DataInit;

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::{ClientEvent, Clients, TitleBar, TitleBarWish, ToplevelAct, ToplevelEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_misc::server_decoration::server::{
        org_kde_kwin_server_decoration::{self, Mode, OrgKdeKwinServerDecoration},
        org_kde_kwin_server_decoration_manager::{self, OrgKdeKwinServerDecorationManager},
    };
}

use wire::Mode;

/// What apps said of the title bars of their surfaces. A surface may not be a window yet, or stop being
/// one and come back: what was said of it stays.
#[derive(Debug, Default)]
pub(crate) struct Decorations(BTreeMap<SurfaceId, Decoration>);

#[derive(Debug, Default)]
struct Decoration {
    objects: Vec<wire::OrgKdeKwinServerDecoration>,
    /// `None`: the app leaves it to the host.
    asked: Option<Mode>,
    /// What the app was told since it asked last.
    told: Option<Mode>,
}

impl Decoration {
    const fn wish(&self) -> TitleBarWish {
        match self.asked {
            None => TitleBarWish::Open,
            Some(Mode::Server) => TitleBarWish::Drawn(TitleBar::Host),
            // `None` is a window that is to have no bar at all.
            Some(_) => TitleBarWish::Drawn(TitleBar::App),
        }
    }

    fn tell(&mut self, by: TitleBar) {
        let mode = match by {
            TitleBar::Host => Mode::Server,
            TitleBar::App if self.asked == Some(Mode::None) => Mode::None,
            TitleBar::App => Mode::Client,
        };
        if self.told.replace(mode) != Some(mode) {
            for object in &self.objects {
                object.mode(mode);
            }
        }
    }
}

impl<H> Clients<H> {
    /// What the app of `surface` said with this protocol, maybe before it was a window.
    #[must_use]
    pub fn title_bar_wish(&self, surface: SurfaceId) -> Option<TitleBarWish> {
        Some(self.decorations.0.get(&surface)?.wish())
    }

    /// The title bar of `surface` is drawn by this one, whichever protocol asked.
    pub fn tell_title_bar(&mut self, surface: SurfaceId, by: TitleBar) {
        if let Some(decoration) = self.decorations.0.get_mut(&surface) {
            decoration.tell(by);
        }
    }

    /// The app of `surface` asked. Of a window the host decides. What is none yet gets what it
    /// asks for, as any window does, and the host looks when it opens.
    fn title_bar_asked(&mut self, surface: SurfaceId) -> Option<ClientEvent> {
        let is_window = self.planned(surface).is_some();
        let decoration = self.decorations.0.get_mut(&surface)?;
        decoration.told = None;
        let wish = decoration.wish();
        if !is_window {
            decoration.tell(match wish {
                TitleBarWish::Open => TitleBar::Host,
                TitleBarWish::Drawn(by) => by,
            });
            return None;
        }
        let act = ToplevelAct::TitleBar(wish);
        Some(ToplevelEvent::Did { surface, act }.into())
    }
}

impl Global for wire::OrgKdeKwinServerDecorationManager {
    const VERSION: u32 = 1;

    fn bound<H: Host>(_: &mut Clients<H>, manager: &Self) {
        use wire::org_kde_kwin_server_decoration_manager::Mode;
        manager.default_mode(Mode::Server);
    }
}

impl Interface for wire::OrgKdeKwinServerDecorationManager {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::org_kde_kwin_server_decoration_manager::Request;
        let Request::Create { id, surface } = request else {
            return None;
        };
        let clients = call.clients;
        let (surface, _) = clients.surfaces.entry(&surface);
        let object = H::init(new, id, surface);
        // It was asked for this window already, with either protocol.
        let decided = clients.planned(surface).and_then(|s| s.title_bar);
        let decoration = clients.decorations.0.entry(surface).or_default();
        decoration.objects.push(object);
        decoration.told = None;
        if let Some(by) = decided {
            decoration.tell(by);
            return None;
        }
        clients.title_bar_asked(surface)
    }
}

impl Interface for wire::OrgKdeKwinServerDecoration {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::org_kde_kwin_server_decoration::Request;
        let Request::RequestMode { mode } = request else {
            return None;
        };
        let surface = *call.data;
        let decoration = call.clients.decorations.0.get_mut(&surface)?;
        // A mode that Poise does not know is no wish.
        decoration.asked = mode.into_result().ok();
        call.clients.title_bar_asked(surface)
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let all = &mut clients.decorations.0;
        let decoration = all.get_mut(surface)?;
        decoration.objects.retain(|o| o != object);
        if decoration.objects.is_empty() {
            all.remove(surface);
        }
        None
    }
}
