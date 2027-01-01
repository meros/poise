//! Windows (`xdg_toplevel`): what their apps say of them, and what they are told.

use poise_types::{OutputId, SurfaceId};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DataInit, Resource, WEnum};

use super::Place;
use super::configures::Configures;
use super::xdg::{ShellSaid, array, role_ended};
use crate::dispatch::{Call, Host, Interface, OfSurface, wire};
use crate::{ClientEvent, Clients, Serial, Surfaces, ToplevelEvent};

/// Some of the four edges of a rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sides {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// Who draws the title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleBar {
    App,
    Host,
}

/// What an app said about the title bar of its window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleBarWish {
    /// The host may choose.
    Open,
    /// This one is to draw it.
    Drawn(TitleBar),
}

/// What the app of a window is told of it, all at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToplevelState {
    /// Without what is around the window, such as shadows. 0: the app chooses. `None`: nobody has
    /// said yet, which the app hears as 0.
    pub size: Option<(i32, i32)>,
    pub fullscreen: bool,
    pub maximised: bool,
    /// The edges that touch something. The app draws no shadow there.
    pub tiled: Sides,
    /// The app may offer that.
    pub can_maximise: bool,
    pub can_minimise: bool,
    /// It is the one that the user works with.
    pub activated: bool,
    /// The user drags an edge of it.
    pub resizing: bool,
    /// Nobody sees it, and it need not draw.
    pub suspended: bool,
    /// `None`: it never asked.
    pub title_bar: Option<TitleBar>,
}

/// What the app of a window says of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToplevelWish {
    pub title: Option<String>,
    pub app_id: Option<String>,
    /// The window that it belongs to, as a dialog does.
    pub parent: Option<SurfaceId>,
    /// 0: there is none.
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    /// The part of the surface that is the window, without shadows. `None`: all of it.
    pub geometry: Option<Place>,
}

/// How far an app is with what it was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answers {
    /// The size that it was told last.
    pub latest: (i32, i32),
    /// The one that its last commit answers.
    pub answered: (i32, i32),
    /// That commit answers the last of all.
    pub all: bool,
}

/// What an app did with one of its windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToplevelAct {
    /// It gave it another title.
    Title,
    /// It gave it another parent, or none.
    Parent,
    /// It asks for the whole of `screen`, or of where the window is, or for its place back.
    Fullscreen {
        on: bool,
        screen: Option<OutputId>,
    },
    Maximise(bool),
    Minimise,
    /// The user drags the window, by something that the app draws.
    Move,
    /// The same with one or two edges of it.
    Resize(Sides),
    TitleBar(TitleBarWish),
    /// It answers what it was told with `serial`. That counts from its next commit.
    Answered(Serial),
    /// The window it belongs to takes no input as long as this one is open.
    Modal(bool),
}

/// A surface that is a window.
#[derive(Debug)]
pub(crate) struct Toplevel {
    object: wire::XdgToplevel,
    pub(super) xdg: wire::XdgSurface,
    title: Option<String>,
    app_id: Option<String>,
    parent: Option<SurfaceId>,
    /// As of its last commit.
    pub(super) said: ShellSaid,
    pub(super) states: Configures<ToplevelState>,
    /// What its commits answered since the host asked last.
    answered: Option<Serial>,
    pub(super) decoration: Option<wire::ZxdgToplevelDecorationV1>,
    /// The app heard who draws the title bar since it began.
    title_bar_told: bool,
    pub(super) dialog: Option<wire::XdgDialogV1>,
    pub(super) modal: bool,
}

impl Toplevel {
    pub(super) fn new(object: wire::XdgToplevel, xdg: wire::XdgSurface) -> Self {
        Self {
            object,
            xdg,
            title: None,
            app_id: None,
            parent: None,
            said: ShellSaid::default(),
            states: Configures::default(),
            answered: None,
            decoration: None,
            title_bar_told: false,
            dialog: None,
            modal: false,
        }
    }

    pub(super) fn committed(&mut self, said: ShellSaid) {
        self.said = said;
        if let Some(serial) = said.acked
            && self.states.draw(serial)
        {
            self.answered = Some(serial);
        }
    }

    pub(super) const fn restart(&mut self) {
        self.states.start_over();
        self.title_bar_told = false;
    }

    /// Without what the version of the app has no word for, which is no news to it.
    fn in_its_words(&self, mut state: ToplevelState) -> ToplevelState {
        let version = self.object.version();
        if version < 2 {
            state.tiled = Sides::default();
        }
        if version < wire::xdg_toplevel::EVT_WM_CAPABILITIES_SINCE {
            state.can_maximise = false;
            state.can_minimise = false;
        }
        state.suspended &= version >= 6;
        state
    }

    fn configure(&mut self) -> Serial {
        use wire::xdg_toplevel::{EVT_CONFIGURE_BOUNDS_SINCE, EVT_WM_CAPABILITIES_SINCE};
        use wire::zxdg_toplevel_decoration_v1::Mode;
        let serial = Serial::next();
        let sent = self.states.send(serial);
        let (state, before) = (sent.state, sent.before);
        let bar_before = before.and_then(|b| b.title_bar);
        if let Some(decoration) = &self.decoration
            && (!self.title_bar_told || state.title_bar != bar_before)
        {
            self.title_bar_told = true;
            decoration.configure(match state.title_bar {
                Some(TitleBar::Host) => Mode::ServerSide,
                Some(TitleBar::App) | None => Mode::ClientSide,
            });
        }
        let version = self.object.version();
        if before.is_none() && version >= EVT_CONFIGURE_BOUNDS_SINCE {
            self.object.configure_bounds(0, 0);
        }
        let can = |state: &ToplevelState| (state.can_maximise, state.can_minimise);
        if before.as_ref().map(can) != Some(can(&state)) && version >= EVT_WM_CAPABILITIES_SINCE {
            self.object.wm_capabilities(array(capabilities(&state)));
        }
        let (w, h) = state.size.unwrap_or_default();
        self.object.configure(w, h, array(states(&state)));
        self.xdg.configure(serial.raw());
        serial
    }
}

/// What the app may offer. Fullscreen is there for every window, and there is no window menu.
fn capabilities(state: &ToplevelState) -> impl Iterator<Item = u32> + use<> {
    use wire::xdg_toplevel::WmCapabilities as Can;
    let all = [
        (Can::Fullscreen, true),
        (Can::Maximize, state.can_maximise),
        (Can::Minimize, state.can_minimise),
    ];
    all.into_iter()
        .filter_map(|(which, can)| can.then_some(which as u32))
}

fn states(state: &ToplevelState) -> impl Iterator<Item = u32> + use<> {
    use wire::xdg_toplevel::State;
    let all = [
        (State::Fullscreen, state.fullscreen),
        (State::Maximized, state.maximised),
        (State::TiledLeft, state.tiled.left),
        (State::TiledRight, state.tiled.right),
        (State::TiledTop, state.tiled.top),
        (State::TiledBottom, state.tiled.bottom),
        (State::Activated, state.activated),
        (State::Resizing, state.resizing),
        (State::Suspended, state.suspended),
    ];
    all.into_iter()
        .filter_map(|(which, on)| on.then_some(which as u32))
}

impl<H> Clients<H> {
    /// What the app of the window `surface` says of it. `None`: it is no window.
    #[must_use]
    pub fn toplevel_wish(&self, surface: SurfaceId) -> Option<ToplevelWish> {
        let toplevel = self.surfaces.toplevel(surface)?;
        let parent = toplevel.parent;
        Some(ToplevelWish {
            title: toplevel.title.clone(),
            app_id: toplevel.app_id.clone(),
            parent: parent.filter(|p| self.surfaces.object(*p).is_some()),
            min_size: toplevel.said.min_size,
            max_size: toplevel.said.max_size,
            geometry: toplevel.said.geometry,
        })
    }

    /// Whether the app of the window `surface` was told something, since it began.
    #[must_use]
    pub fn toplevel_started(&self, surface: SurfaceId) -> bool {
        let toplevel = self.surfaces.toplevel(surface);
        toplevel.is_some_and(|t| t.states.started())
    }

    /// What the app of the window `surface` is told next.
    #[must_use]
    pub fn planned(&self, surface: SurfaceId) -> Option<ToplevelState> {
        Some(*self.surfaces.toplevel(surface)?.states.planned())
    }

    /// Change what the app of the window `surface` is told next. Returns whether that is anything
    /// else than it was going to be.
    pub fn plan_toplevel(
        &mut self,
        surface: SurfaceId,
        change: impl FnOnce(&mut ToplevelState),
    ) -> bool {
        let Some(toplevel) = self.surfaces.toplevel_mut(surface) else {
            return false;
        };
        let before = *toplevel.states.planned();
        let mut after = before;
        change(&mut after);
        let after = toplevel.in_its_words(after);
        if before != after {
            *toplevel.states.plan() = after;
        }
        before != after
    }

    /// Whether the app of the window `surface` has not heard yet what is planned for it.
    #[must_use]
    pub fn toplevel_has_news(&self, surface: SurfaceId) -> bool {
        let toplevel = self.surfaces.toplevel(surface);
        toplevel.is_some_and(|t| t.states.is_news())
    }

    /// Tell the app of the window `surface` what is planned for it, also if it knows.
    pub fn configure_toplevel(&mut self, surface: SurfaceId) -> Option<Serial> {
        Some(self.surfaces.toplevel_mut(surface)?.configure())
    }

    /// The same, if it does not know.
    pub fn tell_toplevel(&mut self, surface: SurfaceId) -> Option<Serial> {
        let toplevel = self.surfaces.toplevel_mut(surface)?;
        toplevel.states.is_news().then(|| toplevel.configure())
    }

    /// Ask the app of the window `surface` to close it.
    pub fn close_toplevel(&self, surface: SurfaceId) {
        if let Some(toplevel) = self.surfaces.toplevel(surface) {
            toplevel.object.close();
        }
    }

    /// How far the app of the window `surface` is with what it was told. `None`: it was told
    /// nothing.
    #[must_use]
    pub fn answers(&self, surface: SurfaceId) -> Option<Answers> {
        let states = &self.surfaces.toplevel(surface)?.states;
        Some(Answers {
            latest: states.told()?.size.unwrap_or_default(),
            answered: states.drawn().size.unwrap_or_default(),
            all: states.settled(),
        })
    }

    /// What the commits of the window `surface` answered since the last call, if anything.
    pub fn take_answered(&mut self, surface: SurfaceId) -> Option<Serial> {
        self.surfaces.toplevel_mut(surface)?.answered.take()
    }

    /// Whether `surface` is a window, also before it shows anything.
    #[must_use]
    pub fn is_toplevel(&self, surface: &WlSurface) -> bool {
        let surface = self.surfaces.id(surface);
        surface.is_some_and(|s| self.surfaces.toplevel(s).is_some())
    }

    /// The surface of a window, for a protocol that is not here yet (#287).
    #[must_use]
    pub fn toplevel_of(&self, object: &wire::XdgToplevel) -> Option<SurfaceId> {
        let surface = *object.data::<OfSurface>()?;
        let toplevel = self.surfaces.toplevel(surface)?;
        (toplevel.object == *object).then_some(surface)
    }
}

impl Surfaces {
    fn toplevel(&self, surface: SurfaceId) -> Option<&Toplevel> {
        self.look(surface)?.toplevel.as_ref()
    }

    pub(super) fn toplevel_mut(&mut self, surface: SurfaceId) -> Option<&mut Toplevel> {
        self.kept(surface)?.toplevel.as_mut()
    }

    /// Whether `surface` can belong to `parent`: that is a window, and it does not belong to
    /// `surface` itself.
    fn can_belong(&self, surface: SurfaceId, parent: SurfaceId) -> bool {
        // No window is in a circle, as none was let in, so this ends.
        let mut above = Some(parent);
        while let Some(next) = above {
            if next == surface {
                return false;
            }
            above = self.toplevel(next).and_then(|t| t.parent);
        }
        true
    }
}

impl Interface for wire::XdgToplevel {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_toplevel::{Error, Request};
        let surface = *call.data;
        let surfaces = &mut call.clients.surfaces;
        // The app may have destroyed the surface first, or this is a second object for it.
        let toplevel = surfaces.toplevel_mut(surface)?;
        if toplevel.object != *call.object {
            return None;
        }
        let act = match request {
            Request::SetTitle { title } => {
                let before = toplevel.title.replace(title);
                (before != toplevel.title).then_some(ToplevelAct::Title)?
            }
            // It counts from the next commit on.
            Request::SetAppId { app_id } => {
                toplevel.app_id = Some(app_id);
                return None;
            }
            Request::SetParent { parent } => {
                let parent = parent.and_then(|p| p.data::<OfSurface>().copied());
                if parent == toplevel.parent {
                    return None;
                }
                if parent.is_some_and(|parent| !surfaces.can_belong(surface, parent)) {
                    call.object
                        .post_error(Error::InvalidParent, "the parent belongs to this window");
                    return None;
                }
                surfaces.toplevel_mut(surface)?.parent = parent;
                ToplevelAct::Parent
            }
            Request::SetMinSize { width, height } | Request::SetMaxSize { width, height }
                if width < 0 || height < 0 =>
            {
                call.object
                    .post_error(Error::InvalidSize, "no window is smaller than 0");
                return None;
            }
            Request::SetMinSize { width, height } => {
                surfaces.say(surface, |said| said.shell.min_size = (width, height));
                return None;
            }
            Request::SetMaxSize { width, height } => {
                surfaces.say(surface, |said| said.shell.max_size = (width, height));
                return None;
            }
            Request::SetFullscreen { output } => ToplevelAct::Fullscreen {
                on: true,
                screen: output.and_then(|o| call.clients.screen(&o)),
            },
            Request::UnsetFullscreen => ToplevelAct::Fullscreen {
                on: false,
                screen: None,
            },
            Request::SetMaximized => ToplevelAct::Maximise(true),
            Request::UnsetMaximized => ToplevelAct::Maximise(false),
            Request::SetMinimized => ToplevelAct::Minimise,
            Request::Move { .. } => ToplevelAct::Move,
            Request::Resize {
                edges: WEnum::Value(edge),
                ..
            } => ToplevelAct::Resize(dragged(edge)?),
            _ => return None,
        };
        Some(ToplevelEvent::Did { surface, act }.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surface = *surface;
        if let Some(kept) = clients.surfaces.kept(surface) {
            kept.toplevel
                .take_if(|toplevel| toplevel.object == *object)?;
            role_ended(clients, surface);
        }
        Some(ToplevelEvent::Closed { surface }.into())
    }
}

const fn dragged(edge: wire::xdg_toplevel::ResizeEdge) -> Option<Sides> {
    use wire::xdg_toplevel::ResizeEdge as Edge;
    let (left, right, top, bottom) = match edge {
        Edge::Top => (false, false, true, false),
        Edge::Bottom => (false, false, false, true),
        Edge::Left => (true, false, false, false),
        Edge::Right => (false, true, false, false),
        Edge::TopLeft => (true, false, true, false),
        Edge::BottomLeft => (true, false, false, true),
        Edge::TopRight => (false, true, true, false),
        Edge::BottomRight => (false, true, false, true),
        _ => return None,
    };
    Some(Sides {
        left,
        right,
        top,
        bottom,
    })
}
